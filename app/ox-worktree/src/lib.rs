//! Git worktrees for OX sessions: create, inspect and remove.
//!
//! A session runs in one checkout, and a linked Git worktree is an ordinary checkout.
//! OX makes one per session under `<repository>/.worktrees/<name>`, on a branch
//! `ox/<name>` started from the source checkout's committed `HEAD`. Keeping the
//! worktree inside its repository means the session still belongs to its project
//! (`ox_desk_core::projects::owner` picks the longest containing folder), so project
//! settings, worker rules and the session tree keep working.
//!
//! Removal is always explicit. A worktree is removed only when it has neither
//! tracked nor untracked changes and no ignored files, because Git's own removal
//! check ignores ignored files and would delete a local `.env` or database with
//! them. The branch is never deleted: every commit stays reachable, so recreating
//! the worktree from the branch restores the session's files.
pub mod checkpoint;
use std::{
    ffi::OsStr,
    fs,
    io::Read,
    os::unix::ffi::OsStrExt as _,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

/// The folder that holds OX worktrees inside a repository.
pub const DIR: &str = ".worktrees";
/// The branch prefix that marks a worktree as one OX made for a session.
pub const BRANCH_PREFIX: &str = "ox/";
/// The root-anchored ignore rule that keeps the worktree folder out of Git status.
const EXCLUDE_RULE: &str = "/.worktrees/";

/// One worktree of a repository, as `git worktree list` reports it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Worktree {
    /// Absolute path of the checkout, as Git reports it.
    pub path: PathBuf,
    /// Short branch name, or None for a detached checkout.
    pub branch: Option<String>,
    /// The commit the checkout currently holds.
    pub head: String,
    /// The repository's own checkout, which OX never removes.
    pub main: bool,
    /// The branch is one OX made (`ox/...`).
    pub ox: bool,
}

/// What a worktree holds beyond its committed tree.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Changes {
    /// Staged, modified or untracked entries. Git refuses to discard these without
    /// `--force`.
    pub dirty: usize,
    /// Ignored entries: build output, a local `.env`, a database. Git's removal
    /// deletes these without complaining, so OX treats them as work worth keeping.
    pub ignored: usize,
}
impl Changes {
    /// Nothing would be lost by removing the checkout.
    pub fn clean(self) -> bool {
        self.dirty == 0 && self.ignored == 0
    }
}

/// A worktree that was just made.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Created {
    pub path: PathBuf,
    pub branch: String,
    /// The commit the worktree was started from.
    pub base: String,
}

/// The repository root that contains `project`.
pub fn repo_root(project: &Path) -> Result<PathBuf, String> {
    let raw = match run(
        project,
        &["rev-parse", "--is-inside-work-tree", "--show-toplevel"],
    ) {
        Ok(raw) => raw,
        Err(e) if e.contains("must be run in a work tree") => {
            return Err("This folder is not a Git checkout, so it has no worktrees.".into());
        }
        Err(e) => return Err(format!("This folder is not inside a Git repository: {e}")),
    };
    let mut lines = raw.lines();
    if lines.next().map(str::trim) != Some("true") {
        return Err("This folder is not a Git checkout, so it has no worktrees.".into());
    }
    let Some(root) = lines.next().map(str::trim).filter(|s| !s.is_empty()) else {
        return Err("OX could not read this repository: missing top-level path.".into());
    };
    let root = PathBuf::from(root);
    root.canonicalize()
        .map_err(|e| format!("OX could not open {}: {e}", root.display()))
}

/// The repository's own checkout, even when `checkout` is one of its linked worktrees.
fn main_root(checkout: &Path) -> Result<PathBuf, String> {
    let common = run(
        checkout,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )
    .map_err(|e| format!("OX could not find this repository's Git directory: {e}"))?;
    let common = PathBuf::from(common.trim());
    let root = common
        .parent()
        .filter(|_| common.file_name() == Some(OsStr::new(".git")))
        .ok_or(
            "This repository keeps its Git directory outside a checkout, so it has no worktrees.",
        )?;
    root.canonicalize()
        .map_err(|e| format!("OX could not open {}: {e}", root.display()))
}

