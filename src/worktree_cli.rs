//! `ox worktree`: inspect, create and clean up the Git worktrees sessions run in.
//!
//! Creating and removing is explicit. A worktree with uncommitted changes or ignored
//! files (build output, a local `.env`, a database) is never removed without `--force`,
//! and its branch is always kept, so committed work stays reachable.
use crate::provider::RelayError;
use ox_worktree::Changes;
use std::{
    ffi::OsString,
    path::{Path, PathBuf},
};

pub(crate) fn run(args: &[OsString]) -> Result<u8, RelayError> {
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    run_in(args, &cwd)
}

fn run_in(args: &[OsString], cwd: &Path) -> Result<u8, RelayError> {
    let (command, rest) = match args.first().and_then(|a| a.to_str()) {
        None => ("list", args),
        Some("-h" | "--help" | "help") => {
            usage();
            return Ok(0);
        }
        Some("list" | "ls") => ("list", &args[1..]),
        Some("new" | "add") => ("new", &args[1..]),
        Some("rm" | "remove" | "delete") => ("rm", &args[1..]),
        Some(other) => {
            return Err(format!(
                "Unknown worktree subcommand '{other}'. Run `ox worktree --help`."
            )
            .into());
        }
    };
    let mut dir = cwd.to_path_buf();
    let mut json = false;
    let mut force = false;
    let mut name: Option<String> = None;
    let mut path: Option<PathBuf> = None;
    let mut at = 0;
    while at < rest.len() {
        let arg = &rest[at];
        at += 1;
        match arg.to_str() {
            Some("-C") => {
                let Some(next) = rest.get(at) else {
                    return Err("-C needs a directory.".into());
                };
                at += 1;
                dir = PathBuf::from(next);
            }
            Some("--json") if command == "list" => json = true,
            Some("--force" | "-f") if command == "rm" => force = true,
            Some(flag) if flag.starts_with('-') => {
                return Err(format!("Unknown option {flag} for `ox worktree {command}`.").into());
            }
            // A worktree path is bytes: never map it through lossy text.
            _ if command == "rm" && path.is_none() => path = Some(PathBuf::from(arg)),
            _ if command == "new" && name.is_none() => {
                name = Some(arg.to_string_lossy().into_owned())
            }
            _ => {
                return Err(format!(
                    "Unexpected argument {} for `ox worktree {command}`.",
                    arg.to_string_lossy()
                )
                .into());
            }
        }
    }
    let project = ox_worktree::repo_root(&dir).map_err(RelayError::from)?;
    match command {
        "list" => list(&project, json),
        "new" => new(&project, name.as_deref()),
        _ => {
            let Some(path) = path else {
                return Err("Name the worktree to remove: `ox worktree rm PATH`.".into());
            };
            remove(&project, &path, force)
        }
    }
}

fn list(project: &Path, json: bool) -> Result<u8, RelayError> {
    let worktrees = ox_worktree::list(project).map_err(RelayError::from)?;
    let rows: Vec<_> = worktrees
        .iter()
        .map(|w| {
            let changes = ox_worktree::changes(&w.path).unwrap_or_default();
            let unverified = ox_worktree::unverified(&w.path).ok().flatten().unwrap_or(0);
            (w, changes, unverified, ox_worktree::has_submodules(&w.path))
        })
        .collect();
    if json {
        let entries: Vec<_> = rows
            .iter()
            .map(|(w, c, u, subs)| {
                serde_json::json!({
                    "path": w.path,
                    "branch": w.branch,
                    "head": w.head,
                    "main": w.main,
                    "ox": w.ox,
                    "dirty": c.dirty,
                    "ignored": c.ignored,
                    "unverified": u,
                    "submodules": subs,
                })
            })
            .collect();
        println!("{}", serde_json::to_string_pretty(&entries)?);
        return Ok(0);
    }
    let branch_width = rows
        .iter()
        .map(|(w, _, _, _)| w.branch.as_deref().unwrap_or("detached").len())
        .max()
        .unwrap_or(6)
        .max(6);
    let state_width = rows
        .iter()
        .map(|(_, c, u, subs)| row_state(*c, *u, *subs).len())
        .max()
        .unwrap_or(5)
        .max(5);
    println!(
        "{:<branch_width$}  {:<state_width$}  PATH",
        "BRANCH", "STATE"
    );
    for (worktree, changes, unverified, submodules) in
        rows.iter().filter(|(w, _, _, _)| w.path.is_dir())
    {
        println!(
            "{:<branch_width$}  {:<state_width$}  {}",
            worktree.branch.as_deref().unwrap_or("detached"),
            row_state(*changes, *unverified, *submodules),
            worktree.path.display()
        );
    }
    let linked: Vec<_> = rows.iter().filter(|(w, _, _, _)| !w.main).collect();
    if !linked.is_empty() {
        let clean = linked
            .iter()
            .filter(|(_, c, u, subs)| c.clean() && *u == 0 && !*subs)
            .count();
        let dirty = linked.iter().filter(|(_, c, _, _)| c.dirty > 0).count();
        let ignored = linked
            .iter()
            .filter(|(_, c, u, subs)| c.dirty == 0 && c.ignored > 0 && *u == 0 && !*subs)
            .count();
        println!(
            "\n{} {}: {} clean, {} with uncommitted work, {} with ignored files only",
            linked.len(),
            if linked.len() == 1 {
                "worktree"
            } else {
                "worktrees"
            },
            clean,
            dirty,
            ignored
        );
        if clean > 0 {
            println!("Clean ones are removed with `ox worktree rm PATH`.");
        }
    }
    Ok(0)
}

