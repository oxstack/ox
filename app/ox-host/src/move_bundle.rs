//! Capture a frozen source's complete transcript and working tree for staging.
use crate::{
    move_archive::{Archive, checksum},
    move_ledger::Plan,
};
use ox_desk_core::{
    handoff::portable_objective_and_excerpt,
    host_protocol::{SessionResult, SessionView, Timeline},
    portable_task::{
        PORTABLE_BUNDLE_FILENAME, PORTABLE_TASK_SCHEMA_VERSION, PortableTaskBundle,
        PortableWorkerSummary, PortableWorkspaceSnapshot, select_portable_memories,
    },
};
use ox_host_service::checkout::Snapshot;
use ox_host_web::move_manifest::{CHECKOUT, FileSpec, Manifest, PLAN, PORTABLE_TASK, TRANSCRIPT};
use ox_memory::{FreshnessContext, MemoryStore, Sensitivity, canonical_project_id, now_secs};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, DirBuilder, File, OpenOptions},
    io::{self, Read as _, Seek, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
    path::{Component, Path, PathBuf},
};

/// Maximum UTF-8 bytes captured in `PortableWorkspaceSnapshot::patch_excerpt`.
pub(crate) const MAX_PORTABLE_PATCH_BYTES: usize = 64 * 1024;
/// Maximum single file bytes read in non-Git scratch workspace snapshot fallback.
const MAX_SCRATCH_FILE_BYTES: u64 = 16 * 1024;