/// Where OX puts worktrees for the repository at `repo_root`.
pub fn root(repo_root: &Path) -> PathBuf {
    repo_root.join(DIR)
}

/// The worktrees of `project`'s repository, main checkout first.
pub fn list(project: &Path) -> Result<Vec<Worktree>, String> {
    let repo = repo_root(project)?;
    let raw = run_bytes(&repo, &["worktree", "list", "--porcelain", "-z"])?;
    let mut worktrees = Vec::new();
    for record in records(&raw) {
        let mut path = None;
        let mut head = String::new();
        let mut branch = None;
        for field in record {
            if let Some(rest) = field.strip_prefix(b"worktree ") {
                // Paths are bytes on Unix: two different names must never collapse
                // into one and make removal target the wrong checkout.
                path = Some(PathBuf::from(OsStr::from_bytes(rest)));
            } else if let Some(rest) = field.strip_prefix(b"HEAD ") {
                head = String::from_utf8_lossy(rest).trim().to_owned();
            } else if let Some(rest) = field.strip_prefix(b"branch ") {
                branch = Some(
                    String::from_utf8_lossy(rest)
                        .trim()
                        .trim_start_matches("refs/heads/")
                        .to_owned(),
                );
            }
        }
        if let Some(path) = path {
            worktrees.push(Worktree {
                main: false,
                ox: branch
                    .as_deref()
                    .is_some_and(|b| b.starts_with(BRANCH_PREFIX)),
                path,
                branch,
                head,
            });
        }
    }
    if let Some(main) = worktrees.first_mut() {
        main.main = true;
    }
    Ok(worktrees)
}

/// The tracked, untracked and ignored entries of a checkout.
pub fn changes(path: &Path) -> Result<Changes, String> {
    let raw = run_bytes(
        path,
        &[
            // A user's `status.showUntrackedFiles=no` makes Git refuse the ignored
            // listing, which would report a worktree as clean when its removal fails.
            "-c",
            "status.showUntrackedFiles=normal",
            "status",
            "--porcelain",
            "--ignored=matching",
            "-z",
        ],
    )
    .map_err(|e| format!("OX could not read the worktree at {}: {e}", path.display()))?;
    let mut changes = Changes::default();
    let entries: Vec<&[u8]> = raw.split(|b| *b == 0).filter(|e| !e.is_empty()).collect();
    let mut at = 0;
    while let Some(entry) = entries.get(at) {
        at += 1;
        if entry.starts_with(b"!!") {
            changes.ignored += 1;
            continue;
        }
        changes.dirty += 1;
        // A rename or copy is followed by the path it moved from.
        if matches!(entry.first(), Some(b'R' | b'C')) {
            at += 1;
        }
    }
    Ok(changes)
}

