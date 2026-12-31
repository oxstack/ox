//! Only the session owner resolves an opaque turn ID to a local ref.
use super::*;
use ox_desk_core::host_protocol::{CheckpointOperation, Scope, SessionView};
use ox_worktree::checkpoint::Checkout;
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
        Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(vec![]),
        Err(e) => Err(e),
    }
}
fn checkout<T>(
    root: &Path,
    policy: &GitDiffPolicy,
    operation: impl FnOnce(&Checkout) -> io::Result<T>,
) -> io::Result<T> {
    let temp = tempfile::tempdir()?;
    operation(&Checkout {
        root,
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
        "refs/ox/checkpoints/{}/{}-{:016x}",
        digest(scope, id),
        timestamp,
        getrandom::u64().map_err(io::Error::other)?
    );
    git.git(&["update-ref", &reference, &snapshot.oid, ""])?;
    Ok(Point {
        turn: String::new(),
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
            .filter(|p| !p.safety)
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
            !p.safety
                && p.turn == turn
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
        Ok(build_view_from_patch(label.into(), patch, &scoped, policy))
    })
    .unwrap_or_else(|e| GitDiffView {
        source_label: label.into(),
        error: Some(e.to_string()),
        ..Default::default()
    })
}
pub(crate) fn apply(
    scope: &Scope,
    id: &str,
    turn: &str,
    op: &CheckpointOperation,
    policy: &GitDiffPolicy,
    shared: bool,
) -> io::Result<PathBuf> {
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
                return Ok(path);
            }
            CheckpointOperation::Restore { allow_shared } => {
                if shared && !allow_shared {
                    return Err(io::Error::other(
                        ox_desk_core::host_protocol::SHARED_CHECKOUT_WARNING,
                    ));
                }
                let safety = capture(git, scope, id, "Before file restore", true)?;
                let current = safety.oid.clone();
                save(git, &file(&policy.state_dir, scope, id), safety)?;
                git.restore(&current, &point.oid)?;
            }
            CheckpointOperation::Conversation => {}
        }
        Ok(scope.project.clone())
    })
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
        let inspect = inspect(&scope, "session", "turn", &policy);
        assert!(inspect.error.is_none(), "{:?}", inspect.error);
        assert!(inspect.files.iter().any(|f| f.diff.contains("+after")));
        let fork = apply(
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
        let restore = |allow_shared| {
            apply(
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
        restore(true).unwrap();
        assert_eq!(fs::read_to_string(repo.join("file")).unwrap(), "before");
        assert!(!repo.join("extra").exists());
        assert_eq!(fs::read_to_string(repo.join("ignored")).unwrap(), "private");
        assert_eq!(git(&["rev-parse", "HEAD"]), head);
        assert_eq!(fs::read(repo.join(".git/index")).unwrap(), index);
        let history = load(&path).unwrap();
        assert!(history[0].safety);
        assert_eq!(
            git(&["show", &format!("{}:extra", history[0].reference)]),
            "after"
        );
        fs::write(repo.join("iroh-key.json"), "secret").unwrap();
        assert!(checkout(&repo, &policy, |g| g.snapshot()).is_err());
    }
}
