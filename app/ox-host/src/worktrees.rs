//! Git worktrees for sessions, as the session host makes and reports them.
//!
//! The Git work lives in `ox_worktree`, shared with the installed CLI. This module
//! projects it on the wire and keeps the host's own bookkeeping in step. A worktree
//! made for a session that has not started yet is listed until its scope exists, so
//! the registration is kept in the host's state directory and survives a restart.
pub(crate) mod checkpoints;
use ox_desk_core::{
    host_protocol::{GitDiffFile, GitDiffScope, GitDiffView, GitDiffWorkerOption, WorktreeInfo},
    transcript::{
        item::changes_diff_stats,
        review::{diff_change, split_patch},
    },
};
use ox_host_service::checkout::results;
use std::{
    collections::BTreeSet,
    fs,
    io::Read as _,
    path::{Path, PathBuf},
};

const FILE: &str = "worktrees.json";

/// Make a worktree for one session of `project`.
pub(crate) fn create(
    project: &Path,
    name: Option<&str>,
) -> Result<(PathBuf, String, String), String> {
    let made = ox_worktree::create(project, name)?;
    Ok((made.path, made.branch, made.base))
}

/// Every worktree of `project`'s repository with what it holds.
pub(crate) fn list(project: &Path) -> Result<Vec<WorktreeInfo>, String> {
    let mut rows = Vec::new();
    for worktree in ox_worktree::list(project)? {
        // A registration whose directory was deleted outside OX has nothing to show
        // or remove; it must not take the rest of the listing down with it.
        if !worktree.path.is_dir() {
            continue;
        }
        let changes = ox_worktree::changes(&worktree.path)?;
        let unverified = ox_worktree::unverified(&worktree.path)?.unwrap_or(0);
        let submodules = ox_worktree::has_submodules(&worktree.path);
        rows.push(WorktreeInfo {
            path: worktree.path,
            branch: worktree.branch,
            head: worktree.head,
            main: worktree.main,
            ox: worktree.ox,
            dirty: changes.dirty,
            ignored: changes.ignored,
            unverified,
            submodules,
        });
    }
    Ok(rows)
}

/// Remove one worktree of `project`'s repository, keeping its branch.
pub(crate) fn remove(project: &Path, path: &Path, force: bool) -> Result<(), String> {
    ox_worktree::remove(project, path, force)
}

/// Worktrees this host made that no session has listed yet. A path that no longer
/// exists is dropped.
pub(crate) fn load(state_dir: &Path) -> BTreeSet<PathBuf> {
    let Ok(bytes) = fs::read(state_dir.join(FILE)) else {
        return BTreeSet::new();
    };
    let listed: Vec<PathBuf> = serde_json::from_slice(&bytes).unwrap_or_default();
    listed.into_iter().filter(|path| path.is_dir()).collect()
}

/// Save that list. Routine preflights propagate errors so a created worktree is
/// durably registered before any gate command runs in it.
pub(crate) fn save(state_dir: &Path, paths: &BTreeSet<PathBuf>) -> std::io::Result<()> {
    let listed: Vec<&PathBuf> = paths.iter().collect();
    ox_desk_core::state_file::write_json(&state_dir.join(FILE), &listed)
}

const MAX_RAW_DIFF_BYTES: usize = 1024 * 1024;
const MAX_TOTAL_PATCH_BYTES: usize = 384 * 1024;
const MAX_FILE_PATCH_BYTES: usize = 64 * 1024;
const MAX_DIFF_FILES: usize = 200;
const MAX_UNTRACKED_INLINE_BYTES: u64 = 8 * 1024;

#[derive(Clone, Debug)]
pub(crate) struct WorkerDiffTarget {
    pub job_id: u64,
    pub label: String,
    pub status: String,
    pub reference: Option<String>,
    pub source: WorkerDiffSource,
}

#[derive(Clone, Debug)]
pub(crate) enum WorkerDiffSource {
    /// Frozen/imported worker commit range (`base..commit`) in `repo`.
    Commits {
        repo: PathBuf,
        base: String,
        commit: String,
        reference: String,
    },
    /// Local worker running in an isolated worktree or separate checkout.
    Checkout {
        lead_checkout: PathBuf,
        worker_checkout: PathBuf,
    },
    /// Worker without a recorded isolated checkout; checks `refs/ox/jobs/<id>/result`
    /// or `refs/heads/ox/<id>` in `lead_checkout` before falling back to `note`.
    RefOrPending {
        lead_checkout: PathBuf,
        job_id: u64,
        note: String,
    },
}

/// Host containment and secret-redaction policy applied to every Git diff view.
#[derive(Clone, Debug, Default)]
pub(crate) struct GitDiffPolicy {
    pub state_dir: PathBuf,
    pub codex_home: Option<PathBuf>,
    pub allow_outside_workspace: bool,
}

#[derive(Clone, Debug)]
struct ScopedWorkspace {
    canonical_repo: PathBuf,
    canonical_workspace: PathBuf,
    subpath: Option<PathBuf>,
}

fn resolve_scoped_workspace(
    checkout: &Path,
    policy: &GitDiffPolicy,
) -> Result<ScopedWorkspace, String> {
    if !checkout.is_absolute() {
        return Err("Workspace root must be an absolute path.".into());
    }
    let canonical_workspace = fs::canonicalize(checkout)
        .map_err(|_| "This project folder is no longer available on the host.".to_owned())?;
    let repo = ox_worktree::repo_root(&canonical_workspace)?;
    let canonical_repo = fs::canonicalize(&repo)
        .map_err(|_| "Git repository root is no longer available on the host.".to_owned())?;
    let subpath = match canonical_workspace.strip_prefix(&canonical_repo) {
        Ok(rel) if rel.as_os_str().is_empty() => None,
        Ok(rel) => Some(rel.to_path_buf()),
        Err(_) if policy.allow_outside_workspace => None,
        Err(_) => {
            return Err(
                ox_desk_core::settings_protocol::workspace_preview::OUTSIDE_WORKSPACE_MESSAGE
                    .into(),
            );
        }
    };
    Ok(ScopedWorkspace {
        canonical_repo,
        canonical_workspace,
        subpath,
    })
}

