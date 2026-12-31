//! Working-tree snapshots. The caller supplies an isolated index and bounded Git runner.
use std::{
    fs, io,
    path::{Component, Path},
    time::{Duration, Instant},
};

const FILE_LIMIT: &str = "OX_CHECKPOINT_MAX_FILE_BYTES";
const TOTAL_LIMIT: &str = "OX_CHECKPOINT_MAX_TOTAL_BYTES";

/// Dirty file budgets in bytes. Zero disables the corresponding budget.
#[derive(Clone, Copy)]
pub struct CheckpointLimits {
    pub max_file_bytes: u64,
    pub max_total_bytes: u64,
}

impl Default for CheckpointLimits {
    fn default() -> Self {
        Self {
            max_file_bytes: 8 * 1024 * 1024,
            max_total_bytes: 32 * 1024 * 1024,
        }
    }
}

impl CheckpointLimits {
    pub fn from_env() -> Self {
        let defaults = Self::default();
        let bytes = |key: &str| std::env::var(key).ok()?.parse::<u64>().ok();
        Self {
            max_file_bytes: bytes(FILE_LIMIT).unwrap_or(defaults.max_file_bytes),
            max_total_bytes: bytes(TOTAL_LIMIT).unwrap_or(defaults.max_total_bytes),
        }
    }

    fn check(size: u64, limit: u64, key: &str) -> io::Result<()> {
        if limit != 0 && size > limit {
            return Err(io::Error::other(format!(
                "Checkpoint capture exceeds {key} ({size} > {limit} bytes). Increase it or set {key}=0 on the host for unlimited capture."
            )));
        }
        Ok(())
    }
}

#[derive(Clone, Copy)]
pub struct Checkout<'a> {
    pub root: &'a Path,
    pub limits: CheckpointLimits,
    pub index: &'a Path,
    pub deadline: Instant,
    pub run: Runner,
    pub protected: &'a dyn Fn(&Path) -> bool,
}
pub type Runner = fn(&Path, &Path, &[&str], Duration) -> io::Result<Vec<u8>>;
pub struct Snapshot {
    pub oid: String,
    pub dirty: bool,
}
impl Checkout<'_> {
    pub fn git(&self, args: &[&str]) -> io::Result<String> {
        let remaining = self
            .deadline
            .checked_duration_since(Instant::now())
            .ok_or_else(|| io::Error::other("Git checkpoint timed out"))?;
        String::from_utf8((self.run)(self.root, self.index, args, remaining)?)
            .map(|v| v.trim_end_matches('\n').to_owned())
            .map_err(io::Error::other)
    }
    fn path(&self, name: &str) -> io::Result<std::path::PathBuf> {
        let mut path = self.root.to_owned();
        for part in Path::new(name).components() {
            let Component::Normal(part) = part else {
                return Err(io::Error::other("Invalid checkpoint path"));
            };
            path.push(part);
            if part == ".git"
                || part == ".worktrees"
                || path.is_symlink()
                || (self.protected)(&path)
            {
                return Err(io::Error::other("Protected path in checkpoint"));
            }
        }
        Ok(path)
    }
    pub fn verify_root(&self) -> io::Result<()> {
        if !self.root.join(".git").exists()
            || self.root.canonicalize()? != self.root
            || Path::new(&self.git(&["rev-parse", "--show-toplevel"])?) != self.root
        {
            return Err(io::Error::other("Checkpoints require the repository root"));
        }
        Ok(())
    }
    pub fn snapshot(&self) -> io::Result<Snapshot> {
        self.verify_root()?;
        let head = self.git(&["rev-parse", "--verify", "HEAD^{commit}"])?;
        self.git(&["read-tree", &head])?;
        let status = self.git(&[
            "status",
            "--porcelain=v1",
            "--no-renames",
            "-z",
            "--untracked-files=all",
        ])?;
        if status.is_empty() {
            return Ok(Snapshot {
                oid: head,
                dirty: false,
            });
        }
        let mut total = 0u64;
        let mut names = Vec::new();
        for entry in status.split_terminator('\0') {
            let name = entry
                .get(3..)
                .ok_or_else(|| io::Error::other("Invalid Git status"))?;
            // Git reports linked worktrees as untracked directories when
            // the project has no .worktrees entry in its ignore file.
            if name.starts_with(".worktrees/") {
                continue;
            }
            let path = self.path(name)?;
            match fs::symlink_metadata(&path) {
                Ok(meta) => {
                    if !meta.is_file() {
                        return Err(io::Error::other(
                            "Checkpoint includes a nested checkout or unsupported file",
                        ));
                    }
                    CheckpointLimits::check(meta.len(), self.limits.max_file_bytes, FILE_LIMIT)?;
                    total = total.saturating_add(meta.len());
                    CheckpointLimits::check(total, self.limits.max_total_bytes, TOTAL_LIMIT)?;
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(e),
            }
            names.push(name)
        }
        if names.is_empty() {
            return Ok(Snapshot {
                oid: head,
                dirty: false,
            });
        }
        for chunk in names.chunks(32) {
            let mut args = vec!["add", "-A", "--"];
            args.extend_from_slice(chunk);
            self.git(&args)?;
        }
        let tree = self.git(&["write-tree"])?;
        let oid = self.git(&[
            "commit-tree",
            "--no-gpg-sign",
            &tree,
            "-p",
            &head,
            "-m",
            "OX turn checkpoint",
        ])?;
        Ok(Snapshot { oid, dirty: true })
    }
    /// The private index contains the current snapshot, including untracked files.
    /// Only touch paths in the delta. Never replace an ignored file.
    pub fn restore(&self, current: &str, target: &str, safety_ref: &str) -> io::Result<()> {
        let fresh = || Self {
            deadline: Instant::now() + Duration::from_secs(5),
            ..*self
        };
        let git = fresh();
        git.restore_inner(current, target, &fresh)
            .map_err(|e| io::Error::other(format!("{e}. Safety snapshot: {safety_ref}")))
    }
    fn restore_inner(
        &self,
        current: &str,
        target: &str,
        fresh: &impl Fn() -> Self,
    ) -> io::Result<()> {
        self.verify_root()?;
        let changes = self.git(&[
            "diff",
            "--no-renames",
            "--name-status",
            "-z",
            current,
            target,
        ])?;
        let mut fields = changes.split_terminator('\0');
        let mut paths = Vec::new();
        while let Some(status) = fields.next() {
            let name = fields
                .next()
                .ok_or_else(|| io::Error::other("Missing Git path"))?;
            let path = self.path(name)?;
            if status == "A" && path.try_exists()? || path.is_dir() {
                return Err(io::Error::other("Restore would overwrite uncaptured files"));
            }
            paths.push(name);
        }
        for (i, chunk) in paths.chunks(32).enumerate() {
            if let Err(error) = self.write_paths(target, chunk) {
                // Git can write part of the failing chunk. Reverse the delta
                // against the target index so additions are removed as well.
                let rollback = fresh();
                let mut failed = rollback.git(&["read-tree", target]).is_err();
                for changed in paths.chunks(32).take(i + 1) {
                    failed |= rollback.write_paths(current, changed).is_err();
                }
                let outcome = if failed {
                    "Rollback incomplete"
                } else {
                    "Rolled back to the safety snapshot"
                };
                return Err(io::Error::other(format!("{error}. {outcome}")));
            }
        }
        Ok(())
    }
    fn write_paths(&self, target: &str, paths: &[&str]) -> io::Result<()> {
        let mut args = vec!["restore", "--worktree", "--source", target, "--"];
        args.extend_from_slice(paths);
        self.git(&args)?;
        Ok(())
    }
}