/// Make a worktree for one session of `project`, started from its committed `HEAD`.
///
/// `name` names the folder and branch (`ox/<name>`). Without one OX uses
/// `YYYY-MM-DD-<8 hex>`. Uncommitted changes in `project` are never copied.
pub fn create(project: &Path, name: Option<&str>) -> Result<Created, String> {
    let repo = repo_root(project)?;
    let folder = project
        .canonicalize()
        .map_err(|e| format!("OX could not open {}: {e}", project.display()))?;
    if folder != repo {
        return Err(format!(
            "Worktree sessions need the repository's top folder, not {}. Move the project to {} or start new sessions in the project checkout.",
            folder.display(),
            repo.display()
        ));
    }
    let base = run(
        &repo,
        &["rev-parse", "--verify", "--quiet", "HEAD^{commit}"],
    )
    .map_err(|_| {
        "This repository has no commits yet. Make one before starting a session in a new worktree."
            .to_owned()
    })?
    .trim()
    .to_owned();
    if base.is_empty() {
        return Err(
            "This repository has no commits yet. Make one before starting a session in a new worktree."
                .into(),
        );
    }
    let wanted = match name {
        Some(name) => slug(name)?,
        None => stamp(),
    };
    // Beside the repository's own checkout, even when the session starts from a
    // linked worktree, so worktrees never nest inside one another.
    let root = main_root(&repo)?.join(DIR);
    if root.parent() == Some(repo.as_path()) {
        exclude(&repo)?;
    }
    fs::create_dir_all(&root).map_err(|e| format!("OX could not make {}: {e}", root.display()))?;
    for attempt in 0..10 {
        let slug = if attempt == 0 {
            wanted.clone()
        } else {
            format!("{wanted}-{}", attempt + 1)
        };
        let branch = format!("{BRANCH_PREFIX}{slug}");
        let path = root.join(&slug);
        if path.exists() || branch_exists(&repo, &branch)? {
            continue;
        }
        let mut command = git(&repo);
        command.args(["worktree", "add", "-b", &branch]);
        command.arg(&path).arg(&base);
        let output = command
            .output()
            .map_err(|e| format!("OX could not start git: {e}"))?;
        if output.status.success() {
            return Ok(Created { path, branch, base });
        }
        return Err(format!(
            "Git could not make the worktree: {}",
            first_line(&output.stderr)
        ));
    }
    Err(format!(
        "There are already too many worktrees named {wanted}. Choose another name."
    ))
}

/// Remove one worktree of `project`'s repository, keeping its branch.
///
/// Only an OX-made worktree is removed without `force`, and only when it holds no
/// changes and no ignored files: `force` is the acknowledgement that those are
/// discarded.
pub fn remove(project: &Path, path: &Path, force: bool) -> Result<(), String> {
    let repo = repo_root(project)?;
    let worktrees = list(&repo)?;
    // The exact registered path, never a path that merely resolves to one: a stale
    // row whose directory was replaced by a symlink must not remove its target.
    let Some(worktree) = worktrees.iter().find(|w| w.path == path) else {
        return Err(format!(
            "{} is not a worktree of this repository.",
            path.display()
        ));
    };
    if worktree.main {
        return Err("The repository's own checkout cannot be removed.".into());
    }
    if let Some(nested) = worktrees
        .iter()
        .find(|w| !w.main && w.path != path && w.path.starts_with(path))
    {
        return Err(format!(
            "{} holds the worktree {}, which removing it would delete too. Remove {} first.",
            path.display(),
            nested.path.display(),
            nested.path.display()
        ));
    }
    if !worktree.ox && !force {
        return Err(format!(
            "{} was not created by OX. Removing it needs --force.",
            path.display()
        ));
    }
    let changes = changes(path)?;
    if !force && changes.dirty > 0 {
        return Err(format!(
            "{} has {} uncommitted or untracked {}; commit or remove them first, or remove it with --force.",
            path.display(),
            changes.dirty,
            if changes.dirty == 1 {
                "entry"
            } else {
                "entries"
            }
        ));
    }
    if !force && changes.ignored > 0 {
        return Err(format!(
            "{} holds {} ignored {} (build output, a local .env or a database) that Git would delete with it. Remove it with --force to discard them.",
            path.display(),
            changes.ignored,
            if changes.ignored == 1 {
                "file"
            } else {
                "files"
            }
        ));
    }
    if !force && let Some(count) = unverified(path)? {
        return Err(format!(
            "{} has {count} {} that Git status does not check (assume-unchanged or skip-worktree), so an edit to one would be lost. Remove it with --force to discard them.",
            path.display(),
            if count == 1 { "file" } else { "files" }
        ));
    }
    if worktree.branch.is_none() {
        // A detached checkout has no branch to keep its commits. Keep them under a
        // ref named after the checkout and its full path, so two checkouts with the
        // same directory name never overwrite each other's.
        let name = path
            .file_name()
            .map(|n| slug(&n.to_string_lossy()).unwrap_or_else(|_| "detached".into()))
            .unwrap_or_else(|| "detached".to_owned());
        let reference = format!(
            "refs/ox/worktrees/{name}-{:08x}",
            fingerprint(path.as_os_str().as_bytes())
        );
        run(&repo, &["update-ref", &reference, &worktree.head]).map_err(|e| {
            format!(
                "OX could not keep this worktree's commit under {reference} before removing it: {e}"
            )
        })?;
    }
    let mut command = git(&repo);
    command.args(["worktree", "remove"]);
    if force {
        command.arg("--force");
    }
    command.arg(path);
    let output = command
        .output()
        .map_err(|e| format!("OX could not start git: {e}"))?;
    if output.status.success() {
        Ok(())
    } else {
        Err(format!(
            "Git could not remove the worktree: {}",
            first_line(&output.stderr)
        ))
    }
}