/// Compute a bounded host Git diff for `Uncommitted`, `Branch`, or `WorkerResult`.
pub(crate) fn read_git_diff(
    checkout: &Path,
    request: &GitDiffScope,
    workers: Vec<WorkerDiffTarget>,
    policy: &GitDiffPolicy,
) -> GitDiffView {
    match request {
        GitDiffScope::Checkpoint { .. } => GitDiffView {
            error: Some("Select a session to inspect a checkpoint.".into()),
            ..Default::default()
        },
        GitDiffScope::Uncommitted => read_uncommitted_diff(checkout, policy),
        GitDiffScope::Branch { base } => read_branch_diff(checkout, base.as_deref(), policy),
        GitDiffScope::WorkerResult { job_id } => {
            read_worker_result_diff(checkout, job_id.as_deref(), workers, policy)
        }
    }
}

pub(crate) struct UncommittedWorkspaceInspection {
    pub(crate) view: GitDiffView,
    pub(crate) head_commit: Option<String>,
    pub(crate) is_git_repo: bool,
}

/// Inspect uncommitted workspace changes AND return the authoritative `HEAD` commit OID
/// (`git rev-parse --verify HEAD`, `None` on an unborn branch), separate from `view.snapshot_refs`
/// (whose first entry is the diff-patch SHA-256 fingerprint).
pub(crate) fn inspect_uncommitted_workspace(
    checkout: &Path,
    policy: &GitDiffPolicy,
) -> UncommittedWorkspaceInspection {
    let scoped = match resolve_scoped_workspace(checkout, policy) {
        Ok(scoped) => scoped,
        Err(message) => {
            return UncommittedWorkspaceInspection {
                view: GitDiffView {
                    source_label: "Host Git · uncommitted".into(),
                    error: Some(message),
                    ..Default::default()
                },
                head_commit: None,
                is_git_repo: false,
            };
        }
    };
    let head_oid = match results::head_commit(&scoped.canonical_repo) {
        Ok(oid) => oid,
        Err(error) => {
            return UncommittedWorkspaceInspection {
                view: GitDiffView {
                    source_label: "Host Git · uncommitted".into(),
                    error: Some(error.to_string()),
                    ..Default::default()
                },
                head_commit: None,
                is_git_repo: true,
            };
        }
    };
    let head_label = results::head_short_branch(&scoped.canonical_repo)
        .or_else(|| head_oid.as_deref().map(|h| h[..7.min(h.len())].to_owned()));
    let source_label = match (&head_label, &head_oid) {
        (Some(branch), Some(_)) => format!("Host Git · working tree vs HEAD ({branch})"),
        (None, Some(oid)) => format!(
            "Host Git · working tree vs HEAD ({})",
            &oid[..7.min(oid.len())]
        ),
        (_, None) => "Host Git · working tree (unborn HEAD)".into(),
    };
    let bounded = match results::bounded_worktree_diff_in(
        &scoped.canonical_repo,
        head_oid.as_deref(),
        scoped.subpath.as_deref(),
        MAX_RAW_DIFF_BYTES,
    ) {
        Ok(patch) => patch,
        Err(error) => {
            return UncommittedWorkspaceInspection {
                view: GitDiffView {
                    source_label,
                    head_label,
                    error: Some(error.to_string()),
                    ..Default::default()
                },
                head_commit: head_oid,
                is_git_repo: true,
            };
        }
    };
    let mut view = build_view_from_patch(source_label, bounded, &scoped, policy);
    view.snapshot_refs.extend(head_oid.clone());
    view.head_label = head_label;
    append_untracked_files(&scoped, policy, &mut view);
    UncommittedWorkspaceInspection {
        view,
        head_commit: head_oid,
        is_git_repo: true,
    }
}

fn read_uncommitted_diff(checkout: &Path, policy: &GitDiffPolicy) -> GitDiffView {
    inspect_uncommitted_workspace(checkout, policy).view
}

fn read_branch_diff(
    checkout: &Path,
    requested_base: Option<&str>,
    policy: &GitDiffPolicy,
) -> GitDiffView {
    let scoped = match resolve_scoped_workspace(checkout, policy) {
        Ok(scoped) => scoped,
        Err(message) => {
            return GitDiffView {
                source_label: "Host Git · branch diff".into(),
                error: Some(message),
                ..Default::default()
            };
        }
    };
    let resolved = match results::resolve_branch_base(&scoped.canonical_repo, requested_base) {
        Ok(resolved) => resolved,
        Err(error) => {
            return GitDiffView {
                source_label: "Host Git · branch diff".into(),
                error: Some(error.to_string()),
                ..Default::default()
            };
        }
    };
    let short_mb = &resolved.merge_base[..7.min(resolved.merge_base.len())];
    let source_label = format!(
        "Host Git · {}...{} (merge-base {short_mb})",
        resolved.base_label, resolved.head_label
    );
    let bounded = match results::bounded_commit_diff_in(
        &scoped.canonical_repo,
        &resolved.merge_base,
        &resolved.head_commit,
        scoped.subpath.as_deref(),
        MAX_RAW_DIFF_BYTES,
    ) {
        Ok(patch) => patch,
        Err(error) => {
            return GitDiffView {
                source_label,
                resolved_base: Some(resolved.base_label),
                head_label: Some(resolved.head_label),
                base_candidates: resolved.candidates,
                error: Some(error.to_string()),
                ..Default::default()
            };
        }
    };
    let mut view = build_view_from_patch(source_label, bounded, &scoped, policy);
    view.snapshot_refs.extend([
        resolved.base_commit,
        resolved.merge_base,
        resolved.head_commit,
    ]);
    view.resolved_base = Some(resolved.base_label);
    view.head_label = Some(resolved.head_label);
    view.base_candidates = resolved.candidates;
    view
}

