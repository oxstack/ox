//! Signed settings for the authenticated project of an open conversation.
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// A settings request this screen may send.
#[derive(Serialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub(crate) enum Request {
    /// `project` is always the one from the active `Scope`.
    ReadProjectMemory { project: PathBuf },
    /// Save the note as a private project preference on the host.
    AddProjectMemory { project: PathBuf, text: String },
}

/// The current project memory projection returned by either request.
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