/// Whether the checkout has submodules. Git refuses to remove a working tree that
/// contains one without `--force`, whatever its status says.
pub fn has_submodules(path: &Path) -> bool {
    if !path.join(".gitmodules").is_file() {
        return false;
    }
    run(path, &["submodule", "status"])
        .map(|listed| !listed.trim().is_empty())
        .unwrap_or(false)
}

/// Entries whose content Git status does not check (`assume-unchanged` and
/// `skip-worktree`). A clean status cannot vouch for an edit to one of them.
pub fn unverified(path: &Path) -> Result<Option<usize>, String> {
    let raw = run_bytes(path, &["ls-files", "-v", "-z"])?;
    let count = raw
        .split(|b| *b == 0)
        .filter(|line| matches!(line.first(), Some(b'a'..=b'z' | b'S')))
        .count();
    Ok((count > 0).then_some(count))
}

fn exclude(repo: &Path) -> Result<(), String> {
    let common = run(repo, &["rev-parse", "--git-common-dir"])
        .map_err(|e| format!("OX could not find this repository's Git directory: {e}"))?;
    let common = PathBuf::from(common.trim());
    let common = if common.is_absolute() {
        common
    } else {
        repo.join(common)
    };
    let info = common.join("info");
    fs::create_dir_all(&info).map_err(|e| format!("OX could not make {}: {e}", info.display()))?;
    let path = info.join("exclude");
    // Bytes, not text: a rule naming a non-UTF-8 file must survive untouched.
    let mut next = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(e) => return Err(format!("OX could not read {}: {e}", path.display())),
    };
    let written = String::from_utf8_lossy(&next);
    if written.lines().any(|line| line.trim() == EXCLUDE_RULE) {
        return Ok(());
    }
    if !next.is_empty() && !next.ends_with(b"\n") {
        next.push(b'\n');
    }
    next.extend_from_slice(EXCLUDE_RULE.as_bytes());
    next.push(b'\n');
    fs::write(&path, next).map_err(|e| format!("OX could not write {}: {e}", path.display()))
}

fn branch_exists(repo: &Path, branch: &str) -> Result<bool, String> {
    let output = git(repo)
        .args(["show-ref", "--verify", "--quiet"])
        .arg(format!("refs/heads/{branch}"))
        .output()
        .map_err(|e| format!("OX could not start git: {e}"))?;
    Ok(output.status.success())
}

fn slug(name: &str) -> Result<String, String> {
    let mut out = String::new();
    let mut dash = false;
    for c in name.trim().chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
            dash = false;
        } else if matches!(c, '-' | '_' | '.') {
            out.push(c);
            dash = false;
        } else if !dash && !out.is_empty() {
            out.push('-');
            dash = true;
        }
    }
    while out.ends_with(['-', '_', '.']) {
        out.pop();
    }
    if out.len() > 48 {
        out.truncate(48);
        while out.ends_with(['-', '_', '.']) {
            out.pop();
        }
    }
    if out.is_empty() {
        return Err("Give the worktree a name with a letter or digit in it.".into());
    }
    Ok(out)
}