fn scope_worker_repo(
    lead: &ScopedWorkspace,
    target_path: &Path,
    policy: &GitDiffPolicy,
) -> Result<ScopedWorkspace, String> {
    let canonical_target = fs::canonicalize(target_path)
        .map_err(|_| "Worker checkout is no longer available on the host.".to_owned())?;
    let worker_repo_raw = ox_worktree::repo_root(&canonical_target)?;
    let canonical_worker_repo = fs::canonicalize(&worker_repo_raw)
        .map_err(|_| "Worker Git repository is no longer available on the host.".to_owned())?;

    if !policy.allow_outside_workspace
        && !canonical_target.starts_with(&lead.canonical_workspace)
        && !crate::workspace_files::within_workspace(&lead.canonical_repo, &canonical_worker_repo)
    {
        return Err(
            ox_desk_core::settings_protocol::workspace_preview::OUTSIDE_WORKSPACE_MESSAGE.into(),
        );
    }

    let target_rel = canonical_target
        .strip_prefix(&canonical_worker_repo)
        .ok()
        .filter(|p| !p.as_os_str().is_empty())
        .map(Path::to_path_buf);

    let effective_subpath = match (&lead.subpath, target_rel) {
        (Some(lead_sub), None) => Some(lead_sub.clone()),
        (Some(lead_sub), Some(worker_sub)) if worker_sub.starts_with(lead_sub) => Some(worker_sub),
        (Some(_), Some(_)) if !policy.allow_outside_workspace => {
            return Err(
                ox_desk_core::settings_protocol::workspace_preview::OUTSIDE_WORKSPACE_MESSAGE
                    .into(),
            );
        }
        (Some(_), Some(worker_sub)) => Some(worker_sub),
        (None, worker_sub) => worker_sub,
    };

    let canonical_workspace = match &effective_subpath {
        Some(sub) => canonical_worker_repo.join(sub),
        None => canonical_worker_repo.clone(),
    };

    Ok(ScopedWorkspace {
        canonical_repo: canonical_worker_repo,
        canonical_workspace,
        subpath: effective_subpath,
    })
}

fn read_worker_result_diff(
    checkout: &Path,
    requested_job: Option<&str>,
    workers: Vec<WorkerDiffTarget>,
    policy: &GitDiffPolicy,
) -> GitDiffView {
    let options: Vec<GitDiffWorkerOption> = workers
        .iter()
        .map(|w| GitDiffWorkerOption {
            job_id: w.job_id.to_string(),
            label: w.label.clone(),
            status: w.status.clone(),
            reference: w.reference.clone(),
        })
        .collect();

    if workers.is_empty() {
        return GitDiffView {
            source_label: "Host Git · worker results".into(),
            note: Some(
                "No OX workers are linked to this session yet. Launch a worker to inspect its isolated branch or result ref here."
                    .into(),
            ),
            ..Default::default()
        };
    }

    let lead = match resolve_scoped_workspace(checkout, policy) {
        Ok(lead) => lead,
        Err(message) => {
            return GitDiffView {
                source_label: "Host Git · worker results".into(),
                workers: options,
                error: Some(message),
                ..Default::default()
            };
        }
    };

    let selected = if let Some(req) = requested_job.map(str::trim).filter(|s| !s.is_empty()) {
        workers.iter().find(|w| w.job_id.to_string() == req)
    } else {
        workers.first()
    };

    let Some(target) = selected else {
        return GitDiffView {
            source_label: "Host Git · worker results".into(),
            workers: options,
            error: Some(format!(
                "Worker '{}' is not linked to this session.",
                requested_job.unwrap_or_default()
            )),
            ..Default::default()
        };
    };
    let selected_id = Some(target.job_id.to_string());

    match &target.source {
        WorkerDiffSource::Commits {
            repo,
            base,
            commit,
            reference,
        } => {
            let source_label = format!("Host Git · worker #{} ({reference})", target.job_id);
            let worker_scoped = match scope_worker_repo(&lead, repo, policy) {
                Ok(scoped) => scoped,
                Err(message) => {
                    return GitDiffView {
                        source_label,
                        selected_worker: selected_id,
                        workers: options,
                        error: Some(message),
                        ..Default::default()
                    };
                }
            };
            match results::bounded_commit_diff_in(
                &worker_scoped.canonical_repo,
                base,
                commit,
                worker_scoped.subpath.as_deref(),
                MAX_RAW_DIFF_BYTES,
            ) {
                Ok(bounded) => {
                    let mut view =
                        build_view_from_patch(source_label, bounded, &worker_scoped, policy);
                    view.snapshot_refs.extend([base.clone(), commit.clone()]);
                    if worker_scoped.canonical_workspace != lead.canonical_workspace
                        && worker_scoped.canonical_workspace.is_dir()
                    {
                        view.checkout_root = Some(worker_scoped.canonical_workspace);
                    }
                    view.selected_worker = selected_id;
                    view.workers = options;
                    view
                }
                Err(error) => GitDiffView {
                    source_label,
                    selected_worker: selected_id,
                    workers: options,
                    error: Some(error.to_string()),
                    ..Default::default()
                },
            }
        }
        WorkerDiffSource::Checkout {
            lead_checkout,
            worker_checkout,
        } => {
            let fallback_lead = if lead_checkout.as_os_str().is_empty() {
                checkout
            } else {
                lead_checkout
            };
            if !worker_checkout.is_dir() {
                return diff_worker_ref_fallback(
                    fallback_lead,
                    &lead,
                    policy,
                    target.job_id,
                    selected_id,
                    options,
                    format!(
                        "Worker #{}'s worktree ({}) was removed.",
                        target.job_id,
                        worker_checkout.display()
                    ),
                );
            }
            let worker_scoped = match scope_worker_repo(&lead, worker_checkout, policy) {
                Ok(scoped) => scoped,
                Err(message) => {
                    return GitDiffView {
                        source_label: format!("Host Git · worker #{}", target.job_id),
                        selected_worker: selected_id,
                        workers: options,
                        error: Some(message),
                        ..Default::default()
                    };
                }
            };
            let branch = results::head_short_branch(&worker_scoped.canonical_repo);
            let source_label = match &branch {
                Some(b) => format!("Host Git · worker #{} ({b})", target.job_id),
                None => format!(
                    "Host Git · worker #{} ({})",
                    target.job_id,
                    worker_checkout.display()
                ),
            };
            let base_commit = results::head_commit(&lead.canonical_repo)
                .ok()
                .flatten()
                .and_then(|lead_head| {
                    let worker_head = results::head_commit(&worker_scoped.canonical_repo)
                        .ok()
                        .flatten()?;
                    results::merge_base(&worker_scoped.canonical_repo, &lead_head, &worker_head)
                        .ok()
                })
                .or_else(|| {
                    results::head_commit(&worker_scoped.canonical_repo)
                        .ok()
                        .flatten()
                });
            match results::bounded_worktree_diff_in(
                &worker_scoped.canonical_repo,
                base_commit.as_deref(),
                worker_scoped.subpath.as_deref(),
                MAX_RAW_DIFF_BYTES,
            ) {
                Ok(bounded) => {
                    let mut view =
                        build_view_from_patch(source_label, bounded, &worker_scoped, policy);
                    view.snapshot_refs.extend(base_commit);
                    view.snapshot_refs.extend(
                        results::head_commit(&worker_scoped.canonical_repo)
                            .ok()
                            .flatten(),
                    );
                    view.snapshot_refs
                        .extend(results::head_commit(&lead.canonical_repo).ok().flatten());
                    view.head_label = branch;
                    if worker_scoped.canonical_workspace.is_dir() {
                        append_untracked_files(&worker_scoped, policy, &mut view);
                        view.checkout_root = Some(worker_scoped.canonical_workspace);
                    }
                    view.selected_worker = selected_id;
                    view.workers = options;
                    view
                }
                Err(error) => GitDiffView {
                    source_label,
                    selected_worker: selected_id,
                    workers: options,
                    error: Some(error.to_string()),
                    ..Default::default()
                },
            }
        }
        WorkerDiffSource::RefOrPending {
            lead_checkout,
            job_id,
            note,
        } => diff_worker_ref_fallback(
            if lead_checkout.as_os_str().is_empty() {
                checkout
            } else {
                lead_checkout
            },
            &lead,
            policy,
            *job_id,
            selected_id,
            options,
            note.clone(),
        ),
    }
}

