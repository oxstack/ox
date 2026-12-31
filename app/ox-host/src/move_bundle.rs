//! Capture a frozen source's complete transcript and working tree for staging.
use crate::{
    move_archive::{Archive, checksum},
    move_ledger::Plan,
};
use ox_desk_core::{
    handoff::portable_objective_and_excerpt,
    host_protocol::{GitDiffScope, SessionResult, SessionView, Timeline},
    portable_task::{
        PORTABLE_BUNDLE_FILENAME, PORTABLE_TASK_SCHEMA_VERSION, PortableTaskBundle,
        PortableWorkspaceSnapshot, select_portable_memories,
    },
};
use ox_host_service::checkout::Snapshot;
use ox_host_web::move_manifest::{CHECKOUT, FileSpec, Manifest, PLAN, TRANSCRIPT};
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

pub(crate) struct Bundle {
    directory: PathBuf,
    pub(crate) manifest: Manifest,
}

impl Bundle {
    pub(crate) fn capture(
        staging: &Path,
        plan: &Plan,
        presentation: Presentation,
        timeline: &Timeline,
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
        // alongside the legacy `manifest.json` files so newer hosts/tools can inspect
        // objective, handoff excerpt, dirty workspace summary, and sensitivity-filtered memories
        // while keeping `Manifest` 100% compatible with older releases.
        let portable = build_move_portable_bundle(
            staging,
            plan,
            &presentation,
            timeline,
            Some(snapshot.commit.clone()),
        );
        write_portable_sidecar(stage.path(), &portable)?;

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
        Ok(Self {
            directory,
            manifest,
        })
    }

    pub(crate) fn directory(&self) -> &Path {
        &self.directory
    }

    pub(crate) fn recover(staging: &Path, plan: &Plan) -> io::Result<Self> {
        Self::open(staging.join(OUTGOING).join(plan.id.to_string()), plan)
    }

    /// Read the additive [`PortableTaskBundle`] sidecar if present; returns `Ok(None)`
    /// for legacy `move_bundle` directories created by older OX releases.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn portable_task(&self) -> io::Result<Option<PortableTaskBundle>> {
        read_portable_sidecar(&self.directory)
    }
}

fn write_portable_sidecar(stage_dir: &Path, bundle: &PortableTaskBundle) -> io::Result<()> {
    let target = stage_dir.join(PORTABLE_BUNDLE_FILENAME);
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(target)?;
    let bytes = serde_json::to_vec_pretty(bundle)?;
    file.write_all(&bytes)?;
    file.sync_all()
}

/// Safely read `portable-task-v1.json` with `O_NOFOLLOW` and a bounded 8 MiB cap.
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
    file.take(8 * 1024 * 1024 + 1).read_to_end(&mut buf)?;
    if buf.len() > 8 * 1024 * 1024 {
        return Err(io::Error::other("Portable task bundle exceeds size limit."));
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
    if scope.project.join(".git").exists() {
        let view = crate::worktrees::read_git_diff(
            &scope.project,
            &GitDiffScope::Uncommitted,
            Vec::new(),
            &policy,
        );
        if view.error.is_none() {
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
            return PortableWorkspaceSnapshot {
                repository,
                head_commit: view.snapshot_refs.first().cloned().or(fallback_commit),
                branch: view.head_label,
                checkpoint_ref,
                dirty_files: view.files.len() + view.omitted_files,
                additions,
                deletions,
                patch_excerpt: (!patch.is_empty()).then_some(patch),
                patch_truncated: truncated,
            };
        }
    }

    // Non-Git / scratch workspace fallback: bounded `O_NOFOLLOW` scan inside `scope.project`
    // that refuses symlinks, never follows parent `..`, and skips `.git` / hidden state.
    let (dirty_files, excerpt, truncated) = scan_regular_workspace_nofollow(&scope.project);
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
/// directory and file step (`symlink_metadata` + `O_NOFOLLOW`) and never escaping `root`.
fn scan_regular_workspace_nofollow(root: &Path) -> (usize, Option<String>, bool) {
    let Ok(root_meta) = fs::symlink_metadata(root) else {
        return (0, None, false);
    };
    if root_meta.file_type().is_symlink() || !root_meta.is_dir() {
        return (0, None, false);
    }
    let Ok(canon_root) = root.canonicalize() else {
        return (0, None, false);
    };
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
) -> PortableTaskBundle {
    let source_host_id = plan.source.host.to_string();
    let target_host_id = plan.target_host.to_string();
    let (objective, handoff_excerpt, total_items, omitted_items) =
        portable_objective_and_excerpt(timeline, &presentation.title);
    let workspace = capture_portable_workspace_snapshot(
        state_dir,
        None,
        &plan.source.scope,
        Some(&plan.session.to_string()),
        commit,
    );
    let project_id = canonical_project_id(&plan.source.scope.project);
    let freshness = FreshnessContext::for_local_host(&source_host_id, std::iter::empty());
    let raw_memories = MemoryStore::open(ox_memory::store_path_for(state_dir))
        .list_for_project_id(&project_id, &source_host_id, Sensitivity::LocalOnly)
        .unwrap_or_default();
    let (memories, withheld_sensitive_memories, _, _) = select_portable_memories(
        &raw_memories,
        &project_id,
        &source_host_id,
        Some(&target_host_id),
        &plan.target_scope.route,
        &freshness,
    );
    let queued_prompts = crate::durable::Ledger::open(state_dir)
        .ok()
        .and_then(|db| {
            db.restore_queues(&plan.source.scope)
                .0
                .remove(&plan.session.to_string())
        })
        .unwrap_or_default()
        .into_iter()
        .map(|q| q.text)
        .collect();
    let verification_summary = presentation
        .last_result
        .as_ref()
        .map(|res| format!("Last turn {}: {:?}", res.turn, res.outcome));

    PortableTaskBundle {
        schema_version: PORTABLE_TASK_SCHEMA_VERSION,
        created_at: now_secs(),
        source_host_id: source_host_id.clone(),
        source_host_name: source_host_id,
        source_session: plan.session.to_string(),
        source_route: plan.source.scope.route.clone(),
        title: presentation.title.clone(),
        objective,
        handoff_excerpt,
        total_items,
        omitted_items,
        context_chips: Vec::new(),
        queued_prompts,
        workspace,
        workers: Vec::new(),
        verification_summary,
        memories,
        withheld_sensitive_memories,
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

        // Removing portable-task-v1.json simulates a legacy move_bundle directory:
        // Bundle::recover MUST still open it cleanly with `portable_task() == None`.
        fs::remove_file(bundle.directory().join(PORTABLE_BUNDLE_FILENAME)).unwrap();
        let legacy = Bundle::recover(&state, &plan).unwrap();
        assert_eq!(legacy.portable_task().unwrap(), None);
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

        let (count, excerpt, _) = scan_regular_workspace_nofollow(&scratch);
        assert_eq!(count, 1);
        let text = excerpt.unwrap();
        assert!(text.contains("safe note"));
        assert!(!text.contains("DO_NOT_FOLLOW_SYMLINK"));
    }
}