/// `YYYY-MM-DD-<8 hex>` in UTC, so two sessions never share a name.
fn stamp() -> String {
    let (seconds, nanos) = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or((0, 0), |d| (d.as_secs() as i64, d.subsec_nanos()));
    let days = seconds.div_euclid(86_400);
    let mut bytes = [0u8; 8];
    if let Ok(mut random) = fs::File::open("/dev/urandom") {
        let _ = random.read_exact(&mut bytes[..4]);
    }
    let tail = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
    let tail = if tail == 0 { nanos } else { tail };
    format!("{}-{tail:08x}", date(days))
}

fn date(days: i64) -> String {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}")
}

/// A `git` command targeting `dir` with inherited repository, worktree, index,
/// config, namespace, and super-prefix environment variables stripped.
pub fn sanitized_git(dir: &Path) -> Command {
    let mut command = Command::new("git");
    // A host can itself be started from a worktree or a Git hook.
    for key in [
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
        "GIT_CEILING_DIRECTORIES",
        "GIT_COMMON_DIR",
        "GIT_CONFIG",
        "GIT_CONFIG_COUNT",
        "GIT_CONFIG_PARAMETERS",
        "GIT_DIR",
        "GIT_DISCOVERY_ACROSS_FILESYSTEM",
        "GIT_GRAFT_FILE",
        "GIT_IMPLICIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_NAMESPACE",
        "GIT_OBJECT_DIRECTORY",
        "GIT_PREFIX",
        "GIT_QUARANTINE_PATH",
        "GIT_REPLACE_REF_BASE",
        "GIT_SHALLOW_FILE",
        "GIT_SUPER_PREFIX",
        "GIT_WORK_TREE",
    ] {
        command.env_remove(key);
    }
    command
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .args(["-c", "core.hooksPath=/dev/null", "-C"])
        .arg(dir)
        .stdin(Stdio::null());
    command
}

fn git(dir: &Path) -> Command {
    sanitized_git(dir)
}

fn run(dir: &Path, args: &[&str]) -> Result<String, String> {
    let output = run_bytes(dir, args)?;
    String::from_utf8(output).map_err(|_| "Git answered with text OX cannot read.".to_owned())
}

fn run_bytes(dir: &Path, args: &[&str]) -> Result<Vec<u8>, String> {
    let output = git(dir)
        .args(args)
        .output()
        .map_err(|e| format!("OX could not start git: {e}"))?;
    if !output.status.success() {
        let message = first_line(&output.stderr);
        return Err(if message.is_empty() {
            format!("Git {} failed.", args.first().copied().unwrap_or("command"))
        } else {
            message
        });
    }
    Ok(output.stdout)
}

/// Split Git's NUL-terminated porcelain into records, one per worktree.
fn records(raw: &[u8]) -> Vec<Vec<&[u8]>> {
    let mut records = vec![Vec::new()];
    for field in raw.split(|b| *b == 0) {
        if field.is_empty() {
            records.push(Vec::new());
        } else if let Some(record) = records.last_mut() {
            record.push(field);
        }
    }
    records.retain(|record| !record.is_empty());
    records
}

/// FNV-1a over a path's bytes: short, stable, and enough to keep two checkouts
/// with the same directory name apart.
fn fingerprint(bytes: &[u8]) -> u32 {
    let mut hash = 0x811c_9dc5u32;
    for byte in bytes {
        hash ^= u32::from(*byte);
        hash = hash.wrapping_mul(0x0100_0193);
    }
    hash
}

