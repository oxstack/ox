//! Git worktrees for sessions, as the session host makes and reports them.
//!
//! The Git work lives in `ox_worktree`, shared with the installed CLI. This module
//! only projects it on the wire and keeps the host's own bookkeeping in step.
use ox_desk_core::host_protocol::WorktreeInfo;
use std::path::{Path, PathBuf};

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
        let changes = ox_worktree::changes(&worktree.path).unwrap_or_default();
        rows.push(WorktreeInfo {
            path: worktree.path,
            branch: worktree.branch,
            head: worktree.head,
            main: worktree.main,
            ox: worktree.ox,
            dirty: changes.dirty,
            ignored: changes.ignored,
        });
    }
    Ok(rows)
}

/// Remove one worktree of `project`'s repository, keeping its branch.
pub(crate) fn remove(project: &Path, path: &Path, force: bool) -> Result<(), String> {
    ox_worktree::remove(project, path, force)
}