pub(crate) const OUTGOING: &str = "outgoing-session-moves";
const MANIFEST: &str = "manifest.json";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct BundlePlan {
    pub(crate) plan: Plan,
    pub(crate) checkout_commit: String,
    pub(crate) presentation: Presentation,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Presentation {
    pub(crate) title: String,
    pub(crate) updated_at: i64,
    pub(crate) last_result: Option<SessionResult>,
    pub(crate) model_provider: String,
}

impl From<&SessionView> for Presentation {
    fn from(session: &SessionView) -> Self {
        Self {
            title: session.title.chars().take(192).collect(),
            updated_at: session.updated_at,
            last_result: session.last_result(),
            model_provider: session.detail["row"]["modelProvider"]
                .as_str()
                .unwrap_or_default()
                .to_owned(),
        }
    }
}

/// Extra live session context captured on the host actor before staging a move bundle.
#[derive(Clone, Debug)]
pub(crate) struct MoveSidecarExtras {
    pub(crate) host_dir: PathBuf,
    pub(crate) codex_home: Option<PathBuf>,
    pub(crate) context_chips: Vec<String>,
    pub(crate) workers: Vec<PortableWorkerSummary>,
    pub(crate) pr_watch_summary: Option<String>,
    pub(crate) queued_prompts: Option<Vec<ox_desk_core::mentions::QueuedPrompt>>,
    pub(crate) allow_memory_transfer: bool,
}

impl Default for MoveSidecarExtras {
    fn default() -> Self {
        Self {
            host_dir: PathBuf::new(),
            codex_home: None,
            context_chips: Vec::new(),
            workers: Vec::new(),
            pr_watch_summary: None,
            queued_prompts: None,
            allow_memory_transfer: true,
        }
    }
}

impl MoveSidecarExtras {
    #[cfg(test)]
    pub(crate) fn for_state(staging: &Path) -> Self {
        Self {
            host_dir: staging.to_path_buf(),
            ..Self::default()
        }
    }
}

pub(crate) struct Bundle {
    directory: PathBuf,
    pub(crate) manifest: Manifest,
}

impl Bundle {
    #[cfg(test)]
    pub(crate) fn capture(
        staging: &Path,
        plan: &Plan,
        presentation: Presentation,
        timeline: &Timeline,
    ) -> io::Result<Self> {
        Self::capture_with_extras(
            staging,
            plan,
            presentation,
            timeline,
            MoveSidecarExtras::for_state(staging),
        )
    }

    pub(crate) fn capture_with_extras(
        staging: &Path,
        plan: &Plan,
        presentation: Presentation,
        timeline: &Timeline,
        extras: MoveSidecarExtras,
    ) -> io::Result<Self> {
        let spool = staging.join(OUTGOING);
        match DirBuilder::new().mode(0o700).create(&spool) {
            Ok(()) => File::open(staging)?.sync_all()?,
            Err(error)
                if error.kind() == io::ErrorKind::AlreadyExists
                    && spool.symlink_metadata()?.is_dir() => {}
            Err(error) => return Err(error),
        }
        let directory = spool.join(plan.id.to_string());
        match directory.symlink_metadata() {
            Ok(metadata) if metadata.is_dir() => {
                let bundle = Self::recover(staging, plan)?;
                if bundle.manifest.transcript.sha256 != Archive::fingerprint(plan, timeline)? {
                    return Err(io::Error::other(
                        "The conversation changed after the move was prepared.",
                    ));
                }
                if !extras.allow_memory_transfer
                    && (bundle.manifest.portable_task_has_memories
                        || bundle
                            .portable_task()?
                            .is_some_and(|p| !p.memories.is_empty()))
                {
                    return bundle.without_memories(staging, plan);
                }
                File::open(spool)?.sync_all()?;
                return Ok(bundle);
            }
            Ok(_) => {
                return Err(io::Error::other(
                    "The source staging path is already in use.",
                ));
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        let stage = tempfile::Builder::new()
            .prefix(".move-export-")
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir_in(&spool)?;
        let transcript = stage.path().join(TRANSCRIPT);
        let mut file = File::options()
            .read(true)
            .write(true)
            .create_new(true)
            .open(transcript)?;
        let transcript = FileSpec {
            sha256: Archive::capture(&mut file, plan, timeline)?,
            bytes: file.metadata()?.len(),
        };
        // The destination might need to run without reaching the source origin.
        let snapshot = Snapshot::capture(stage.path(), &plan.source.scope.project, &[])?;
        snapshot.retain_archive(&stage.path().join(CHECKOUT))?;
        let mut archive = snapshot.open()?;
        let checkout = FileSpec {
            sha256: checksum(&mut archive)?,
            bytes: archive.metadata()?.len(),
        };
        // Write the additive versioned PortableTaskBundle sidecar (`portable-task-v1.json`)
        // alongside the legacy `manifest.json` files so newer peers receive and verify
        // objective, composer chips, queued prompts, worker links, verification summary,
        // and sensitivity-filtered non-LocalOnly memories, while `manifest_for_peer(false)`
        // strips `portable_task` cleanly for older releases.
        let portable = build_move_portable_bundle(
            staging,
            plan,
            &presentation,
            timeline,
            Some(snapshot.commit.clone()),
            &extras,
        );
        let portable_has_memories = !portable.memories.is_empty();
        let portable_spec = write_portable_sidecar(stage.path(), &portable)?;

        let plan = serde_json::to_vec(&BundlePlan {
            plan: plan.clone(),
            checkout_commit: snapshot.commit.clone(),
            presentation,
        })?;
        let mut file = File::create_new(stage.path().join(PLAN))?;
        file.write_all(&plan)?;
        file.sync_all()?;
        let plan = FileSpec {
            sha256: Sha256::digest(&plan).into(),
            bytes: plan.len() as u64,
        };
        drop(snapshot);
        let manifest = Manifest {
            plan,
            transcript,
            checkout,
            portable_task: Some(portable_spec),
            portable_task_has_memories: portable_has_memories,
        };
        let manifest_file = File::create_new(stage.path().join(MANIFEST))?;
        serde_json::to_writer(&manifest_file, &manifest)?;
        manifest_file.sync_all()?;
        File::open(stage.path())?.sync_all()?;
        fs::rename(stage.path(), &directory)?;
        File::open(spool)?.sync_all()?;
        Ok(Self {
            directory,
            manifest,
        })
    }

    fn open(directory: PathBuf, plan: &Plan) -> io::Result<Self> {
        let manifest: Manifest = serde_json::from_reader(File::open(directory.join(MANIFEST))?)?;
        let saved: BundlePlan =
            serde_json::from_reader(verified_file(&directory.join(PLAN), &manifest.plan)?)?;
        if saved.plan != *plan {
            return Err(io::Error::other(
                "These source files belong to another move.",
            ));
        }
        verified_file(&directory.join(TRANSCRIPT), &manifest.transcript)?;
        verified_file(&directory.join(CHECKOUT), &manifest.checkout)?;
        if let Some(portable_spec) = &manifest.portable_task {
            verified_file(&directory.join(PORTABLE_TASK), portable_spec)?;
        }
        Ok(Self {
            directory,
            manifest,
        })
    }

    pub(crate) fn directory(&self) -> &Path {
        &self.directory
    }

    pub(crate) fn manifest_for_peer(&self, portable_supported: bool) -> Manifest {
        if portable_supported {
            self.manifest.clone()
        } else {
            self.manifest.without_portable_task()
        }
    }

    pub(crate) fn recover(staging: &Path, plan: &Plan) -> io::Result<Self> {
        Self::open(staging.join(OUTGOING).join(plan.id.to_string()), plan)
    }

    /// Atomically replace an outgoing move bundle with a memory-free copy when
    /// `may_sync_memory` is revoked after reservation/capture, preserving `plan.json`,
    /// `transcript.archive`, and `checkout.bundle` while recording memory omission.
    pub(crate) fn without_memories(&self, staging: &Path, plan: &Plan) -> io::Result<Self> {
        let Some(mut portable) = self.portable_task()? else {
            return Self::recover(staging, plan);
        };
        if !self.manifest.portable_task_has_memories
            && portable.memories.is_empty()
            && portable.memory_transfer_disabled
        {
            return Self::recover(staging, plan);
        }
        let spool = staging.join(OUTGOING);
        let stage = tempfile::Builder::new()
            .prefix(".move-export-")
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir_in(&spool)?;
        for (name, spec) in [
            (PLAN, &self.manifest.plan),
            (TRANSCRIPT, &self.manifest.transcript),
            (CHECKOUT, &self.manifest.checkout),
        ] {
            let mut src = verified_file(&self.directory.join(name), spec)?;
            let mut dst = OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .custom_flags(libc::O_NOFOLLOW)
                .open(stage.path().join(name))?;
            io::copy(&mut src, &mut dst)?;
            dst.sync_all()?;
        }
        let omitted = portable.memories.len();
        portable.withheld_unshared_memories = portable.withheld_unshared_memories.max(omitted);
        portable.memories.clear();
        portable.memory_transfer_disabled = true;
        let portable_spec = write_portable_sidecar(stage.path(), &portable)?;
        let manifest = Manifest {
            plan: self.manifest.plan.clone(),
            transcript: self.manifest.transcript.clone(),
            checkout: self.manifest.checkout.clone(),
            portable_task: Some(portable_spec),
            portable_task_has_memories: false,
        };
        let manifest_file = File::create_new(stage.path().join(MANIFEST))?;
        serde_json::to_writer(&manifest_file, &manifest)?;
        manifest_file.sync_all()?;
        File::open(stage.path())?.sync_all()?;

        let directory = spool.join(plan.id.to_string());
        let retired = tempfile::Builder::new()
            .prefix(".move-retired-")
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir_in(&spool)?;
        let retired_path = retired.path().join("prev");
        fs::rename(&directory, &retired_path)?;
        if let Err(err) = fs::rename(stage.path(), &directory) {
            let _ = fs::rename(&retired_path, &directory);
            return Err(err);
        }
        drop(retired);
        File::open(&spool)?.sync_all()?;
        Self::open(directory, plan)
    }

    /// Read the additive [`PortableTaskBundle`] sidecar if present; returns `Ok(None)`
    /// for legacy `move_bundle` directories created by older OX releases.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn portable_task(&self) -> io::Result<Option<PortableTaskBundle>> {
        read_portable_sidecar(&self.directory)
    }
}

fn write_portable_sidecar(stage_dir: &Path, bundle: &PortableTaskBundle) -> io::Result<FileSpec> {
    let bytes = serde_json::to_vec_pretty(bundle)?;
    ox_host_web::move_manifest::check_portable_task_sidecar_size(bytes.len() as u64)?;
    let target = stage_dir.join(PORTABLE_BUNDLE_FILENAME);
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(target)?;
    file.write_all(&bytes)?;
    file.sync_all()?;
    Ok(FileSpec {
        bytes: bytes.len() as u64,
        sha256: Sha256::digest(&bytes).into(),
    })
}

/// Safely read `portable-task-v1.json` with `O_NOFOLLOW` and the shared sidecar size cap.
pub(crate) fn read_portable_sidecar(dir: &Path) -> io::Result<Option<PortableTaskBundle>> {
    let path = dir.join(PORTABLE_BUNDLE_FILENAME);
    let file = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(&path)
    {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    if !file.metadata()?.is_file() {
        return Err(io::Error::other("Refusing non-regular portable task file."));
    }
    let mut buf = Vec::new();
    if let Some(limit) = ox_host_web::move_manifest::max_portable_task_sidecar_bytes() {
        file.take(limit.saturating_add(1)).read_to_end(&mut buf)?;
        if buf.len() as u64 > limit {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Portable task bundle exceeds size limit.",
            ));
        }
    } else {
        let mut file = file;
        file.read_to_end(&mut buf)?;
    }
    let parsed: PortableTaskBundle = serde_json::from_slice(&buf)?;
    Ok(Some(parsed))
}

/// Capture a bounded, symlink-refusing (`O_NOFOLLOW`) working-tree snapshot for `project`.
pub(crate) fn capture_portable_workspace_snapshot(
    state_dir: &Path,
    codex_home: Option<&Path>,
    scope: &ox_desk_core::host_protocol::Scope,
    thread: Option<&str>,
    fallback_commit: Option<String>,
) -> PortableWorkspaceSnapshot {
    let policy = crate::worktrees::GitDiffPolicy {
        state_dir: state_dir.to_path_buf(),
        codex_home: codex_home.map(Path::to_path_buf),
        allow_outside_workspace: crate::workspace_files::allow_outside_workspace(codex_home),
    };
    let checkpoint_ref =
        thread.and_then(|id| crate::worktrees::checkpoints::latest_reference(state_dir, scope, id));
    let repository = {
        let slug = canonical_project_id(&scope.project);
        (!slug.starts_with('/')).then_some(slug)
    };
    let inspection = crate::worktrees::inspect_uncommitted_workspace(&scope.project, &policy);
    if inspection.is_git_repo && inspection.view.error.is_none() {
        let view = inspection.view;
        let mut patch = String::new();
        let mut truncated = view.truncated;
        let mut additions = 0usize;
        let mut deletions = 0usize;
        for f in &view.files {
            additions = additions.saturating_add(f.additions);
            deletions = deletions.saturating_add(f.deletions);
            if !f.diff.is_empty() && patch.len() < MAX_PORTABLE_PATCH_BYTES {
                let remaining = MAX_PORTABLE_PATCH_BYTES - patch.len();
                if f.diff.len() <= remaining {
                    if !patch.is_empty() && !patch.ends_with('\n') {
                        patch.push('\n');
                    }
                    patch.push_str(&f.diff);
                } else {
                    let boundary = f.diff.floor_char_boundary(remaining);
                    if boundary > 0 {
                        if !patch.is_empty() && !patch.ends_with('\n') {
                            patch.push('\n');
                        }
                        patch.push_str(&f.diff[..boundary]);
                    }
                    truncated = true;
                }
            } else if !f.diff.is_empty() {
                truncated = true;
            }
        }
        // Use the authoritative `git rev-parse --verify HEAD` OID directly (`None` on an
        // unborn branch), NEVER `view.snapshot_refs.first()` (which is the diff patch SHA-256).
        return PortableWorkspaceSnapshot {
            repository,
            head_commit: inspection.head_commit,
            branch: view.head_label,
            checkpoint_ref,
            dirty_files: view.files.len() + view.omitted_files,
            additions,
            deletions,
            patch_excerpt: (!patch.is_empty()).then_some(patch),
            patch_truncated: truncated,
        };
    }

    // Non-Git / scratch workspace fallback: bounded `O_NOFOLLOW` scan inside `scope.project`
    // that refuses symlinks, never follows parent `..`, skips `.git` / hidden state, and
    // filters protected OX/Codex/Claude secret files and directories before traversing or opening.
    let (dirty_files, excerpt, truncated) =
        scan_regular_workspace_nofollow(&scope.project, state_dir, codex_home);
    PortableWorkspaceSnapshot {
        repository,
        head_commit: fallback_commit,
        branch: None,
        checkpoint_ref,
        dirty_files,
        additions: 0,
        deletions: 0,
        patch_excerpt: excerpt,
        patch_truncated: truncated,
    }
}

/// Walk at most 2 levels of regular files under `root`, refusing symlinks at every
/// directory and file step (`symlink_metadata` + `O_NOFOLLOW`), excluding protected
/// OX/Codex/Claude secrets before directory traversal or file open, and never escaping `root`.
fn scan_regular_workspace_nofollow(
    root: &Path,
    state_dir: &Path,
    codex_home: Option<&Path>,
) -> (usize, Option<String>, bool) {
    let Ok(root_meta) = fs::symlink_metadata(root) else {
        return (0, None, false);
    };
    if root_meta.file_type().is_symlink() || !root_meta.is_dir() {
        return (0, None, false);
    }
    let Ok(canon_root) = root.canonicalize() else {
        return (0, None, false);
    };
    if crate::workspace_files::is_protected_ox_secret(&canon_root, state_dir, codex_home) {
        return (0, None, false);
    }
    let mut files_count = 0usize;
    let mut excerpt = String::new();
    let mut truncated = false;
    let mut queue: Vec<(PathBuf, usize)> = vec![(canon_root.clone(), 0)];

    while let Some((dir, depth)) = queue.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        let mut sorted: Vec<_> = entries.flatten().collect();
        sorted.sort_by_key(|e| e.file_name());
        for entry in sorted {
            let name = entry.file_name();
            let name_str = name.to_string_lossy();
            if name_str.starts_with(".git")
                || name_str == "target"
                || name_str == "node_modules"
                || name_str.starts_with(".env")
            {
                continue;
            }
            let path = entry.path();
            let Ok(meta) = fs::symlink_metadata(&path) else {
                continue;
            };
            // Strictly skip symlinks and special files (sockets, FIFOs, devices).
            if meta.file_type().is_symlink() {
                continue;
            }
            let Ok(rel) = path.strip_prefix(&canon_root) else {
                continue;
            };
            if rel.components().any(|c| !matches!(c, Component::Normal(_))) {
                continue;
            }
            if crate::workspace_files::is_protected_ox_secret(&path, state_dir, codex_home) {
                continue;
            }
            if meta.is_dir() {
                if depth < 2 && queue.len() < 32 {
                    queue.push((path, depth + 1));
                }
                continue;
            }
            if !meta.is_file() {
                continue;
            }
            files_count += 1;
            if excerpt.len() >= MAX_PORTABLE_PATCH_BYTES {
                truncated = true;
                continue;
            }
            if meta.len() > MAX_SCRATCH_FILE_BYTES {
                let header = format!("--- {}\n[{} bytes omitted]\n", rel.display(), meta.len());
                if excerpt.len() + header.len() <= MAX_PORTABLE_PATCH_BYTES {
                    excerpt.push_str(&header);
                }
                truncated = true;
                continue;
            }
            if let Ok(file) = OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
                .open(&path)
                && file.metadata().is_ok_and(|m| m.is_file())
            {
                let mut bytes = Vec::new();
                if file
                    .take(MAX_SCRATCH_FILE_BYTES)
                    .read_to_end(&mut bytes)
                    .is_ok()
                    && let Ok(text) = std::str::from_utf8(&bytes)
                {
                    let block = format!("--- {}\n{}\n", rel.display(), text.trim_end());
                    let rem = MAX_PORTABLE_PATCH_BYTES.saturating_sub(excerpt.len());
                    if block.len() <= rem {
                        excerpt.push_str(&block);
                    } else {
                        excerpt.push_str(&block[..block.floor_char_boundary(rem)]);
                        truncated = true;
                    }
                }
            }
        }
    }
    (
        files_count,
        (!excerpt.is_empty()).then_some(excerpt),
        truncated,
    )
}