fn diff_worker_ref_fallback(
    lead_checkout: &Path,
    lead: &ScopedWorkspace,
    policy: &GitDiffPolicy,
    job_id: u64,
    selected_worker: Option<String>,
    workers: Vec<GitDiffWorkerOption>,
    fallback_note: String,
) -> GitDiffView {
    let effective_lead = scope_worker_repo(lead, lead_checkout, policy)
        .ok()
        .unwrap_or_else(|| lead.clone());
    if let Ok(Some(lead_head)) = results::head_commit(&effective_lead.canonical_repo) {
        for candidate_ref in [
            format!("refs/ox/jobs/{job_id}/result"),
            format!("refs/heads/ox/{job_id}"),
        ] {
            if let Ok(worker_tip) =
                results::resolve_commit(&effective_lead.canonical_repo, &candidate_ref)
                && let Ok(mb) =
                    results::merge_base(&effective_lead.canonical_repo, &lead_head, &worker_tip)
                && let Ok(bounded) = results::bounded_commit_diff_in(
                    &effective_lead.canonical_repo,
                    &mb,
                    &worker_tip,
                    effective_lead.subpath.as_deref(),
                    MAX_RAW_DIFF_BYTES,
                )
            {
                let mut view = build_view_from_patch(
                    format!("Host Git · worker #{job_id} ({candidate_ref})"),
                    bounded,
                    &effective_lead,
                    policy,
                );
                view.snapshot_refs.extend([lead_head, mb, worker_tip]);
                view.selected_worker = selected_worker;
                view.workers = workers;
                return view;
            }
        }
    }
    GitDiffView {
        source_label: format!("Host Git · worker #{job_id}"),
        selected_worker,
        workers,
        note: Some(fallback_note),
        ..Default::default()
    }
}

fn resolve_existing_ancestor_path(path: &Path) -> PathBuf {
    let mut tail = Vec::new();
    let mut cursor = path;
    while !cursor.exists() {
        let Some(name) = cursor.file_name() else {
            return path.to_path_buf();
        };
        tail.push(name.to_os_string());
        let Some(parent) = cursor.parent() else {
            return path.to_path_buf();
        };
        cursor = parent;
    }
    let Ok(mut base) = fs::canonicalize(cursor) else {
        return path.to_path_buf();
    };
    for part in tail.into_iter().rev() {
        base.push(part);
    }
    base
}

fn validate_and_strip_repo_path(
    repo_rel_raw: &Path,
    scoped: &ScopedWorkspace,
    policy: &GitDiffPolicy,
) -> Option<PathBuf> {
    use std::path::Component;

    if repo_rel_raw.as_os_str().is_empty()
        || !repo_rel_raw
            .components()
            .all(|part| matches!(part, Component::Normal(_)))
    {
        return None;
    }

    let workspace_rel = match &scoped.subpath {
        Some(sub) => {
            let stripped = repo_rel_raw.strip_prefix(sub).ok()?;
            if stripped.as_os_str().is_empty() {
                return None;
            }
            stripped.to_path_buf()
        }
        None => repo_rel_raw.to_path_buf(),
    };

    let candidate = scoped.canonical_repo.join(repo_rel_raw);
    if crate::workspace_files::is_protected_ox_secret(
        &candidate,
        &policy.state_dir,
        policy.codex_home.as_deref(),
    ) {
        return None;
    }
    let resolved_ancestor = resolve_existing_ancestor_path(&candidate);
    if crate::workspace_files::is_protected_ox_secret(
        &resolved_ancestor,
        &policy.state_dir,
        policy.codex_home.as_deref(),
    ) {
        return None;
    }
    if !policy.allow_outside_workspace
        && !resolved_ancestor.starts_with(&scoped.canonical_workspace)
    {
        return None;
    }
    if let Ok(canon) = fs::canonicalize(&candidate) {
        if crate::workspace_files::is_protected_ox_secret(
            &canon,
            &policy.state_dir,
            policy.codex_home.as_deref(),
        ) {
            return None;
        }
        if !policy.allow_outside_workspace && !canon.starts_with(&scoped.canonical_workspace) {
            return None;
        }
    } else if !policy.allow_outside_workspace
        && fs::symlink_metadata(&candidate).is_ok_and(|m| m.file_type().is_symlink())
    {
        // A broken tracked symlink whose target cannot be canonicalized inside the workspace is excluded.
        return None;
    }

    Some(workspace_rel)
}

fn patch_section_repo_paths<'a>(change_path: &'a str, raw: &'a str) -> Vec<&'a str> {
    let mut paths = vec![change_path];
    for line in raw.lines() {
        if line.starts_with("@@ ") {
            break;
        }
        if let Some(rest) = line.strip_prefix("--- a/") {
            paths.push(rest);
        } else if let Some(rest) = line.strip_prefix("+++ b/") {
            paths.push(rest);
        } else if let Some(rest) = line.strip_prefix("rename from ") {
            paths.push(rest);
        } else if let Some(rest) = line.strip_prefix("rename to ") {
            paths.push(rest);
        } else if let Some(rest) = line.strip_prefix("copy from ") {
            paths.push(rest);
        } else if let Some(rest) = line.strip_prefix("copy to ") {
            paths.push(rest);
        }
    }
    paths
}