fn state(changes: Changes) -> String {
    match (changes.dirty, changes.ignored) {
        (0, 0) => "clean".to_owned(),
        (dirty, 0) => format!("{dirty} uncommitted"),
        (0, ignored) => format!("{ignored} ignored"),
        (dirty, ignored) => format!("{dirty} uncommitted, {ignored} ignored"),
    }
}

/// The same, plus entries Git status does not check.
fn row_state(changes: Changes, unverified: usize, submodules: bool) -> String {
    if submodules {
        return "submodules".to_owned();
    }
    match unverified {
        0 => state(changes),
        n => format!("{} hidden by Git", n),
    }
}

fn new(project: &Path, name: Option<&str>) -> Result<u8, RelayError> {
    let made = ox_worktree::create(project, name).map_err(RelayError::from)?;
    eprintln!(
        "Created {} from {}, in {}.",
        made.branch,
        &made.base[..made.base.len().min(12)],
        made.path.display()
    );
    println!("{}", made.path.display());
    Ok(0)
}

fn remove(project: &Path, path: &Path, force: bool) -> Result<u8, RelayError> {
    // The registered list is absolute; a path typed in the shell may not be.
    let path = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::path::absolute(path).unwrap_or_else(|_| project.join(path))
    };
    let path = path.as_path();
    let canonical = path.canonicalize().ok();
    let branch = ox_worktree::list(project).ok().and_then(|all| {
        all.into_iter()
            .find(|w| Some(&w.path) == canonical.as_ref())
            .and_then(|w| w.branch)
    });
    ox_worktree::remove(project, path, force).map_err(RelayError::from)?;
    match branch {
        Some(branch) => eprintln!("Removed {}. Branch {branch} is kept.", path.display()),
        None => eprintln!("Removed {}.", path.display()),
    }
    Ok(0)
}

fn usage() {
    println!(
        "ox worktree [list] [--json] [-C DIR]   the worktrees of this repository, and what they hold
  ox worktree new [NAME] [ -C DIR]      make one from HEAD on branch ox/NAME (dated without a name)
  ox worktree rm PATH [-C DIR] [--force]
                                        remove one, keeping its branch; --force discards
                                        uncommitted and ignored files in it

A worktree with uncommitted changes or ignored files is never removed without
--force. The branch always stays, so committed work remains reachable."
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, process::Command};

    fn git(dir: &Path, args: &[&str]) {
        let out = Command::new("git")
            .args(["-C", dir.to_str().unwrap()])
            .args(["-c", "user.email=ox@example.com", "-c", "user.name=OX"])
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    fn repo() -> (tempfile::TempDir, PathBuf) {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        git(&root, &["init", "-q", "."]);
        git(&root, &["commit", "-q", "--allow-empty", "-m", "one"]);
        (tmp, root)
    }

    fn args(list: &[&str]) -> Vec<OsString> {
        list.iter().map(OsString::from).collect()
    }

    #[test]
    fn a_folder_outside_git_is_a_sentence() {
        let tmp = tempfile::tempdir().unwrap();
        let error = run_in(&args(&["list"]), tmp.path()).unwrap_err();
        assert!(error.to_string().contains("not inside a Git repository"));
    }

    #[test]
    fn new_prints_the_path_and_refuses_a_dirty_removal_then_forces_it() {
        let (_tmp, root) = repo();
        assert_eq!(run_in(&args(&["new", "Fix Login"]), &root).unwrap(), 0);
        let path = root.join(".worktrees/fix-login");
        assert!(path.is_dir());
        fs::write(path.join("notes.txt"), "x").unwrap();
        let error = run_in(&args(&["rm", path.to_str().unwrap()]), &root).unwrap_err();
        assert!(error.to_string().contains("uncommitted"));
        assert!(path.is_dir());
        run_in(&args(&["rm", path.to_str().unwrap(), "--force"]), &root).unwrap();
        assert!(!path.exists());
    }

    #[test]
    fn a_relative_path_removes_the_worktree_it_names() {
        let (_tmp, root) = repo();
        run_in(&args(&["new", "Rel"]), &root).unwrap();
        let cwd = std::env::current_dir().unwrap();
        // The shell path is relative to the process directory, as `ox worktree rm`
        // is typed there, so run from the repository for this one.
        std::env::set_current_dir(&root).unwrap();
        let result = run_in(&args(&["rm", ".worktrees/rel"]), &root);
        std::env::set_current_dir(cwd).unwrap();
        result.unwrap();
        assert!(!root.join(".worktrees/rel").exists());
    }

    #[test]
    fn an_unknown_subcommand_names_the_command() {
        let (_tmp, root) = repo();
        let error = run_in(&args(&["explode"]), &root).unwrap_err();
        assert!(error.to_string().contains("ox worktree --help"));
    }
}
