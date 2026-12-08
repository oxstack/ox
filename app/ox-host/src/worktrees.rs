//! Git worktrees for sessions, as the session host makes and reports them.
//!
//! The Git work lives in `ox_worktree`, shared with the installed CLI. This module
//! projects it on the wire and keeps the host's own bookkeeping in step. A worktree
//! made for a session that has not started yet is listed until its scope exists, so
//! the registration is kept in the host's state directory and survives a restart.
use ox_desk_core::host_protocol::WorktreeInfo;
use std::{
    collections::BTreeSet,
    fs,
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
