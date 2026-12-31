//! Only the session owner resolves an opaque turn ID to a local ref.
use super::*;
use ox_desk_core::host_protocol::{CheckpointOperation, Scope, SessionView};
use ox_worktree::checkpoint::{Checkout, CheckpointLimits};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    io,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

#[derive(Serialize, Deserialize, Clone)]
pub(crate) struct Point {
    turn: String,
    reference: String,
    oid: String,
    timestamp: u64,
    summary: String,
    dirty: bool,
    #[serde(default)]
    safety: bool,
    #[serde(flatten)]
    extra: serde_json::Map<String, serde_json::Value>,
}
pub(crate) struct Pending {
    point: Point,
    previous: Option<String>,
}
#[derive(Default)]
pub(crate) struct History {
    pending: std::collections::HashMap<(Scope, Option<String>), Pending>,
    cache: std::collections::HashMap<PathBuf, Vec<Point>>,
}
fn digest(scope: &Scope, id: &str) -> String {
    hex::encode(Sha256::digest(serde_json::to_vec(&(scope, id)).unwrap()))
}
fn file(state: &Path, scope: &Scope, id: &str) -> PathBuf {
    state
        .join("checkpoints")
        .join(digest(scope, id))
        .join("turn-checkpoints-v1.json")
}
fn load(path: &Path) -> io::Result<Vec<Point>> {
    match fs::read(path) {
        Ok(bytes) => {
            let mut points: Vec<Point> = serde_json::from_slice(&bytes)?;
            for point in &mut points {
                if point.safety {
                    point.turn = safety_id(&point.reference);
                    point.summary = "Pre-rewind safety".into();
                }
            }
            Ok(points)
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(vec![]),
        Err(e) => Err(e),
    }
}
pub(crate) fn checkout<T>(
    root: &Path,
    policy: &GitDiffPolicy,
    operation: impl FnOnce(&Checkout) -> io::Result<T>,
) -> io::Result<T> {
    let temp = tempfile::tempdir()?;
    operation(&Checkout {
        root,
        limits: CheckpointLimits::from_env(),
        index: &temp.path().join("index"),
        deadline: Instant::now() + Duration::from_secs(5),
        run: results::checkpoint_git,
        protected: &|path| {
            (!policy.state_dir.as_os_str().is_empty() && path.starts_with(&policy.state_dir))
                || crate::workspace_files::is_protected_ox_secret(
                    path,
                    &policy.state_dir,
                    policy.codex_home.as_deref(),
                )
        },
    })
}
fn safety_id(reference: &str) -> String {
    format!(
        "safety-{}",
        hex::encode(Sha256::digest(reference.as_bytes()))
    )
}

// Sweep only timestamped pending refs. Published turns use a digest, and
// older versions kept timestamped safety refs in the session sidecar.
fn sweep(git: &Checkout, state: &Path, scope: &Scope, id: &str) -> io::Result<()> {
    let prefix = format!("refs/ox/checkpoints/{}/", digest(scope, id));
    let mut saved = load(&file(state, scope, id))?;
    // Both releases see the same Git refs but keep separate sidecars.
    let secondary = crate::rolling::absorb::SECONDARY;
    let peer = if state.ends_with(secondary) {
        state.ancestors().nth(2).unwrap_or(state).to_owned()
    } else {
        state.join(secondary)
    };
    saved.extend(load(&file(&peer, scope, id))?);
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    for line in git
        .git(&["for-each-ref", "--format=%(refname) %(objectname)", &prefix])?
        .lines()
    {
        let Some((name, oid)) = line.split_once(' ') else {
            continue;
        };
        if let Some((time, nonce)) = name.strip_prefix(&prefix).and_then(|s| s.split_once('-'))
            && nonce.len() == 16
            && nonce.bytes().all(|b| b.is_ascii_hexdigit())
            && time
                .parse::<u64>()
                .is_ok_and(|t| now.saturating_sub(t) > 86400)
            && !saved.iter().any(|p| p.reference == name)
        {
            git.git(&["update-ref", "-d", name, oid])?;
        }
    }
    Ok(())
}
fn capture(
    git: &Checkout,
    scope: &Scope,
    id: &str,
    summary: &str,
    safety: bool,
) -> io::Result<Point> {
    let snapshot = git.snapshot()?;
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let reference = format!(
        "refs/ox/checkpoints/{}/{}{}-{:016x}",
        digest(scope, id),
        if safety { "safety-" } else { "" },
        timestamp,
        getrandom::u64().map_err(io::Error::other)?
    );
    git.git(&["update-ref", &reference, &snapshot.oid, ""])?;
    Ok(Point {
        turn: if safety {
            safety_id(&reference)
        } else {
            String::new()
        },
        reference,
        oid: snapshot.oid,
        timestamp,
        summary: summary.chars().take(80).collect(),
        dirty: snapshot.dirty,
        safety,
        extra: Default::default(),
    })
}
fn save(git: &Checkout, path: &Path, point: Point) -> io::Result<Vec<Point>> {
    let result = save_inner(git, path, point.clone());
    if result.is_err() {
        retire(git, &point)
    }
    result
}
fn save_inner(git: &Checkout, path: &Path, point: Point) -> io::Result<Vec<Point>> {
    let mut history = load(path)?;
    history.insert(0, point);
    let expired = history.split_off(history.len().min(32));
    ox_host_service::private_directory(path.parent().unwrap())?;
    ox_desk_core::state_file::write_json(path, &history)?;
    for old in expired {
        retire(git, &old)
    }
    Ok(history)
}
fn retire(git: &Checkout, p: &Point) {
    if p.reference.starts_with("refs/ox/checkpoints/") {
        let _ = git.git(&["update-ref", "-d", &p.reference, &p.oid]);
    }
}
impl History {
    // At scope startup inspect only namespaces with loose pending refs.
    // Capture also sweeps packed refs and linked worktrees.
    pub(crate) fn startup(&self, state: &Path, scope: &Scope, rows: &[SessionView]) {
        let root = scope.project.join(".git/refs/ox/checkpoints");
        if !root.is_dir() {
            return;
        }
        let _ = checkout(&scope.project, &GitDiffPolicy::default(), |git| {
            for id in std::iter::once("opening").chain(rows.iter().map(|row| row.id.as_str())) {
                if fs::read_dir(root.join(digest(scope, id))).is_ok_and(|mut entries| {
                    entries.any(|e| {
                        e.is_ok_and(|entry| entry.file_name().as_encoded_bytes().contains(&b'-'))
                    })
                }) {
                    sweep(git, state, scope, id)?;
                }
            }
            Ok(())
        });
    }
    pub(crate) fn begin(
        &mut self,
        scope: &Scope,
        owner: Option<String>,
        previous: Option<String>,
        summary: &str,
        policy: &GitDiffPolicy,
    ) {
        let key = (scope.clone(), owner.clone());
        let old = self.pending.remove(&key);
        if !scope.project.join(".git").exists() {
            return;
        }
        let point = checkout(&scope.project, policy, |git| {
            if let Some(p) = old {
                retire(git, &p.point)
            }
            sweep(
                git,
                &policy.state_dir,
                scope,
                owner.as_deref().unwrap_or("opening"),
            )?;
            capture(
                git,
                scope,
                owner.as_deref().unwrap_or("opening"),
                summary,
                false,
            )
        });
        if let Ok(point) = point {
            self.pending.insert(key, Pending { point, previous });
        }
    }
    pub(crate) fn cancel(&mut self, scope: &Scope, owner: Option<String>) {
        if let Some(pending) = self.pending.remove(&(scope.clone(), owner)) {
            let _ = checkout(&scope.project, &GitDiffPolicy::default(), |git| {
                retire(git, &pending.point);
                Ok(())
            });
        }
    }
    pub(crate) fn opened(&mut self, scope: &Scope, thread: &str) {
        if let Some(p) = self.pending.remove(&(scope.clone(), None)) {
            self.pending.insert((scope.clone(), Some(thread.into())), p);
        }
    }
    pub(crate) fn project(&mut self, state: &Path, scope: &Scope, row: &mut SessionView) {
        if !scope.project.join(".git").exists() {
            return;
        }
        let path = file(state, scope, &row.id);
        let key = (scope.clone(), Some(row.id.clone()));
        if let Some(result) = row.last_result()
            && self
                .pending
                .get(&key)
                .is_some_and(|p| p.previous.as_ref() != Some(&result.turn))
            && let Some(mut p) = self.pending.remove(&key)
        {
            p.point.turn = result.turn;
            if let Ok(history) = checkout(&scope.project, &GitDiffPolicy::default(), |git| {
                // Only once the harness assigns identifiers can we publish the
                // final ref. Hash both components to keep native IDs opaque.
                let reference = format!(
                    "refs/ox/checkpoints/{}/{}",
                    digest(scope, &row.id),
                    hex::encode(Sha256::digest(p.point.turn.as_bytes()))
                );
                let result = git.git(&["update-ref", &reference, &p.point.oid, ""]);
                retire(git, &p.point);
                result?;
                p.point.reference = reference;
                save(git, &path, p.point)
            }) {
                self.cache.insert(path.clone(), history);
            }
        }
        let history = self
            .cache
            .entry(path.clone())
            .or_insert_with(|| load(&path).unwrap_or_default());
        let points: Vec<_> = history
            .iter()
            .map(|p| {
                serde_json::json!({
                    "turn": p.turn, "summary": p.summary,
                    "timestamp": p.timestamp, "dirty": p.dirty
                })
            })
            .collect();
        if !points.is_empty() {
            row.capabilities
                .push(ox_desk_core::host_protocol::TURN_CHECKPOINTS.into());
            row.detail["turn_checkpoints"] = serde_json::json!(points);
        }
    }
}
fn lookup(git: &Checkout, state: &Path, scope: &Scope, id: &str, turn: &str) -> io::Result<Point> {
    let point = load(&file(state, scope, id))?
        .into_iter()
        .find(|p| {
            p.turn == turn
                && matches!(p.oid.len(), 40 | 64)
                && p.oid.bytes().all(|b| b.is_ascii_hexdigit())
        })
        .ok_or_else(|| io::Error::other("Checkpoint unavailable or expired"))?;
    if !point.reference.starts_with("refs/ox/checkpoints/")
        || git.git(&["rev-parse", "--verify", &point.reference])? != point.oid
    {
        return Err(io::Error::other("Checkpoint ref is missing or changed"));
    }
    Ok(point)
}

/// Latest hidden Git checkpoint reference (`refs/ox/checkpoints/...`) recorded for `(scope, id)`.
pub(crate) fn latest_reference(state: &Path, scope: &Scope, id: &str) -> Option<String> {
    load(&file(state, scope, id))
        .ok()?
        .into_iter()
        .find(|p| p.reference.starts_with("refs/ox/checkpoints/"))
        .map(|p| p.reference)
}

pub(crate) fn inspect(scope: &Scope, id: &str, turn: &str, policy: &GitDiffPolicy) -> GitDiffView {
    let label = "Before turn · working tree";
    checkout(&scope.project, policy, |git| {
        let point = lookup(git, &policy.state_dir, scope, id, turn)?;
        let current = git.snapshot()?;
        let patch = results::bounded_commit_diff_in(
            git.root,
            &point.oid,
            &current.oid,
            None,
            MAX_RAW_DIFF_BYTES,
        )?;
        let scoped = resolve_scoped_workspace(git.root, policy).map_err(io::Error::other)?;
        let mut view = build_view_from_patch(label.into(), patch, &scoped, policy);
        view.snapshot_refs.extend([point.reference, point.oid]);
        view.snapshot_refs.extend(results::head_commit(git.root)?);
        Ok(view)
    })
    .unwrap_or_else(|e| GitDiffView {
        source_label: label.into(),
        error: Some(e.to_string()),
        ..Default::default()
    })
}
pub(crate) fn validate(
    scope: &Scope,
    state: &Path,
    id: &str,
    turn: &str,
    policy: &GitDiffPolicy,
) -> io::Result<()> {
    checkout(&scope.project, policy, |git| {
        lookup(git, state, scope, id, turn).map(|_| ())
    })
}

impl History {
    pub(crate) fn apply(
        &mut self,
        scope: &Scope,
        id: &str,
        turn: &str,
        op: &CheckpointOperation,
        policy: &GitDiffPolicy,
        shared: bool,
    ) -> io::Result<(PathBuf, Option<String>)> {
        checkout(&scope.project, policy, |git| {
            git.verify_root()?;
            let point = lookup(git, &policy.state_dir, scope, id, turn)?;
            match op {
                CheckpointOperation::Fork => {
                    let dir = git.root.join(ox_worktree::DIR);
                    fs::create_dir_all(&dir)?;
                    if dir.canonicalize()? != dir {
                        return Err(io::Error::other("Invalid worktree directory"));
                    }
                    let name = format!(
                        "checkpoint-{:016x}",
                        getrandom::u64().map_err(io::Error::other)?
                    );
                    let path = dir.join(&name);
                    git.git(&[
                        "worktree",
                        "add",
                        "-b",
                        &format!("ox/{name}"),
                        path.to_str()
                            .ok_or_else(|| io::Error::other("Invalid path"))?,
                        &point.oid,
                    ])?;
                    return Ok((path, None));
                }
                CheckpointOperation::Restore { allow_shared } => {
                    if shared && !allow_shared {
                        return Err(io::Error::other(
                            ox_desk_core::host_protocol::SHARED_CHECKOUT_WARNING,
                        ));
                    }
                    let safety = capture(git, scope, id, "Pre-rewind safety", true)?;
                    let current = safety.oid.clone();
                    let reference = safety.reference.clone();
                    let path = file(&policy.state_dir, scope, id);
                    let history = save(git, &path, safety)?;
                    self.cache.insert(path, history);
                    git.restore(&current, &point.oid, &reference)?;
                    return Ok((scope.project.clone(), Some(reference)));
                }
                CheckpointOperation::Conversation => {}
            }
            Ok((scope.project.clone(), None))
        })
    }
}

impl History {
    pub(crate) fn apply_fleet(
        &mut self,
        run: &ox_desk_core::fleet::FleetRun,
        target: &str,
        files: &[String],
        policy: &GitDiffPolicy,
    ) -> io::Result<()> {
        let scope = &run.parent_scope;
        let owner = &run.parent_thread_id;
        checkout(&scope.project, policy, |git| {
            let safety = capture(git, scope, owner, "Before applying Fleet changes", true)?;
            let current = safety.oid.clone();
            let reference = safety.reference.clone();
            if git.git(&["rev-parse", &format!("{current}^{{tree}}")])? != run.snapshot_fingerprint
            {
                retire(git, &safety);
                return Err(io::Error::other(
                    "Conflict: parent checkout changed since launch. Save or rewind those changes before applying.",
                ));
            }
            let path = file(&policy.state_dir, scope, owner);
            self.cache.insert(path.clone(), save(git, &path, safety)?);
            let selected = if files.is_empty() {
                target.to_owned()
            } else {
                for chunk in files.chunks(32) {
                    let mut args = vec!["restore", "--staged", "--source", target, "--"];
                    args.extend(chunk.iter().map(String::as_str));
                    git.git(&args)?;
                }
                let tree = git.git(&["write-tree"])?;
                git.git(&["read-tree", &current])?;
                tree
            };
            git.restore(&current, &selected, &reference)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn command(dir: &Path, args: &[&str]) -> String {
        let out = std::process::Command::new("git")
            .current_dir(dir)
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap().trim().into()
    }
    #[test]
    fn large_dirty_file_can_be_captured_and_restored_with_custom_budgets() {
        let temp = tempfile::tempdir().unwrap();
        let repo = temp.path().canonicalize().unwrap();
        command(&repo, &["init", "-b", "main"]);
        command(
            &repo,
            &[
                "-c",
                "user.name=Tests",
                "-c",
                "user.email=tests@example.org",
                "commit",
                "--no-gpg-sign",
                "--allow-empty",
                "-m",
                "base",
            ],
        );
        let asset = repo.join("asset");
        let bytes = vec![42u8; 8 * 1024 * 1024 + 1];
        fs::write(&asset, &bytes).unwrap();
        checkout(&repo, &GitDiffPolicy::default(), |g| {
            let mut git = Checkout {
                limits: CheckpointLimits::default(),
                ..*g
            };
            let error = git.snapshot().err().unwrap().to_string();
            assert!(error.contains("OX_CHECKPOINT_MAX_FILE_BYTES=0"), "{error}");
            git.limits = CheckpointLimits {
                max_file_bytes: 0,
                max_total_bytes: bytes.len() as u64 - 1,
            };
            let error = git.snapshot().err().unwrap().to_string();
            assert!(error.contains("OX_CHECKPOINT_MAX_TOTAL_BYTES=0"), "{error}");
            git.limits.max_total_bytes = 0;
            let target = git.snapshot()?;
            fs::write(&asset, vec![43u8; bytes.len()])?;
            git.limits.max_file_bytes = bytes.len() as u64;
            let safety = git.snapshot()?;
            git.restore(&safety.oid, &target.oid, "test safety")?;
            assert_eq!(fs::read(&asset)?, bytes);
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn snapshot_fork_and_restore_preserve_branch_index_and_ignored_files() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let repo = root.join("repo");
        fs::create_dir(&repo).unwrap();
        let git = |args: &[&str]| command(&repo, args);
        git(&["init", "-b", "main"]);
        fs::write(repo.join(".gitignore"), "ignored\n").unwrap();
        fs::write(repo.join("file"), "baseline").unwrap();
        git(&["add", "."]);
        git(&[
            "-c",
            "user.name=Tests",
            "-c",
            "user.email=tests@example.org",
            "commit",
            "-m",
            "base",
        ]);
        let head = git(&["rev-parse", "HEAD"]);
        git(&["config", "commit.gpgsign", "true"]);
        git(&["config", "gpg.program", "/nonexistent/failing-gpg"]);
        let scope = Scope {
            project: repo.clone(),
            route: ox_desk_core::runtime::Route::CODEX_SUBSCRIPTION,
        };
        let policy = GitDiffPolicy {
            state_dir: root.join("state"),
            ..Default::default()
        };
        let clean = checkout(&repo, &policy, |g| g.snapshot()).unwrap();
        assert!(!clean.dirty);
        assert_eq!(clean.oid, head);
        fs::write(repo.join("file"), "staged").unwrap();
        git(&["add", "file"]);
        let index = fs::read(repo.join(".git/index")).unwrap();
        fs::write(repo.join("file"), "before").unwrap();
        fs::write(repo.join("untracked"), "before").unwrap();
        fs::write(repo.join("ignored"), "private").unwrap();
        let path = file(&policy.state_dir, &scope, "session");
        checkout(&repo, &policy, |g| {
            let mut p = capture(g, &scope, "session", "change", false)?;
            assert!(p.dirty);
            p.turn = "turn".into();
            save(g, &path, p)
        })
        .unwrap();
        fs::write(repo.join("file"), "after").unwrap();
        fs::write(repo.join("extra"), "after").unwrap();
        let view = inspect(&scope, "session", "turn", &policy);
        assert!(view.error.is_none(), "{:?}", view.error);
        assert!(view.files.iter().any(|f| f.diff.contains("+after")));
        // Inject a failure after Git writes the checkout, with the original
        // capture deadline already spent. Rollback needs a fresh budget too.
        checkout(&repo, &policy, |g| {
            let safety = g.snapshot()?;
            let target = load(&path)?[0].oid.clone();
            let faulty = Checkout {
                deadline: Instant::now(),
                run: |root, index, args, remaining| {
                    let result = results::checkpoint_git(root, index, args, remaining)?;
                    if args[0] == "restore" && !index.with_extension("failed").exists() {
                        fs::write(index.with_extension("failed"), "")?;
                        return Err(io::Error::other("injected failure"));
                    }
                    Ok(result)
                },
                ..*g
            };
            let error = faulty
                .restore(&safety.oid, &target, "refs/ox/checkpoints/test/safety")
                .unwrap_err()
                .to_string();
            assert!(
                error.contains("Rolled back") && error.contains("refs/ox/checkpoints/test/safety"),
                "{error}"
            );
            assert_eq!(fs::read_to_string(repo.join("extra"))?, "after");
            assert_eq!(fs::read_to_string(repo.join("file"))?, "after");
            Ok(())
        })
        .unwrap();
        let mut history = History::default();
        // Fill the history to its retention boundary. Saving the safety
        // point must expire the same entry in memory and on disk.
        let mut full = load(&path).unwrap();
        for n in 1..32 {
            let mut old = full[0].clone();
            old.turn = format!("older-{n}");
            old.reference = format!("refs/ox/checkpoints/test/older-{n}");
            full.push(old);
        }
        ox_desk_core::state_file::write_json(&path, &full).unwrap();
        history.cache.insert(path.clone(), full);
        let (fork, _) = history
            .apply(
                &scope,
                "session",
                "turn",
                &CheckpointOperation::Fork,
                &policy,
                false,
            )
            .unwrap();
        assert_eq!(fs::read_to_string(fork.join("file")).unwrap(), "before");
        assert_eq!(
            fs::read_to_string(fork.join("untracked")).unwrap(),
            "before"
        );
        assert!(!fork.join("ignored").exists());
        assert_eq!(command(&fork, &["status", "--short"]), "");
        let mut restore = |allow_shared| {
            history.apply(
                &scope,
                "session",
                "turn",
                &CheckpointOperation::Restore { allow_shared },
                &policy,
                true,
            )
        };
        assert!(restore(false).is_err());
        assert_eq!(fs::read_to_string(repo.join("file")).unwrap(), "after");
        let (_, safety) = restore(true).unwrap();
        assert_eq!(history.cache[&path].len(), 32);
        assert!(!history.cache[&path].iter().any(|p| p.turn == "older-31"));
        let saved = history.cache[&path][0].clone();
        assert_eq!(safety.as_ref(), Some(&saved.reference));
        assert_eq!(saved.summary, "Pre-rewind safety");
        assert!(
            inspect(&scope, "session", &saved.turn, &policy)
                .error
                .is_none()
        );
        assert_eq!(fs::read_to_string(repo.join("file")).unwrap(), "before");
        assert!(!repo.join("extra").exists());
        assert_eq!(fs::read_to_string(repo.join("ignored")).unwrap(), "private");
        assert_eq!(git(&["rev-parse", "HEAD"]), head);
        assert_eq!(fs::read(repo.join(".git/index")).unwrap(), index);
        history.begin(&scope, None, None, "failed opening", &policy);
        let pending = history.pending[&(scope.clone(), None)]
            .point
            .reference
            .clone();
        history.cancel(&scope, None);
        assert!(git(&["for-each-ref", &pending]).is_empty());
        let orphan = format!(
            "refs/ox/checkpoints/{}/1-0000000000000002",
            digest(&scope, "opening")
        );
        git(&["update-ref", &orphan, &head]);
        history.startup(&policy.state_dir, &scope, &[]);
        assert!(git(&["for-each-ref", &orphan]).is_empty());
        let stale = format!(
            "refs/ox/checkpoints/{}/1-0000000000000001",
            digest(&scope, "session")
        );
        git(&["update-ref", &stale, &head]);
        let peer = policy.state_dir.join(crate::rolling::absorb::SECONDARY);
        let peer_path = file(&peer, &scope, "session");
        ox_host_service::private_directory(peer_path.parent().unwrap()).unwrap();
        let mut peer_safety = saved.clone();
        peer_safety.reference = stale.clone();
        ox_desk_core::state_file::write_json(&peer_path, &[peer_safety]).unwrap();
        checkout(&repo, &policy, |g| {
            sweep(g, &policy.state_dir, &scope, "session")
        })
        .unwrap();
        assert_eq!(git(&["rev-parse", &stale]), head);
        fs::remove_file(peer_path).unwrap();
        checkout(&repo, &policy, |g| {
            sweep(g, &policy.state_dir, &scope, "session")
        })
        .unwrap();
        assert!(git(&["for-each-ref", &stale]).is_empty());
        let saved = history.cache[&path][0].turn.clone();
        history
            .apply(
                &scope,
                "session",
                &saved,
                &CheckpointOperation::Restore { allow_shared: true },
                &policy,
                false,
            )
            .unwrap();
        assert_eq!(fs::read_to_string(repo.join("extra")).unwrap(), "after");
        let history = load(&path).unwrap();
        assert!(history[0].safety);
        assert_eq!(
            git(&["show", &format!("{}:extra", history[1].reference)]),
            "after"
        );
        fs::write(repo.join("iroh-key.json"), "secret").unwrap();
        assert!(checkout(&repo, &policy, |g| g.snapshot()).is_err());
    }
}