fn build_move_portable_bundle(
    state_dir: &Path,
    plan: &Plan,
    presentation: &Presentation,
    timeline: &Timeline,
    commit: Option<String>,
    extras: &MoveSidecarExtras,
) -> PortableTaskBundle {
    let source_host_id = plan.source.host.to_string();
    let target_host_id = plan.target_host.to_string();
    let native_thread = plan.source.native.as_str();
    let (objective, handoff_excerpt, total_items, omitted_items) =
        portable_objective_and_excerpt(timeline, &presentation.title);
    let effective_state = if state_dir.as_os_str().is_empty() {
        extras.host_dir.as_path()
    } else {
        state_dir
    };
    let workspace = capture_portable_workspace_snapshot(
        effective_state,
        extras.codex_home.as_deref(),
        &plan.source.scope,
        Some(native_thread),
        commit,
    );
    let project_id = canonical_project_id(&plan.source.scope.project);
    let freshness = FreshnessContext::for_local_host(&source_host_id, std::iter::empty());
    let mem_root = if extras.host_dir.as_os_str().is_empty() {
        state_dir
    } else {
        extras.host_dir.as_path()
    };
    let raw_memories = MemoryStore::open(ox_memory::store_path_for(mem_root))
        .list_for_project_id(&project_id, &source_host_id, Sensitivity::LocalOnly)
        .unwrap_or_default();
    let (selected_memories, withheld_sensitive_memories, _, _) = select_portable_memories(
        &raw_memories,
        &project_id,
        &source_host_id,
        Some(&target_host_id),
        &plan.target_scope.route,
        &freshness,
    );
    let (memories, withheld_unshared_memories, memory_transfer_disabled) =
        if extras.allow_memory_transfer {
            (selected_memories, 0, false)
        } else {
            let omitted = selected_memories.len();
            (Vec::new(), omitted, true)
        };
    let ledger = crate::durable::Ledger::open(state_dir).ok();
    let queued_prompt_items: Vec<ox_desk_core::mentions::QueuedPrompt> = extras
        .queued_prompts
        .clone()
        .unwrap_or_else(|| {
            ledger
                .as_ref()
                .and_then(|db| {
                    db.restore_queues(&plan.source.scope)
                        .0
                        .remove(native_thread)
                })
                .unwrap_or_default()
        })
        .into_iter()
        .filter(|q| q.attachments.is_empty() && q.valid())
        .collect();
    let queued_prompts: Vec<String> = queued_prompt_items
        .iter()
        .map(|q| ox_desk_core::mentions::attributed(&q.text, &q.contexts))
        .collect();
    let mut workers = extras.workers.clone();
    if let Some(db) = &ledger {
        for job in db.data.forwarded.values() {
            if let Some(worker) = job.portable_worker_summary(&plan.source.scope, native_thread)
                && !workers.iter().any(|w| w.job_id == worker.job_id)
            {
                workers.push(worker);
            }
        }
        workers.sort_by_key(|w| w.job_id);
    }
    let mut verification_parts = Vec::new();
    if let Some(res) = presentation.last_result.as_ref() {
        verification_parts.push(format!("Last turn {}: {:?}", res.turn, res.outcome));
    }
    if let Some(pr_summary) = extras.pr_watch_summary.as_ref().filter(|s| !s.is_empty()) {
        verification_parts.push(pr_summary.clone());
    }
    let verification_summary =
        (!verification_parts.is_empty()).then(|| verification_parts.join(" · "));

    PortableTaskBundle {
        schema_version: PORTABLE_TASK_SCHEMA_VERSION,
        created_at: now_secs(),
        source_host_id: source_host_id.clone(),
        source_host_name: source_host_id,
        source_session: native_thread.to_owned(),
        source_route: plan.source.scope.route.clone(),
        title: presentation.title.clone(),
        objective,
        handoff_excerpt,
        total_items,
        omitted_items,
        context_chips: extras.context_chips.clone(),
        queued_prompts,
        queued_prompt_items,
        workspace,
        workers,
        verification_summary,
        memories,
        withheld_sensitive_memories,
        withheld_unshared_memories,
        memory_transfer_disabled,
    }
}