fn build_view_from_patch(
    source_label: String,
    bounded: results::BoundedPatch,
    scoped: &ScopedWorkspace,
    policy: &GitDiffPolicy,
) -> GitDiffView {
    let mut sections = split_patch(&bounded.patch);
    let mut truncated = bounded.truncated;
    if bounded.truncated && sections.len() > 1 {
        // Drop a trailing partial section if raw git output hit the 1 MiB safety cap.
        sections.pop();
    }
    let mut files = Vec::new();
    let mut omitted_files = 0usize;
    let mut total_bytes = 0usize;

    for change in sections {
        let raw = change.diff.as_ref();
        let all_paths = patch_section_repo_paths(&change.path, raw);
        let Some(display_rel) =
            validate_and_strip_repo_path(Path::new(&change.path), scoped, policy)
        else {
            continue;
        };
        if !all_paths
            .iter()
            .skip(1)
            .all(|p| validate_and_strip_repo_path(Path::new(p), scoped, policy).is_some())
        {
            continue;
        }
        let display_path = display_rel.to_string_lossy().into_owned();

        if files.len() >= MAX_DIFF_FILES {
            omitted_files += 1;
            truncated = true;
            continue;
        }
        let status = classify_patch_status(raw);
        let (additions, deletions) = changes_diff_stats(std::slice::from_ref(&change));
        if status == "binary" {
            files.push(GitDiffFile {
                path: display_path,
                diff: String::new(),
                status,
                summary: Some("Binary file changed".into()),
                additions: 0,
                deletions: 0,
                truncated: false,
            });
            continue;
        }
        let remaining_budget = MAX_TOTAL_PATCH_BYTES.saturating_sub(total_bytes);
        if remaining_budget == 0 {
            truncated = true;
            files.push(GitDiffFile {
                path: display_path,
                diff: String::new(),
                status,
                summary: Some("Patch omitted after reaching the 384 KiB diff budget — open file preview to inspect.".into()),
                additions,
                deletions,
                truncated: true,
            });
            continue;
        }
        let cap = MAX_FILE_PATCH_BYTES.min(remaining_budget);
        let (diff_text, file_truncated) = truncate_patch_on_line(raw, cap);
        total_bytes += diff_text.len();
        truncated |= file_truncated;
        let summary = file_truncated.then(|| {
            format!(
                "Diff truncated at {} — open file preview for the full file.",
                format_bytes(cap as u64)
            )
        });
        files.push(GitDiffFile {
            path: display_path,
            diff: diff_text,
            status,
            summary,
            additions,
            deletions,
            truncated: file_truncated,
        });
    }

    use sha2::Digest;
    GitDiffView {
        snapshot_refs: vec![format!(
            "{:x}",
            sha2::Sha256::digest(bounded.patch.replace("\r\n", "\n"))
        )],
        source_label,
        files,
        truncated,
        omitted_files,
        ..Default::default()
    }
}

enum OpenedUntracked {
    Regular { file: fs::File, len: u64 },
    Symlink,
    Skip,
}

fn open_untracked_no_follow(workspace_root: &Path, workspace_rel: &Path) -> OpenedUntracked {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt as _;
    use std::os::unix::fs::OpenOptionsExt as _;
    use std::os::unix::io::{AsRawFd as _, FromRawFd as _};
    use std::path::Component;

    let mut segments = Vec::new();
    for comp in workspace_rel.components() {
        let Component::Normal(seg) = comp else {
            return OpenedUntracked::Skip;
        };
        if seg.is_empty() {
            return OpenedUntracked::Skip;
        }
        let Ok(c_seg) = CString::new(seg.as_bytes()) else {
            return OpenedUntracked::Skip;
        };
        segments.push(c_seg);
    }
    let Some((leaf, parents)) = segments.split_last() else {
        return OpenedUntracked::Skip;
    };

    let Ok(mut current_dir) = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_CLOEXEC)
        .open(workspace_root)
    else {
        return OpenedUntracked::Skip;
    };

    for dir_seg in parents {
        let next_fd = unsafe {
            libc::openat(
                current_dir.as_raw_fd(),
                dir_seg.as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            )
        };
        if next_fd < 0 {
            return OpenedUntracked::Skip;
        }
        current_dir = unsafe { fs::File::from_raw_fd(next_fd) };
    }

    let leaf_fd = unsafe {
        libc::openat(
            current_dir.as_raw_fd(),
            leaf.as_ptr(),
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC,
        )
    };
    if leaf_fd < 0 {
        let err = std::io::Error::last_os_error();
        if matches!(err.raw_os_error(), Some(libc::ELOOP | libc::EMLINK)) {
            return OpenedUntracked::Symlink;
        }
        return OpenedUntracked::Skip;
    }

    let file = unsafe { fs::File::from_raw_fd(leaf_fd) };
    let Ok(meta) = file.metadata() else {
        return OpenedUntracked::Skip;
    };
    if !meta.is_file() {
        return OpenedUntracked::Skip;
    }
    OpenedUntracked::Regular {
        file,
        len: meta.len(),
    }
}

