//! Resolve the worker directory before starting a process or stamping its lineage.
use std::{
    path::{Path, PathBuf},
    process::Command,
};

pub fn resolve(
    parent: &Path,
    checkout: Option<&Path>,
    unrestricted: bool,
) -> Result<PathBuf, String> {
    let Some(checkout) = checkout else {
        return Ok(parent.to_owned());
    };
    if checkout.as_os_str().is_empty() {
        return Err("Provide a worker checkout directory.".into());
    }
    let root = parent
        .canonicalize()
        .map_err(|e| format!("Cannot open the parent workspace: {e}"))?;
    let path = root
        .join(checkout)
        .canonicalize()
        .map_err(|e| format!("Cannot open the worker checkout: {e}"))?;
    if !path.is_dir() {
        return Err("The worker checkout must be a directory.".into());
    }
    if !unrestricted && !path.starts_with(&root) && !same_git_repository(&root, &path) {
        return Err(
            "Choose a worker checkout inside the parent's workspace or a sibling Git worktree of the same repository."
                .into(),
        );
    }
    Ok(path)
}

fn git(dir: &Path) -> Command {
    let mut command = Command::new("git");
    command.arg("-C").arg(dir);
    for key in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_COMMON_DIR",
        "GIT_INDEX_FILE",
        "GIT_OBJECT_DIRECTORY",
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    ] {
        command.env_remove(key);
    }
    command
}

fn git_common_dir(dir: &Path) -> Option<PathBuf> {
    let output = git(dir)
        .args(["rev-parse", "--is-inside-work-tree", "--git-common-dir"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let stdout = std::str::from_utf8(&output.stdout).ok()?;
    let mut lines = stdout.lines();
    if lines.next()?.trim() != "true" {
        return None;
    }
    let raw = lines.next()?.trim();
    if raw.is_empty() {
        return None;
    }
    let common = Path::new(raw);
    let resolved = if common.is_absolute() {
        common.to_path_buf()
    } else {
        dir.join(common)
    };
    resolved.canonicalize().ok()
}

fn is_registered_worktree(root: &Path, path: &Path) -> bool {
    let Ok(output) = git(root).args(["worktree", "list", "--porcelain"]).output() else {
        return false;
    };
    if !output.status.success() {
        return false;
    }
    let Ok(text) = std::str::from_utf8(&output.stdout) else {
        return false;
    };
    let matches = |entry: Option<&str>, is_bare: bool| {
        !is_bare
            && entry
                .and_then(|raw| Path::new(raw).canonicalize().ok())
                .is_some_and(|worktree| path.starts_with(&worktree))
    };
    let mut current = None;
    let mut bare = false;
    for line in text.lines() {
        if line.is_empty() {
            if matches(current.take(), bare) {
                return true;
            }
            bare = false;
        } else if let Some(worktree) = line.strip_prefix("worktree ") {
            current = Some(worktree);
        } else if line == "bare" {
            bare = true;
        }
    }
    matches(current, bare)
}

fn same_git_repository(root: &Path, path: &Path) -> bool {
    let Some(root_common) = git_common_dir(root) else {
        return false;
    };
    let Some(path_common) = git_common_dir(path) else {
        return false;
    };
    root_common == path_common && is_registered_worktree(root, path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn run_git(dir: &Path, args: &[&str]) {
        let output = git(dir)
            .args([
                "-c",
                "user.name=OX Test",
                "-c",
                "user.email=test@example.com",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .output()
            .expect("spawn git");
        assert!(
            output.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&output.stderr)
        );
    }

    fn init_repo(dir: &Path) {
        fs::create_dir_all(dir).unwrap();
        run_git(dir, &["init"]);
        fs::write(dir.join("README.md"), "hello\n").unwrap();
        run_git(dir, &["add", "README.md"]);
        run_git(dir, &["commit", "-m", "initial"]);
    }

    #[test]
    fn allows_sibling_git_worktrees_and_rejects_other_directories_when_restricted() {
        let temp = tempfile::tempdir().unwrap();
        let main_repo = temp.path().join("repo");
        init_repo(&main_repo);
        let sibling_wt = temp.path().join("sibling-wt");
        run_git(
            &main_repo,
            &[
                "worktree",
                "add",
                "-b",
                "worker-branch",
                sibling_wt.to_str().unwrap(),
            ],
        );
        let sibling_sub = sibling_wt.join("nested");
        fs::create_dir_all(&sibling_sub).unwrap();

        let outside = temp.path().join("outside");
        fs::create_dir_all(&outside).unwrap();

        let other_repo = temp.path().join("other-repo");
        init_repo(&other_repo);

        // A spoofed `.git` file pointing at `main_repo/.git` is not a registered worktree.
        let fake_wt = temp.path().join("fake-wt");
        fs::create_dir_all(&fake_wt).unwrap();
        fs::write(
            fake_wt.join(".git"),
            format!("gitdir: {}\n", main_repo.join(".git").display()),
        )
        .unwrap();

        let main_canon = main_repo.canonicalize().unwrap();
        let sibling_canon = sibling_wt.canonicalize().unwrap();
        let sibling_sub_canon = sibling_sub.canonicalize().unwrap();
        let outside_canon = outside.canonicalize().unwrap();

        // Main -> sibling worktree (relative and absolute) allowed even when restricted.
        assert_eq!(
            resolve(&main_repo, Some(Path::new("../sibling-wt")), false).unwrap(),
            sibling_canon
        );
        assert_eq!(
            resolve(&main_repo, Some(&sibling_wt), false).unwrap(),
            sibling_canon
        );
        assert_eq!(
            resolve(&main_repo, Some(&sibling_sub), false).unwrap(),
            sibling_sub_canon
        );
        // Sibling worktree -> main checkout also allowed.
        assert_eq!(
            resolve(&sibling_wt, Some(&main_repo), false).unwrap(),
            main_canon
        );
        // Symlink inside main pointing to the sibling worktree is allowed.
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&sibling_wt, main_repo.join("wt-link")).unwrap();
            assert_eq!(
                resolve(&main_repo, Some(Path::new("wt-link")), false).unwrap(),
                sibling_canon
            );
        }

        // Unrelated directory, different git repo, `.git` metadata dir, and fake worktree are rejected when restricted.
        assert!(resolve(&main_repo, Some(&outside), false).is_err());
        assert!(resolve(&main_repo, Some(&other_repo), false).is_err());
        assert!(resolve(&sibling_wt, Some(&main_repo.join(".git")), false).is_err());
        assert!(resolve(&main_repo, Some(&fake_wt), false).is_err());

        // Unrestricted still allows unrelated directories outside the repo.
        assert_eq!(
            resolve(&main_repo, Some(&outside), true).unwrap(),
            outside_canon
        );
    }
}
