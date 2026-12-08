//! Signed settings for the authenticated project of an open conversation.
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// A settings request this screen may send.
#[derive(Serialize)]
#[serde(tag = "action")]
pub(crate) enum Request {
    /// `project` is always the one from the active `Scope`.
    #[serde(rename = "read_project_memory")]
    Read { project: PathBuf },
    /// Save the note as a private project preference on the host.
    #[serde(rename = "add_project_memory")]
    Add { project: PathBuf, text: String },
    #[serde(rename = "edit_project_memory")]
    Edit {
        project: PathBuf,
        id: String,
        expected_seq: u64,
        text: String,
    },
    #[serde(rename = "pin_project_memory")]
    Pin {
        project: PathBuf,
        id: String,
        pin: bool,
    },
    #[serde(rename = "forget_project_memory")]
    Forget { project: PathBuf, id: String },
}

/// The current project memory projection, with a write outcome for an edit.
#[derive(Debug, Deserialize, Serialize)]
pub(crate) struct Entries {
    pub(crate) entries: Vec<Entry>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) status: Option<EditStatus>,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum EditStatus {
    Saved,
    Deleted,
    Stale,
    Unavailable,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub(crate) struct Revision {
    pub(crate) id: String,
    pub(crate) seq: u64,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) edit: Option<Revision>,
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

    pub(crate) fn edit_target(&self) -> Option<EditTarget> {
        let revision = self.edit.as_ref()?;
        if revision.id.is_empty() {
            return None;
        }
        Some(EditTarget {
            revision: revision.clone(),
            text: self.text.clone(),
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct EditTarget {
    pub(crate) revision: Revision,
    pub(crate) text: String,
}

impl EditTarget {
    pub(crate) fn find(entries: &[Entry], id: &str) -> Option<Self> {
        let mut matches = entries.iter().filter(|entry| {
            entry
                .edit
                .as_ref()
                .is_some_and(|revision| revision.id == id)
        });
        let entry = matches.next()?;
        if matches.next().is_some() {
            return None;
        }
        entry.edit_target()
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct EditDraft {
    pub(crate) base: EditTarget,
    pub(crate) review_required: bool,
}

impl EditDraft {
    pub(crate) fn latest(&self, entries: &[Entry]) -> Option<EditTarget> {
        EditTarget::find(entries, &self.base.revision.id)
    }

    pub(crate) fn can_save(&self, entries: &[Entry]) -> bool {
        !self.review_required && self.latest(entries).as_ref() == Some(&self.base)
    }

    pub(crate) fn review(&mut self, entries: &[Entry], reviewed: EditTarget) {
        if self.latest(entries).as_ref() == Some(&reviewed) {
            self.base = reviewed;
            self.review_required = false;
        }
    }
}

#[cfg(test)]
mod tests;