fn append_untracked_files(
    scoped: &ScopedWorkspace,
    policy: &GitDiffPolicy,
    view: &mut GitDiffView,
) {
    let slots = MAX_DIFF_FILES.saturating_sub(view.files.len());
    let Ok((paths, omitted, raw_truncated)) = results::list_untracked_files_in(
        &scoped.canonical_repo,
        scoped.subpath.as_deref(),
        usize::MAX,
    ) else {
        return;
    };
    if raw_truncated {
        view.truncated = true;
        view.omitted_files += omitted;
    }

    let mut allowed = Vec::new();
    for repo_rel in paths {
        let Some(workspace_rel) = validate_and_strip_repo_path(&repo_rel, scoped, policy) else {
            continue;
        };
        allowed.push(workspace_rel);
    }

    if allowed.len() > slots {
        view.omitted_files += allowed.len() - slots;
        view.truncated = true;
        allowed.truncate(slots);
    }

    let mut used_bytes: usize = view.files.iter().map(|f| f.diff.len()).sum();
    for workspace_rel in allowed {
        let path_display = workspace_rel.to_string_lossy().into_owned();
        let (file, len) =
            match open_untracked_no_follow(&scoped.canonical_workspace, &workspace_rel) {
                OpenedUntracked::Symlink => {
                    view.files.push(GitDiffFile {
                        path: path_display,
                        diff: String::new(),
                        status: "untracked".into(),
                        summary: Some("Untracked symlink".into()),
                        additions: 0,
                        deletions: 0,
                        truncated: false,
                    });
                    continue;
                }
                OpenedUntracked::Skip => continue,
                OpenedUntracked::Regular { file, len } => (file, len),
            };
        if len == 0 {
            view.files.push(GitDiffFile {
                path: path_display,
                diff: String::new(),
                status: "untracked".into(),
                summary: Some("Untracked · empty file".into()),
                additions: 0,
                deletions: 0,
                truncated: false,
            });
            continue;
        }
        let mut probe = Vec::new();
        let read_cap = (MAX_UNTRACKED_INLINE_BYTES + 1) as usize;
        let _ = (&file).take(read_cap as u64).read_to_end(&mut probe);
        // Keep polling bounded even for multi-gigabyte untracked artifacts.
        // Fingerprint the probe and the metadata of the same no-follow descriptor.
        use sha2::Digest;
        let mut digest = sha2::Sha256::new();
        digest.update(&probe);
        digest.update(len.to_le_bytes());
        if let Ok(modified) = file.metadata().and_then(|m| m.modified())
            && let Ok(time) = modified.duration_since(std::time::UNIX_EPOCH)
        {
            digest.update(time.as_nanos().to_le_bytes());
        }
        view.snapshot_refs.push(format!("{:x}", digest.finalize()));
        let actual_len = len.max(probe.len() as u64);
        let is_binary = probe.contains(&0);
        if is_binary {
            view.files.push(GitDiffFile {
                path: path_display,
                diff: String::new(),
                status: "untracked".into(),
                summary: Some(format!("Untracked binary · {}", format_bytes(actual_len))),
                additions: 0,
                deletions: 0,
                truncated: false,
            });
            continue;
        }
        if probe.len() as u64 <= MAX_UNTRACKED_INLINE_BYTES
            && actual_len <= MAX_UNTRACKED_INLINE_BYTES
            && let Ok(text) = std::str::from_utf8(&probe)
        {
            let lines = text.lines().count();
            let remaining = MAX_TOTAL_PATCH_BYTES.saturating_sub(used_bytes);
            let patch = diff_change(&path_display, None, text, 1)
                .map(|fc| fc.diff.to_string())
                .filter(|d| d.len() <= remaining)
                .unwrap_or_default();
            let truncated = patch.is_empty() && !text.is_empty();
            used_bytes += patch.len();
            if truncated {
                view.truncated = true;
            }
            view.files.push(GitDiffFile {
                path: path_display,
                diff: patch,
                status: "untracked".into(),
                summary: Some(format!(
                    "Untracked · {lines} {} · {}",
                    if lines == 1 { "line" } else { "lines" },
                    format_bytes(actual_len)
                )),
                additions: lines,
                deletions: 0,
                truncated,
            });
        } else {
            view.truncated = true;
            view.files.push(GitDiffFile {
                path: path_display,
                diff: String::new(),
                status: "untracked".into(),
                summary: Some(format!(
                    "Untracked · {} (summary only — open file preview to inspect)",
                    format_bytes(actual_len)
                )),
                additions: 0,
                deletions: 0,
                truncated: true,
            });
        }
    }
}

fn classify_patch_status(raw: &str) -> String {
    let mut is_binary = false;
    let mut kind: Option<&'static str> = None;
    for line in raw.lines() {
        if line.starts_with("@@ ") {
            break;
        }
        if line.starts_with("Binary files ") || line.starts_with("GIT binary patch") {
            is_binary = true;
        } else if line.starts_with("new file mode ") || line == "--- /dev/null" {
            kind.get_or_insert("added");
        } else if line.starts_with("deleted file mode ") || line == "+++ /dev/null" {
            kind.get_or_insert("deleted");
        } else if line.starts_with("rename from ") || line.starts_with("rename to ") {
            kind = Some("renamed");
        }
    }
    if is_binary {
        "binary".into()
    } else {
        kind.unwrap_or("modified").into()
    }
}

fn truncate_patch_on_line(raw: &str, max_bytes: usize) -> (String, bool) {
    if raw.len() <= max_bytes {
        return (raw.to_owned(), false);
    }
    let mut end = max_bytes;
    while end > 0 && !raw.is_char_boundary(end) {
        end -= 1;
    }
    let slice = &raw[..end];
    let cut = slice.rfind('\n').map_or(end, |idx| idx + 1);
    (raw[..cut].to_owned(), true)
}

