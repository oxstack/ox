//! Read-only project memory for an opened conversation.
//!
//! The wire contract is the host's signed `read_project_memory` settings action
//! in `desktop/ox-host-web/src/remote_settings.rs`, used the way the browser
//! settings page uses it (`desktop/ox-host-web/assets/settings.js` `memory()`).
//!
//! The screen is read-only. It sends the authenticated project from the active
//! conversation `Scope` and nothing else: there is no path field, no project
//! search, and no request for adding, editing, deleting or granting memory.
//! The host already decides what a paired phone may see (no `local_only` entry
//! leaves the host), so the projection keeps only the fields the host writes.
//! Ids, tags, source host names and paths are never deserialized.
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// A settings request this screen may send.
#[derive(Debug, Serialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub(crate) enum Request {
    /// `project` is always the one from the active `Scope`.
    ReadProjectMemory { project: PathBuf },
}

/// The `read_project_memory` reply.
#[derive(Debug, Deserialize, Serialize)]
pub(crate) struct Entries {
    pub(crate) entries: Vec<Entry>,
}

/// One entry as the host projects it.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub(crate) struct Entry {
    pub(crate) text: String,
    pub(crate) scope: String,
    pub(crate) kind: String,
    pub(crate) sensitivity: String,
    pub(crate) pinned: bool,
    pub(crate) saved_here: bool,
}

impl Entry {
    /// The metadata line the browser settings page shows, plus the kind the
    /// host already includes in the projection.
    pub(crate) fn detail(&self) -> String {
        let scope = match self.scope.as_str() {
            "project" => "This project",
            "global" => "All projects",
            "host" => "This host",
            other => other,
        };
        [
            Some(scope),
            Some(self.kind.as_str()),
            Some(self.sensitivity.as_str()),
            self.pinned.then_some("Pinned"),
            self.saved_here.then_some("Saved on this host"),
        ]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" · ")
    }
}

#[cfg(test)]
mod tests;