fn first_line(stderr: &[u8]) -> String {
    String::from_utf8_lossy(stderr)
        .lines()
        .find(|line| !line.trim().is_empty())
        .unwrap_or("")
        .trim()
        .to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn repo() -> (tempfile::TempDir, PathBuf) {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap().join("repo");
        fs::create_dir_all(&root).unwrap();
        git(&root).args(["init", "-q", "."]).status().unwrap();
        git(&root)
            .args([
                "-c",
                "user.email=ox@example.com",
                "-c",
                "user.name=OX",
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                "one",
            ])
            .status()
            .unwrap();
        (tmp, root)
    }

    fn git_ok(dir: &Path, args: &[&str]) -> String {
        let out = git(dir).args(args).output().unwrap();
        assert!(
            out.status.success(),
            "{:?}: {}",
            args,
            first_line(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    }

    #[test]
    fn create_puts_a_branch_and_checkout_inside_the_repository() {
        let (_tmp, repo) = repo();
        let made = create(&repo, Some("Fix Login")).unwrap();
        assert_eq!(made.branch, "ox/fix-login");
        assert_eq!(made.path, repo.join(".worktrees/fix-login"));
        assert!(made.path.is_dir());
        assert_eq!(git_ok(&made.path, &["rev-parse", "HEAD"]).trim(), made.base);
        assert_eq!(
            git_ok(&made.path, &["rev-parse", "--abbrev-ref", "HEAD"]).trim(),
            "ox/fix-login"
        );
        // The repository's own status does not show the worktree folder.
        assert_eq!(git_ok(&repo, &["status", "--porcelain"]), "");
        let all = list(&repo).unwrap();
        assert_eq!(all.len(), 2);
        assert!(all[0].main && all[0].path == repo);
        assert!(!all[1].main && all[1].ox);
        assert_eq!(all[1].branch.as_deref(), Some("ox/fix-login"));
    }

    #[test]
    fn an_unnamed_worktree_is_dated_and_unique() {
        let (_tmp, repo) = repo();
        let a = create(&repo, None).unwrap();
        let b = create(&repo, None).unwrap();
        assert_ne!(a.path, b.path);
        let slug = a.path.file_name().unwrap().to_str().unwrap();
        assert_eq!(slug.len(), 19, "{slug}");
        assert_eq!(slug.chars().filter(|c| *c == '-').count(), 3, "{slug}");
        assert!(
            slug.rsplit('-')
                .next()
                .unwrap()
                .chars()
                .all(|c| c.is_ascii_hexdigit()),
            "{slug}"
        );
    }

    #[test]
    fn a_taken_name_moves_to_the_next_number() {
        let (_tmp, repo) = repo();
        let first = create(&repo, Some("same")).unwrap();
        let second = create(&repo, Some("same")).unwrap();
        assert_eq!(first.branch, "ox/same");
        assert_eq!(second.branch, "ox/same-2");
        assert_ne!(first.path, second.path);
    }

    #[test]
    fn a_name_with_no_letters_is_refused() {
        let (_tmp, repo) = repo();
        let error = create(&repo, Some("!!!")).unwrap_err();
        assert!(error.contains("letter or digit"), "{error}");
    }

    #[test]
    fn a_repository_without_commits_is_a_sentence() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("empty");
        fs::create_dir_all(&root).unwrap();
        git(&root).args(["init", "-q", "."]).status().unwrap();
        let error = create(&root, None).unwrap_err();
        assert!(error.contains("no commits yet"), "{error}");
    }

    #[test]
    fn a_folder_outside_git_is_a_sentence() {
        let tmp = tempfile::tempdir().unwrap();
        let error = create(tmp.path(), None).unwrap_err();
        assert!(error.contains("not inside a Git repository"), "{error}");
    }

    #[test]
    fn change_counts_separate_work_from_ignored_files() {
        let (_tmp, repo) = repo();
        let made = create(&repo, Some("changes")).unwrap();
        assert_eq!(changes(&made.path).unwrap(), Changes::default());
        fs::write(made.path.join("untracked.txt"), "x").unwrap();
        assert_eq!(changes(&made.path).unwrap().dirty, 1);
        fs::write(made.path.join(".gitignore"), "ignored.txt\n").unwrap();
        fs::write(made.path.join("ignored.txt"), "x").unwrap();
        let counted = changes(&made.path).unwrap();
        assert_eq!(counted.dirty, 2);
        assert_eq!(counted.ignored, 1);
    }

    #[test]
    fn remove_refuses_changes_until_they_are_committed_or_forced() {
        let (_tmp, repo) = repo();
        let made = create(&repo, Some("work")).unwrap();
        fs::write(made.path.join("notes.txt"), "keep me").unwrap();
        let refused = remove(&repo, &made.path, false).unwrap_err();
        assert!(refused.contains("uncommitted or untracked"), "{refused}");
        assert!(made.path.is_dir());

        git_ok(&made.path, &["add", "notes.txt"]);
        git_ok(
            &made.path,
            &[
                "-c",
                "user.email=ox@example.com",
                "-c",
                "user.name=OX",
                "commit",
                "-q",
                "-m",
                "keep",
            ],
        );
        // The commit keeps the work; removing the checkout now loses nothing.
        remove(&repo, &made.path, false).unwrap();
        assert!(!made.path.exists());
        let branch = git_ok(&repo, &["rev-parse", "--verify", "refs/heads/ox/work"]);
        assert_eq!(branch.trim().len(), 40);
        assert_eq!(list(&repo).unwrap().len(), 1);
    }

    #[test]
    fn ignored_files_alone_need_force() {
        let (_tmp, repo) = repo();
        let made = create(&repo, Some("ignored")).unwrap();
        fs::write(made.path.join(".gitignore"), "local.db\n").unwrap();
        fs::write(made.path.join("local.db"), "data").unwrap();
        let refused = remove(&repo, &made.path, false).unwrap_err();
        assert!(refused.contains("ignored"), "{refused}");
        assert!(made.path.is_dir());
        remove(&repo, &made.path, true).unwrap();
        assert!(!made.path.exists());
    }

    #[test]
    fn a_worktree_ox_did_not_make_needs_force() {
        let (_tmp, repo) = repo();
        let path = repo.join("elsewhere");
        git_ok(
            &repo,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "feature",
                path.to_str().unwrap(),
            ],
        );
        let refused = remove(&repo, &path, false).unwrap_err();
        assert!(refused.contains("not created by OX"), "{refused}");
        remove(&repo, &path, true).unwrap();
        assert!(!path.exists());
    }

    #[test]
    fn the_main_checkout_is_never_removed() {
        let (_tmp, repo) = repo();
        let refused = remove(&repo, &repo, true).unwrap_err();
        assert!(refused.contains("own checkout"), "{refused}");
    }

    #[test]
    fn the_exclude_rule_is_written_once_and_root_anchored() {
        let (_tmp, repo) = repo();
        create(&repo, Some("a")).unwrap();
        create(&repo, Some("b")).unwrap();
        let exclude = fs::read_to_string(repo.join(".git/info/exclude")).unwrap();
        assert_eq!(
            exclude
                .lines()
                .filter(|l| l.trim() == "/.worktrees/")
                .count(),
            1,
            "{exclude}"
        );
        assert_eq!(git_ok(&repo, &["status", "--porcelain"]), "");
    }

    #[test]
    fn removing_a_worktree_that_holds_another_is_refused() {
        let (_tmp, repo) = repo();
        let parent = create(&repo, Some("parent")).unwrap();
        let child = parent.path.join(".worktrees/child");
        git_ok(
            &repo,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "ox/child",
                child.to_str().unwrap(),
            ],
        );
        let refused = remove(&repo, &parent.path, true).unwrap_err();
        assert!(refused.contains("holds the worktree"), "{refused}");
        assert!(parent.path.is_dir() && child.is_dir());
    }

    #[test]
    fn a_project_registered_in_a_subfolder_is_refused() {
        let (_tmp, repo) = repo();
        let sub = repo.join("services/api");
        fs::create_dir_all(&sub).unwrap();
        let error = create(&sub, None).unwrap_err();
        assert!(error.contains("repository's top folder"), "{error}");
    }

    #[test]
    fn creating_from_a_linked_worktree_lands_beside_the_main_checkout() {
        let (_tmp, repo) = repo();
        let first = create(&repo, Some("first")).unwrap();
        let second = create(&first.path, Some("second")).unwrap();
        assert_eq!(second.path, repo.join(".worktrees/second"));
        assert!(!first.path.join(".worktrees").exists());
    }

    #[test]
    fn an_assume_unchanged_edit_needs_force() {
        let (_tmp, repo) = repo();
        fs::write(repo.join("config.toml"), "a = 1\n").unwrap();
        git_ok(&repo, &["add", "config.toml"]);
        git_ok(
            &repo,
            &[
                "-c",
                "user.email=ox@example.com",
                "-c",
                "user.name=OX",
                "commit",
                "-q",
                "-m",
                "config",
            ],
        );
        let made = create(&repo, Some("hidden")).unwrap();
        git_ok(
            &made.path,
            &["update-index", "--assume-unchanged", "config.toml"],
        );
        fs::write(made.path.join("config.toml"), "a = 2\n").unwrap();
        assert!(changes(&made.path).unwrap().clean());
        let refused = remove(&repo, &made.path, false).unwrap_err();
        assert!(refused.contains("assume-unchanged"), "{refused}");
        assert!(made.path.is_dir());
    }

    #[test]
    fn removing_a_detached_worktree_keeps_its_commit() {
        let (_tmp, repo) = repo();
        let path = repo.join("detached");
        git_ok(
            &repo,
            &["worktree", "add", "-q", "--detach", path.to_str().unwrap()],
        );
        fs::write(path.join("work.txt"), "x").unwrap();
        git_ok(&path, &["add", "work.txt"]);
        git_ok(
            &path,
            &[
                "-c",
                "user.email=ox@example.com",
                "-c",
                "user.name=OX",
                "commit",
                "-q",
                "-m",
                "detached work",
            ],
        );
        let head = git_ok(&path, &["rev-parse", "HEAD"]).trim().to_owned();
        remove(&repo, &path, true).unwrap();
        assert!(!path.exists());
        assert_eq!(
            git_ok(
                &repo,
                &[
                    "for-each-ref",
                    "--format=%(objectname)",
                    "refs/ox/worktrees"
                ]
            )
            .trim(),
            head
        );
    }

    #[test]
    fn two_detached_checkouts_with_one_name_keep_both_commits() {
        let (_tmp, repo) = repo();
        let mut heads = Vec::new();
        for (dirname, message) in [("a", "first"), ("b", "second")] {
            let parent = repo.join(dirname);
            fs::create_dir_all(&parent).unwrap();
            let path = parent.join("same");
            git_ok(
                &repo,
                &["worktree", "add", "-q", "--detach", path.to_str().unwrap()],
            );
            fs::write(path.join("work.txt"), message).unwrap();
            git_ok(&path, &["add", "work.txt"]);
            git_ok(
                &path,
                &[
                    "-c",
                    "user.email=ox@example.com",
                    "-c",
                    "user.name=OX",
                    "commit",
                    "-q",
                    "-m",
                    message,
                ],
            );
            heads.push(git_ok(&path, &["rev-parse", "HEAD"]).trim().to_owned());
            remove(&repo, &path, true).unwrap();
            assert!(!path.exists());
        }
        let kept = git_ok(
            &repo,
            &[
                "for-each-ref",
                "--format=%(objectname)",
                "refs/ox/worktrees",
            ],
        );
        let kept: Vec<&str> = kept.lines().map(str::trim).collect();
        assert_eq!(kept.len(), 2, "{kept:?}");
        for head in heads {
            assert!(kept.contains(&head.as_str()), "{head}");
        }
    }

    #[test]
    fn a_detached_worktree_is_listed_without_a_branch() {
        let (_tmp, repo) = repo();
        let path = repo.join("detached");
        git_ok(
            &repo,
            &["worktree", "add", "-q", "--detach", path.to_str().unwrap()],
        );
        let all = list(&repo).unwrap();
        let found = all.iter().find(|w| w.path == path).unwrap();
        assert_eq!(found.branch, None);
        assert!(!found.ox);
    }
}
