//! Git worktrees for sessions, as the session host makes and reports them.
//!
//! The Git work lives in `ox_worktree`, shared with the installed CLI. This module
//! projects it on the wire and keeps the host's own bookkeeping in step. A worktree
//! made for a session that has not started yet is listed until its scope exists, so
//! the registration is kept in the host's state directory and survives a restart.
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

/// Save that list. A failure only means a restart forgets an unstarted worktree,
/// which the next listing or session restores, so it never fails a request.
pub(crate) fn save(state_dir: &Path, paths: &BTreeSet<PathBuf>) {
    let listed: Vec<&PathBuf> = paths.iter().collect();
    let _ = ox_desk_core::state_file::write_json(&state_dir.join(FILE), &listed);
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

/// Compute a bounded host Git diff for `Uncommitted`, `Branch`, or `WorkerResult`.
pub(crate) fn read_git_diff(
    checkout: &Path,
    request: &GitDiffScope,
    workers: Vec<WorkerDiffTarget>,
) -> GitDiffView {
    match request {
        GitDiffScope::Uncommitted => read_uncommitted_diff(checkout),
        GitDiffScope::Branch { base } => read_branch_diff(checkout, base.as_deref()),
        GitDiffScope::WorkerResult { job_id } => {
            read_worker_result_diff(checkout, job_id.as_deref(), workers)
        }
    }
}

fn read_uncommitted_diff(checkout: &Path) -> GitDiffView {
    let repo = match ox_worktree::repo_root(checkout) {
        Ok(root) => root,
        Err(message) => {
            return GitDiffView {
                source_label: "Host Git · uncommitted".into(),
                error: Some(message),
                ..Default::default()
            };
        }
    };
    let head_oid = match results::head_commit(&repo) {
        Ok(oid) => oid,
        Err(error) => {
            return GitDiffView {
                source_label: "Host Git · uncommitted".into(),
                error: Some(error.to_string()),
                ..Default::default()
            };
        }
    };
    let head_label = results::head_short_branch(&repo)
        .or_else(|| head_oid.as_deref().map(|h| h[..7.min(h.len())].to_owned()));
    let source_label = match (&head_label, &head_oid) {
        (Some(branch), Some(_)) => format!("Host Git · working tree vs HEAD ({branch})"),
        (None, Some(oid)) => format!(
            "Host Git · working tree vs HEAD ({})",
            &oid[..7.min(oid.len())]
        ),
        (_, None) => "Host Git · working tree (unborn HEAD)".into(),
    };
    let bounded =
        match results::bounded_worktree_diff(&repo, head_oid.as_deref(), MAX_RAW_DIFF_BYTES) {
            Ok(patch) => patch,
            Err(error) => {
                return GitDiffView {
                    source_label,
                    head_label,
                    error: Some(error.to_string()),
                    ..Default::default()
                };
            }
        };
    let mut view = build_view_from_patch(source_label, bounded);
    view.head_label = head_label;
    append_untracked_files(&repo, &mut view);
    view
}

fn read_branch_diff(checkout: &Path, requested_base: Option<&str>) -> GitDiffView {
    let repo = match ox_worktree::repo_root(checkout) {
        Ok(root) => root,
        Err(message) => {
            return GitDiffView {
                source_label: "Host Git · branch diff".into(),
                error: Some(message),
                ..Default::default()
            };
        }
    };
    let resolved = match results::resolve_branch_base(&repo, requested_base) {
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
    let bounded = match results::bounded_commit_diff(
        &repo,
        &resolved.merge_base,
        &resolved.head_commit,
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
    let mut view = build_view_from_patch(source_label, bounded);
    view.resolved_base = Some(resolved.base_label);
    view.head_label = Some(resolved.head_label);
    view.base_candidates = resolved.candidates;
    view
}

fn read_worker_result_diff(
    checkout: &Path,
    requested_job: Option<&str>,
    workers: Vec<WorkerDiffTarget>,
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
            match results::bounded_commit_diff(repo, base, commit, MAX_RAW_DIFF_BYTES) {
                Ok(bounded) => {
                    let mut view = build_view_from_patch(source_label, bounded);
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
            if !worker_checkout.is_dir() {
                return diff_worker_ref_fallback(
                    lead_checkout,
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
            let Ok(worker_repo) = ox_worktree::repo_root(worker_checkout) else {
                return GitDiffView {
                    source_label: format!("Host Git · worker #{}", target.job_id),
                    selected_worker: selected_id,
                    workers: options,
                    error: Some("Worker folder is not inside a Git repository.".into()),
                    ..Default::default()
                };
            };
            let branch = results::head_short_branch(&worker_repo);
            let source_label = match &branch {
                Some(b) => format!("Host Git · worker #{} ({b})", target.job_id),
                None => format!(
                    "Host Git · worker #{} ({})",
                    target.job_id,
                    worker_checkout.display()
                ),
            };
            let base_commit = ox_worktree::repo_root(lead_checkout)
                .ok()
                .and_then(|lead_repo| results::head_commit(&lead_repo).ok().flatten())
                .and_then(|lead_head| {
                    let worker_head = results::head_commit(&worker_repo).ok().flatten()?;
                    results::merge_base(&worker_repo, &lead_head, &worker_head).ok()
                })
                .or_else(|| results::head_commit(&worker_repo).ok().flatten());
            match results::bounded_worktree_diff(
                &worker_repo,
                base_commit.as_deref(),
                MAX_RAW_DIFF_BYTES,
            ) {
                Ok(bounded) => {
                    let mut view = build_view_from_patch(source_label, bounded);
                    view.head_label = branch;
                    append_untracked_files(&worker_repo, &mut view);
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
            *job_id,
            selected_id,
            options,
            note.clone(),
        ),
    }
}

fn diff_worker_ref_fallback(
    lead_checkout: &Path,
    job_id: u64,
    selected_worker: Option<String>,
    workers: Vec<GitDiffWorkerOption>,
    fallback_note: String,
) -> GitDiffView {
    if let Ok(repo) = ox_worktree::repo_root(lead_checkout)
        && let Ok(Some(lead_head)) = results::head_commit(&repo)
    {
        for candidate_ref in [
            format!("refs/ox/jobs/{job_id}/result"),
            format!("refs/heads/ox/{job_id}"),
        ] {
            if let Ok(worker_tip) = results::resolve_commit(&repo, &candidate_ref)
                && let Ok(mb) = results::merge_base(&repo, &lead_head, &worker_tip)
                && let Ok(bounded) =
                    results::bounded_commit_diff(&repo, &mb, &worker_tip, MAX_RAW_DIFF_BYTES)
            {
                let mut view = build_view_from_patch(
                    format!("Host Git · worker #{job_id} ({candidate_ref})"),
                    bounded,
                );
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

fn build_view_from_patch(source_label: String, bounded: results::BoundedPatch) -> GitDiffView {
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
        if files.len() >= MAX_DIFF_FILES {
            omitted_files += 1;
            truncated = true;
            continue;
        }
        let raw = change.diff.as_ref();
        let status = classify_patch_status(raw);
        let (additions, deletions) = changes_diff_stats(std::slice::from_ref(&change));
        if status == "binary" {
            files.push(GitDiffFile {
                path: change.path,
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
                path: change.path,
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
            path: change.path,
            diff: diff_text,
            status,
            summary,
            additions,
            deletions,
            truncated: file_truncated,
        });
    }

    GitDiffView {
        source_label,
        files,
        truncated,
        omitted_files,
        ..Default::default()
    }
}

fn append_untracked_files(repo: &Path, view: &mut GitDiffView) {
    let slots = MAX_DIFF_FILES.saturating_sub(view.files.len());
    let Ok((paths, extra)) = results::list_untracked_files(repo, slots) else {
        return;
    };
    if extra > 0 {
        view.omitted_files += extra;
        view.truncated = true;
    }
    let mut used_bytes: usize = view.files.iter().map(|f| f.diff.len()).sum();
    for rel in paths {
        let path_display = rel.to_string_lossy().into_owned();
        let full = repo.join(&rel);
        let Ok(meta) = fs::symlink_metadata(&full) else {
            continue;
        };
        if meta.file_type().is_symlink() {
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
        if !meta.is_file() {
            continue;
        }
        let len = meta.len();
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
        if let Ok(file) = fs::File::open(&full) {
            let _ = file.take(read_cap as u64).read_to_end(&mut probe);
        }
        let is_binary = probe.contains(&0);
        if is_binary {
            view.files.push(GitDiffFile {
                path: path_display,
                diff: String::new(),
                status: "untracked".into(),
                summary: Some(format!("Untracked binary · {}", format_bytes(len))),
                additions: 0,
                deletions: 0,
                truncated: false,
            });
            continue;
        }
        if len <= MAX_UNTRACKED_INLINE_BYTES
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
                    format_bytes(len)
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
                    format_bytes(len)
                )),
                additions: 0,
                deletions: 0,
                truncated: true,
            });
        }
    }
}

fn classify_patch_status(raw: &str) -> String {
    for line in raw.lines().take(12) {
        if line.starts_with("@@ ") {
            break;
        }
        if line.starts_with("Binary files ") || line.starts_with("GIT binary patch") {
            return "binary".into();
        }
        if line.starts_with("new file mode ") || line == "--- /dev/null" {
            return "added".into();
        }
        if line.starts_with("deleted file mode ") || line == "+++ /dev/null" {
            return "deleted".into();
        }
        if line.starts_with("rename from ") || line.starts_with("rename to ") {
            return "renamed".into();
        }
    }
    "modified".into()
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

        let view = read_git_diff(p, &GitDiffScope::Uncommitted, Vec::new());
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
        let view = read_git_diff(p, &GitDiffScope::WorkerResult { job_id: None }, targets);
        assert!(view.error.is_none());
        assert_eq!(view.selected_worker.as_deref(), Some("42"));
        assert_eq!(view.workers.len(), 1);
        assert!(view.source_label.contains("Host Git · worker #42"));
        assert_eq!(view.files.len(), 1);
        assert!(view.files[0].diff.contains("+pub const V: u32 = 2;"));
    }
}