fn format_bytes(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KiB", bytes as f64 / 1024.0)
    } else {
        format!("{:.1} MiB", bytes as f64 / (1024.0 * 1024.0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    fn git_run(dir: &Path, args: &[&str]) {
        let status = Command::new("git")
            .args(["-C"])
            .arg(dir)
            .args(args)
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?} failed");
    }

    #[test]
    fn uncommitted_includes_tracked_changes_and_bounded_untracked_summaries() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        git_run(p, &["init", "-b", "main"]);
        git_run(p, &["config", "user.email", "ox@example.com"]);
        git_run(p, &["config", "user.name", "OX"]);
        fs::write(p.join("tracked.rs"), "fn old() {}\n").unwrap();
        git_run(p, &["add", "tracked.rs"]);
        git_run(p, &["commit", "-m", "init"]);

        fs::write(p.join("tracked.rs"), "fn updated() {}\n").unwrap();
        fs::write(p.join("notes.txt"), "line 1\nline 2\n").unwrap();
        fs::write(p.join("blob.bin"), [0u8, 159, 146, 150, 0]).unwrap();
        fs::write(p.join("large.txt"), "a\n".repeat(10_000)).unwrap();

        let policy = GitDiffPolicy {
            state_dir: p.join(".ox-state"),
            codex_home: None,
            allow_outside_workspace: false,
        };
        let view = read_git_diff(p, &GitDiffScope::Uncommitted, Vec::new(), &policy);
        assert!(view.error.is_none());
        assert!(
            view.source_label
                .contains("Host Git · working tree vs HEAD")
        );
        let by_path = |name: &str| view.files.iter().find(|f| f.path == name).unwrap();

        let tracked = by_path("tracked.rs");
        assert_eq!(tracked.status, "modified");
        assert!(tracked.diff.contains("+fn updated()"));

        let small_untracked = by_path("notes.txt");
        assert_eq!(small_untracked.status, "untracked");
        assert!(
            small_untracked
                .summary
                .as_deref()
                .unwrap()
                .contains("2 lines")
        );
        assert!(small_untracked.diff.contains("+line 1"));

        let binary = by_path("blob.bin");
        assert_eq!(binary.status, "untracked");
        assert!(binary.diff.is_empty());
        assert!(
            binary
                .summary
                .as_deref()
                .unwrap()
                .contains("Untracked binary")
        );

        let large = by_path("large.txt");
        assert_eq!(large.status, "untracked");
        assert!(large.diff.is_empty());
        assert!(large.truncated);
        let fingerprint =
            |v| ox_desk_core::review_guide::snapshot_fingerprint(&GitDiffScope::Uncommitted, v);
        fs::write(p.join("blob.bin"), [0u8, 159, 146, 151, 0]).unwrap();
        let changed = read_git_diff(p, &GitDiffScope::Uncommitted, Vec::new(), &policy);
        assert_ne!(fingerprint(&view), fingerprint(&changed));
        fs::write(p.join("large.txt"), "b\n".repeat(10_000)).unwrap();
        let last = read_git_diff(p, &GitDiffScope::Uncommitted, Vec::new(), &policy);
        assert_ne!(fingerprint(&changed), fingerprint(&last));
    }

    #[test]
    fn worker_result_diffs_isolated_worktree_and_commit_ref() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        git_run(p, &["init", "-b", "main"]);
        git_run(p, &["config", "user.email", "ox@example.com"]);
        git_run(p, &["config", "user.name", "OX"]);
        fs::write(p.join("app.rs"), "pub const V: u32 = 1;\n").unwrap();
        git_run(p, &["add", "app.rs"]);
        git_run(p, &["commit", "-m", "v1"]);

        let (wt_path, branch, _base) = create(p, Some("worker-42")).unwrap();
        fs::write(wt_path.join("app.rs"), "pub const V: u32 = 2;\n").unwrap();
        git_run(&wt_path, &["commit", "-am", "worker bump"]);

        let expected_wt = fs::canonicalize(&wt_path).unwrap();
        let targets = vec![WorkerDiffTarget {
            job_id: 42,
            label: "Worker #42 · Bump V".into(),
            status: "completed".into(),
            reference: Some(branch.clone()),
            source: WorkerDiffSource::Checkout {
                lead_checkout: p.to_path_buf(),
                worker_checkout: wt_path,
            },
        }];
        let policy = GitDiffPolicy {
            state_dir: p.join(".ox-state"),
            codex_home: None,
            allow_outside_workspace: false,
        };
        let view = read_git_diff(
            p,
            &GitDiffScope::WorkerResult { job_id: None },
            targets,
            &policy,
        );
        assert!(view.error.is_none());
        assert_eq!(view.selected_worker.as_deref(), Some("42"));
        assert_eq!(view.checkout_root.as_deref(), Some(expected_wt.as_path()));
        assert_eq!(view.workers.len(), 1);
        assert!(view.source_label.contains("Host Git · worker #42"));
        assert_eq!(view.files.len(), 1);
        assert!(view.files[0].diff.contains("+pub const V: u32 = 2;"));
    }

    #[test]
    fn sub_workspace_excludes_sibling_files_protected_secrets_and_symlink_escapes() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path();
        let sub = repo.join("sub");
        let state_dir = sub.join(".ox-host-state");
        let codex_home = sub.join(".codex-home");
        fs::create_dir_all(&sub).unwrap();
        fs::create_dir_all(&state_dir).unwrap();
        fs::create_dir_all(&codex_home).unwrap();

        git_run(repo, &["init", "-b", "main"]);
        git_run(repo, &["config", "user.email", "ox@example.com"]);
        git_run(repo, &["config", "user.name", "OX"]);

        fs::write(repo.join("sibling.txt"), "root-v1\n").unwrap();
        fs::write(sub.join("inside.rs"), "pub fn v() -> u32 { 1 }\n").unwrap();
        fs::write(sub.join("ox-api-keys.json"), "{\"openai\":\"sk-old\"}\n").unwrap();
        fs::write(state_dir.join("remote.json"), "{\"token\":\"secret-1\"}\n").unwrap();
        fs::write(codex_home.join("auth.json"), "{\"jwt\":\"secret-1\"}\n").unwrap();
        git_run(
            repo,
            &[
                "add",
                "sibling.txt",
                "sub/inside.rs",
                "sub/ox-api-keys.json",
                "sub/.ox-host-state/remote.json",
                "sub/.codex-home/auth.json",
            ],
        );
        git_run(repo, &["commit", "-m", "initial"]);

        // Branch commit adding a binary file + modifying sibling & protected files.
        git_run(repo, &["checkout", "-b", "feat/sub"]);
        fs::write(repo.join("sibling.txt"), "root-v2-branch\n").unwrap();
        fs::write(sub.join("inside.rs"), "pub fn v() -> u32 { 2 }\n").unwrap();
        fs::write(
            sub.join("added_icon.bin"),
            [0x89, b'P', b'N', b'G', 0, 1, 2],
        )
        .unwrap();
        fs::write(sub.join("ox-api-keys.json"), "{\"openai\":\"sk-branch\"}\n").unwrap();
        fs::write(state_dir.join("remote.json"), "{\"token\":\"secret-2\"}\n").unwrap();
        fs::write(codex_home.join("auth.json"), "{\"jwt\":\"secret-2\"}\n").unwrap();
        git_run(
            repo,
            &[
                "add",
                "sibling.txt",
                "sub/inside.rs",
                "sub/added_icon.bin",
                "sub/ox-api-keys.json",
                "sub/.ox-host-state/remote.json",
                "sub/.codex-home/auth.json",
            ],
        );
        git_run(repo, &["commit", "-m", "branch changes"]);

        // Working-tree dirty changes + untracked sibling, secret, symlink, and valid file.
        fs::write(repo.join("sibling.txt"), "root-v3-dirty\n").unwrap();
        fs::write(repo.join("sibling_untracked.txt"), "outside-sub\n").unwrap();
        fs::write(sub.join("inside.rs"), "pub fn v() -> u32 { 3 }\n").unwrap();
        fs::write(sub.join("untracked_ok.txt"), "hello sub\n").unwrap();
        fs::write(sub.join("iroh-key.json"), "{\"secret\":\"iroh\"}\n").unwrap();
        fs::write(sub.join("relay.json"), "{\"secret\":\"relay\"}\n").unwrap();
        fs::write(state_dir.join("untracked_state.json"), "{\"s\":1}\n").unwrap();
        std::os::unix::fs::symlink(repo.join("sibling.txt"), sub.join("escape_link.txt")).unwrap();
        std::os::unix::fs::symlink(sub.join("inside.rs"), sub.join("in_sub_link.txt")).unwrap();

        let policy = GitDiffPolicy {
            state_dir: state_dir.clone(),
            codex_home: Some(codex_home.clone()),
            allow_outside_workspace: false,
        };

        // 1. Uncommitted diff scoped to `sub/`.
        let uncommitted = read_git_diff(&sub, &GitDiffScope::Uncommitted, Vec::new(), &policy);
        assert!(uncommitted.error.is_none(), "{:?}", uncommitted.error);
        let paths: Vec<&str> = uncommitted.files.iter().map(|f| f.path.as_str()).collect();
        assert!(paths.contains(&"inside.rs"), "{paths:?}");
        assert!(paths.contains(&"untracked_ok.txt"), "{paths:?}");
        assert!(paths.contains(&"in_sub_link.txt"), "{paths:?}");
        let link_entry = uncommitted
            .files
            .iter()
            .find(|f| f.path == "in_sub_link.txt")
            .unwrap();
        assert_eq!(link_entry.summary.as_deref(), Some("Untracked symlink"));
        assert!(
            link_entry.diff.is_empty(),
            "untracked symlink must never follow or inline target bytes via O_NOFOLLOW"
        );
        for forbidden in [
            "sibling.txt",
            "../sibling.txt",
            "sibling_untracked.txt",
            "escape_link.txt",
            "ox-api-keys.json",
            "iroh-key.json",
            "relay.json",
            ".ox-host-state/remote.json",
            ".ox-host-state/untracked_state.json",
            ".codex-home/auth.json",
        ] {
            assert!(
                !paths
                    .iter()
                    .any(|p| p.contains(forbidden) || *p == forbidden),
                "leaked forbidden path {forbidden} in {paths:?}"
            );
        }

        // 2. Branch diff scoped to `sub/` also classifies newly added binary file as `"binary"`.
        let branch_view = read_git_diff(
            &sub,
            &GitDiffScope::Branch {
                base: Some("main".into()),
            },
            Vec::new(),
            &policy,
        );
        assert!(branch_view.error.is_none(), "{:?}", branch_view.error);
        let branch_paths: Vec<&str> = branch_view.files.iter().map(|f| f.path.as_str()).collect();
        assert_eq!(branch_paths, vec!["added_icon.bin", "inside.rs"]);
        let bin_entry = branch_view
            .files
            .iter()
            .find(|f| f.path == "added_icon.bin")
            .unwrap();
        assert_eq!(bin_entry.status, "binary");
        assert!(bin_entry.diff.is_empty());

        // 3. Linked worker worktree diff scoped to `sub/` excludes sibling edits & outside repos.
        let (wt_path, wt_branch, _) = create(repo, Some("worker-sub")).unwrap();
        fs::write(wt_path.join("sibling.txt"), "worker-sibling-leak\n").unwrap();
        fs::write(
            wt_path.join("sub").join("inside.rs"),
            "pub fn v() -> u32 { 99 }\n",
        )
        .unwrap();
        fs::write(
            wt_path.join("sub").join("ox-api-keys.json"),
            "{\"openai\":\"sk-worker\"}\n",
        )
        .unwrap();
        git_run(&wt_path, &["commit", "-am", "worker edits"]);

        let outside_dir = tempfile::tempdir().unwrap();
        git_run(outside_dir.path(), &["init", "-b", "main"]);
        git_run(
            outside_dir.path(),
            &["config", "user.email", "ox@example.com"],
        );
        git_run(outside_dir.path(), &["config", "user.name", "OX"]);
        fs::write(outside_dir.path().join("secret.txt"), "outside-repo\n").unwrap();
        git_run(outside_dir.path(), &["add", "secret.txt"]);
        git_run(outside_dir.path(), &["commit", "-m", "outside"]);

        let targets = vec![
            WorkerDiffTarget {
                job_id: 7,
                label: "Worker #7".into(),
                status: "completed".into(),
                reference: Some(wt_branch),
                source: WorkerDiffSource::Checkout {
                    lead_checkout: sub.clone(),
                    worker_checkout: wt_path.clone(),
                },
            },
            WorkerDiffTarget {
                job_id: 8,
                label: "Worker #8 outside".into(),
                status: "completed".into(),
                reference: None,
                source: WorkerDiffSource::Checkout {
                    lead_checkout: sub.clone(),
                    worker_checkout: outside_dir.path().to_path_buf(),
                },
            },
        ];
        let worker_view = read_git_diff(
            &sub,
            &GitDiffScope::WorkerResult {
                job_id: Some("7".into()),
            },
            targets.clone(),
            &policy,
        );
        assert!(worker_view.error.is_none(), "{:?}", worker_view.error);
        let worker_paths: Vec<&str> = worker_view.files.iter().map(|f| f.path.as_str()).collect();
        assert_eq!(worker_paths, vec!["inside.rs"]);
        assert_eq!(
            worker_view.checkout_root.as_deref(),
            Some(fs::canonicalize(wt_path.join("sub")).unwrap().as_path())
        );

        let outside_worker_view = read_git_diff(
            &sub,
            &GitDiffScope::WorkerResult {
                job_id: Some("8".into()),
            },
            targets,
            &policy,
        );
        assert!(
            outside_worker_view.error.is_some(),
            "unrelated outside repository must be refused by workspace containment"
        );
    }
}