pub(crate) fn verified_file(path: &Path, spec: &FileSpec) -> io::Result<File> {
    let mut file = File::open(path)?;
    if file.metadata()?.len() != spec.bytes || checksum(&mut file)? != spec.sha256 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "A move file failed its integrity check.",
        ));
    }
    file.rewind()?;
    Ok(file)
}

pub(crate) fn plan_digest(plan: &Plan) -> io::Result<[u8; 32]> {
    Ok(Sha256::digest(serde_json::to_vec(plan)?).into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::move_ledger::Owner;
    use ox_desk_core::{
        host_protocol::{Scope, TimelineItem},
        runtime::Route,
    };
    use ox_memory::{Kind, NewMemory};
    use std::process::Command;
    use uuid::Uuid;

    fn init_git_repo(dir: &Path) {
        fs::create_dir_all(dir).unwrap();
        for args in [
            &["init"][..],
            &["config", "user.email", "ox@example.com"],
            &["config", "user.name", "OX"],
        ] {
            assert!(
                Command::new("git")
                    .args(args)
                    .current_dir(dir)
                    .status()
                    .unwrap()
                    .success()
            );
        }
        fs::write(dir.join("README.md"), "# OX\n").unwrap();
        assert!(
            Command::new("git")
                .args(["add", "."])
                .current_dir(dir)
                .status()
                .unwrap()
                .success()
        );
        assert!(
            Command::new("git")
                .args(["commit", "-m", "init"])
                .current_dir(dir)
                .status()
                .unwrap()
                .success()
        );
    }

    #[test]
    fn bundle_captures_portable_sidecar_excludes_local_only_and_preserves_legacy_recover() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let state = root.join("state");
        fs::create_dir_all(&state).unwrap();
        let repo = root.join("repo");
        init_git_repo(&repo);
        // Dirty working tree file + a symlink pointing outside the repo!
        fs::write(repo.join("README.md"), "# OX\nupdated line\n").unwrap();
        let secret_outside = root.join("outside-secret.txt");
        fs::write(&secret_outside, "TOP_SECRET_OUTSIDE_REPO").unwrap();
        std::os::unix::fs::symlink(&secret_outside, repo.join("escape-link.txt")).unwrap();

        let source_host = Uuid::new_v4();
        let target_host = Uuid::new_v4();
        let store = MemoryStore::open(ox_memory::store_path_for(&state));
        let project_id = canonical_project_id(&repo);
        store
            .upsert(NewMemory {
                id: None,
                scope: ox_memory::Scope::Project(project_id.clone()),
                kind: Kind::Preference,
                sensitivity: Sensitivity::Private,
                text: "Run cargo test --locked before pushing.".into(),
                tags: vec![],
                pin: true,
                source_host: source_host.to_string(),
            })
            .unwrap();
        store
            .upsert(NewMemory {
                id: None,
                scope: ox_memory::Scope::Project(project_id),
                kind: Kind::Fact,
                sensitivity: Sensitivity::LocalOnly,
                text: "LOCAL_ONLY_TOKEN_PATH=/dev/shm/local".into(),
                tags: vec![],
                pin: true,
                source_host: source_host.to_string(),
            })
            .unwrap();

        let scope = Scope {
            project: repo.clone(),
            route: Route::CODEX_SUBSCRIPTION,
        };
        let plan = Plan {
            id: Uuid::new_v4(),
            session: Uuid::new_v4(),
            source: Owner {
                host: source_host,
                generation: 1,
                scope: scope.clone(),
                native: "native-1".into(),
            },
            target_host,
            target_scope: scope,
        };
        let timeline = Timeline {
            items: vec![
                TimelineItem {
                    id: "u1".into(),
                    turn: "t1".into(),
                    role: "user".into(),
                    text: "Implement portable task bundles safely".into(),
                    revision: 1,
                    detail: serde_json::Value::Null,
                },
                TimelineItem {
                    id: "a1".into(),
                    turn: "t1".into(),
                    role: "assistant".into(),
                    text: "Captured working tree and filtered memories.".into(),
                    revision: 1,
                    detail: serde_json::Value::Null,
                },
            ],
            detail: serde_json::json!({"ready": true}),
            ..Default::default()
        };
        let presentation = Presentation {
            title: "Portable task test".into(),
            updated_at: 1_800_000_000,
            last_result: None,
            model_provider: "openai".into(),
        };

        let bundle = Bundle::capture(&state, &plan, presentation, &timeline).unwrap();
        let portable = bundle
            .portable_task()
            .unwrap()
            .expect("portable sidecar written");
        assert_eq!(portable.schema_version, PORTABLE_TASK_SCHEMA_VERSION);
        assert_eq!(portable.objective, "Implement portable task bundles safely");
        assert_eq!(portable.memories.len(), 1);
        assert_eq!(portable.withheld_sensitive_memories, 1);
        assert!(
            !serde_json::to_string(&portable)
                .unwrap()
                .contains("LOCAL_ONLY_TOKEN_PATH"),
            "LocalOnly memory leaked into portable bundle!"
        );
        assert!(
            !serde_json::to_string(&portable)
                .unwrap()
                .contains("TOP_SECRET_OUTSIDE_REPO"),
            "Symlink target outside repo leaked into portable bundle!"
        );
        assert!(portable.workspace.dirty_files >= 1);

        // Simulating a legacy move_bundle directory (3-file manifest without `portable_task`
        // and no `portable-task-v1.json`): Bundle::recover MUST open cleanly with `None`.
        let legacy_manifest = bundle.manifest_for_peer(false);
        assert!(legacy_manifest.portable_task.is_none());
        fs::write(
            bundle.directory().join(MANIFEST),
            serde_json::to_vec(&legacy_manifest).unwrap(),
        )
        .unwrap();
        fs::remove_file(bundle.directory().join(PORTABLE_BUNDLE_FILENAME)).unwrap();
        let legacy = Bundle::recover(&state, &plan).unwrap();
        assert_eq!(legacy.portable_task().unwrap(), None);
    }

    #[test]
    fn snapshot_reports_exact_git_head_commit_across_clean_dirty_untracked_and_unborn_repos_and_uses_native_thread_id()
     {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let state = root.join("state");
        fs::create_dir_all(&state).unwrap();

        // 1. Unborn Git repository (`git init` with zero commits): `head_commit` MUST be `None`!
        let unborn = root.join("unborn-repo");
        fs::create_dir_all(&unborn).unwrap();
        assert!(
            Command::new("git")
                .args(["init", "-q"])
                .current_dir(&unborn)
                .status()
                .unwrap()
                .success()
        );
        fs::write(unborn.join("draft.rs"), "pub fn draft() {}\n").unwrap();
        let unborn_scope = Scope {
            project: unborn,
            route: Route::CODEX_SUBSCRIPTION,
        };
        let unborn_snap =
            capture_portable_workspace_snapshot(&state, None, &unborn_scope, None, None);
        assert_eq!(
            unborn_snap.head_commit, None,
            "unborn Git repository must report head_commit: None"
        );
        assert_eq!(unborn_snap.dirty_files, 1);

        // 2. Clean committed Git repository: `head_commit` MUST equal `git rev-parse --verify HEAD`
        //    (40-char Git OID, NEVER the 64-char SHA-256 of the empty diff patch!).
        let repo = root.join("committed-repo");
        init_git_repo(&repo);
        let head_out = Command::new("git")
            .args(["rev-parse", "--verify", "HEAD"])
            .current_dir(&repo)
            .output()
            .unwrap();
        assert!(head_out.status.success());
        let expected_oid = String::from_utf8(head_out.stdout)
            .unwrap()
            .trim()
            .to_owned();
        assert_eq!(expected_oid.len(), 40);

        let scope = Scope {
            project: repo.clone(),
            route: Route::CODEX_SUBSCRIPTION,
        };
        let clean_snap = capture_portable_workspace_snapshot(&state, None, &scope, None, None);
        assert_eq!(
            clean_snap.head_commit.as_deref(),
            Some(expected_oid.as_str())
        );
        assert_eq!(clean_snap.dirty_files, 0);

        // 3. Untracked-only Git repository: `head_commit` still equals `expected_oid`, `dirty_files == 1`.
        fs::write(repo.join("untracked.txt"), "new untracked content\n").unwrap();
        let untracked_snap = capture_portable_workspace_snapshot(&state, None, &scope, None, None);
        assert_eq!(
            untracked_snap.head_commit.as_deref(),
            Some(expected_oid.as_str())
        );
        assert_eq!(untracked_snap.dirty_files, 1);
        assert!(
            untracked_snap
                .patch_excerpt
                .as_deref()
                .unwrap_or_default()
                .contains("new untracked content")
        );

        // 4. Dirty tracked + untracked Git repository: `head_commit` still equals `expected_oid`.
        fs::write(repo.join("README.md"), "# OX\ndirty tracked edit\n").unwrap();
        let dirty_snap = capture_portable_workspace_snapshot(&state, None, &scope, None, None);
        assert_eq!(
            dirty_snap.head_commit.as_deref(),
            Some(expected_oid.as_str())
        );
        assert_eq!(dirty_snap.dirty_files, 2);
        assert!(dirty_snap.additions >= 1);

        // 5. `build_move_portable_bundle` looks up prompt queues & checkpoints by `plan.source.native`
        //    (NOT `plan.session` UUID)!
        let mut ledger = crate::durable::Ledger::open(&state).unwrap();
        ledger
            .save_queue(
                &scope,
                "native-thread-42",
                &[ox_desk_core::mentions::QueuedPrompt {
                    id: "q1".into(),
                    text: "Verify clippy after move".into(),
                    ..Default::default()
                }],
                None,
            )
            .unwrap();
        let plan = Plan {
            id: Uuid::new_v4(),
            session: Uuid::new_v4(),
            source: Owner {
                host: Uuid::new_v4(),
                generation: 1,
                scope: scope.clone(),
                native: "native-thread-42".into(),
            },
            target_host: Uuid::new_v4(),
            target_scope: scope,
        };
        let presentation = Presentation {
            title: "Move native lookup".into(),
            updated_at: 1_800_000_000,
            last_result: None,
            model_provider: "openai".into(),
        };
        let built = build_move_portable_bundle(
            &state,
            &plan,
            &presentation,
            &Timeline::default(),
            None,
            &MoveSidecarExtras::for_state(&state),
        );
        assert_eq!(built.source_session, "native-thread-42");
        assert_eq!(built.queued_prompts, vec!["Verify clippy after move"]);
        assert_eq!(
            built.workspace.head_commit.as_deref(),
            Some(expected_oid.as_str())
        );
    }

    #[test]
    fn scratch_workspace_nofollow_refuses_symlinks() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let scratch = root.join("scratch");
        fs::create_dir_all(&scratch).unwrap();
        fs::write(scratch.join("notes.txt"), "safe note\n").unwrap();
        let outside = root.join("outside.txt");
        fs::write(&outside, "DO_NOT_FOLLOW_SYMLINK").unwrap();
        std::os::unix::fs::symlink(&outside, scratch.join("link.txt")).unwrap();

        let (count, excerpt, _) =
            scan_regular_workspace_nofollow(&scratch, &root.join("state"), None);
        assert_eq!(count, 1);
        let text = excerpt.unwrap();
        assert!(text.contains("safe note"));
        assert!(!text.contains("DO_NOT_FOLLOW_SYMLINK"));
    }

    #[test]
    fn scratch_workspace_snapshot_excludes_protected_secret_files_and_directories() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let scratch = root.join("scratch");
        fs::create_dir_all(&scratch).unwrap();

        // Direct credential files inside a non-Git scratch directory.
        fs::write(
            scratch.join("ox-api-keys.json"),
            "{\"openai\":\"sk-live-secret\"}\n",
        )
        .unwrap();
        fs::write(
            scratch.join("auth.json"),
            "{\"access_token\":\"jwt-live-secret\"}\n",
        )
        .unwrap();
        fs::write(
            scratch.join("iroh-key.json"),
            "{\"secret_key\":\"iroh-private-secret\"}\n",
        )
        .unwrap();
        fs::write(
            scratch.join("relay.json"),
            "{\"token\":\"relay-operator-secret\"}\n",
        )
        .unwrap();
        fs::write(
            scratch.join("mobile-push-relay.json"),
            "{\"token\":\"push-relay-secret\"}\n",
        )
        .unwrap();

        // Nested Codex/Claude/OX secret directories and host state directory inside the scratch folder.
        let nested_codex = scratch.join(".codex");
        fs::create_dir_all(&nested_codex).unwrap();
        fs::write(
            nested_codex.join("auth.json"),
            "{\"refresh_token\":\"nested-codex-secret\"}\n",
        )
        .unwrap();
        let nested_claude = scratch.join(".claude");
        fs::create_dir_all(&nested_claude).unwrap();
        fs::write(
            nested_claude.join(".credentials.json"),
            "{\"claudeAiOauth\":\"nested-claude-secret\"}\n",
        )
        .unwrap();
        let state_dir = scratch.join("host-state");
        fs::create_dir_all(&state_dir).unwrap();
        fs::write(
            state_dir.join("remote.json"),
            "{\"pairing\":\"host-state-secret\"}\n",
        )
        .unwrap();
        let vault_dir = scratch.join("secrets-tmp");
        fs::create_dir_all(&vault_dir).unwrap();
        fs::write(vault_dir.join("lease.txt"), "vault-lease-secret\n").unwrap();

        // One legitimate source file.
        fs::write(scratch.join("notes.txt"), "hello portable scratch\n").unwrap();

        let scope = Scope {
            project: scratch.clone(),
            route: Route::CODEX_SUBSCRIPTION,
        };
        for codex_opt in [None, Some(scratch.as_path()), Some(nested_codex.as_path())] {
            let snap =
                capture_portable_workspace_snapshot(&state_dir, codex_opt, &scope, None, None);
            assert_eq!(
                snap.dirty_files, 1,
                "only notes.txt must be counted in dirty_files (codex_home={codex_opt:?})"
            );
            let excerpt = snap
                .patch_excerpt
                .as_deref()
                .expect("notes.txt excerpt must be present");
            assert_eq!(excerpt, "--- notes.txt\nhello portable scratch\n");
            for forbidden in [
                "ox-api-keys.json",
                "auth.json",
                "iroh-key.json",
                "relay.json",
                "mobile-push-relay.json",
                ".credentials.json",
                "remote.json",
                "secrets-tmp",
                "sk-live-secret",
                "jwt-live-secret",
                "iroh-private-secret",
                "relay-operator-secret",
                "push-relay-secret",
                "nested-codex-secret",
                "nested-claude-secret",
                "host-state-secret",
                "vault-lease-secret",
            ] {
                assert!(
                    !excerpt.contains(forbidden),
                    "leaked protected secret {forbidden} into scratch patch_excerpt: {excerpt}"
                );
            }
        }
    }

    #[test]
    fn write_portable_sidecar_rejects_oversized_bundle_at_serialization() {
        let tmp = tempfile::tempdir().unwrap();
        let huge_text = "x"
            .repeat((ox_host_web::move_manifest::MAX_PORTABLE_TASK_SIDECAR_BYTES as usize) + 1024);
        let bundle = PortableTaskBundle {
            source_host_id: "host-a".into(),
            source_host_name: "Host A".into(),
            source_session: "thread-1".into(),
            title: "Oversized".into(),
            objective: huge_text,
            ..Default::default()
        };
        let err = write_portable_sidecar(tmp.path(), &bundle)
            .expect_err("oversized sidecar must fail at serialization");
        assert!(
            err.to_string().contains("exceeds size limit"),
            "unexpected error: {err}"
        );
        assert!(
            !tmp.path().join(PORTABLE_BUNDLE_FILENAME).exists(),
            "oversized sidecar file must not be written to disk"
        );
    }
}
