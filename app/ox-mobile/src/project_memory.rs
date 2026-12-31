//! Signed settings for OX Memory (project-scoped or all scopes on the paired host).
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ScopeChoice {
    Project,
    Global,
    Host,
}

impl ScopeChoice {
    pub(crate) const ALL: [Self; 3] = [Self::Project, Self::Global, Self::Host];

    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Project => "project",
            Self::Global => "global",
            Self::Host => "host",
        }
    }

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Project => "Project",
            Self::Global => "Global",
            Self::Host => "Host",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum KindChoice {
    Preference,
    Fact,
    RoutingPolicy,
}

impl KindChoice {
    pub(crate) const ALL: [Self; 3] = [Self::Preference, Self::Fact, Self::RoutingPolicy];

    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Preference => "preference",
            Self::Fact => "fact",
            Self::RoutingPolicy => "routing_policy",
        }
    }

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Preference => "Preference",
            Self::Fact => "Fact",
            Self::RoutingPolicy => "Routing policy",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SensitivityChoice {
    Private,
    Public,
    LocalOnly,
}

impl SensitivityChoice {
    pub(crate) const ALL: [Self; 3] = [Self::Private, Self::Public, Self::LocalOnly];

    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Private => "private",
            Self::Public => "public",
            Self::LocalOnly => "local_only",
        }
    }

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Private => "Private",
            Self::Public => "Public",
            Self::LocalOnly => "Local only",
        }
    }
}

pub(crate) fn parse_tags(raw: &str) -> Vec<String> {
    let mut tags = Vec::new();
    for part in raw.split(',') {
        let tag = part.trim();
        if !tag.is_empty() && !tags.iter().any(|existing: &String| existing == tag) {
            tags.push(tag.to_owned());
        }
    }
    tags
}

pub(crate) fn validate_capability(raw: &str) -> Result<Option<String>, &'static str> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed.len() > 64 {
        return Err("Capability names must be 64 characters or fewer.");
    }
    if !trimmed
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | ':' | '/'))
    {
        return Err(
            "Capability names may only use letters, numbers, '-', '_', '.', ':', or '/' (for example, ios-simulator).",
        );
    }
    Ok(Some(trimmed.to_ascii_lowercase()))
}

#[cfg(test)]
pub(crate) fn normalize_capability(raw: &str) -> Option<String> {
    validate_capability(raw).ok().flatten()
}

/// A settings request this screen may send.
#[cfg_attr(not(any(target_os = "ios", target_os = "android")), allow(dead_code))]
#[derive(Serialize)]
#[serde(tag = "action")]
pub(crate) enum Request {
    /// `project` is `Some` for one project's memory or `None` for all scopes.
    #[serde(rename = "read_project_memory")]
    Read {
        #[serde(skip_serializing_if = "Option::is_none")]
        project: Option<PathBuf>,
    },
    /// Save a note on the host with optional scope, kind, sensitivity, pin, and tags.
    #[serde(rename = "add_project_memory")]
    Add {
        #[serde(skip_serializing_if = "Option::is_none")]
        project: Option<PathBuf>,
        text: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        scope: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        kind: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        sensitivity: Option<String>,
        #[serde(skip_serializing_if = "std::ops::Not::not")]
        pin: bool,
        #[serde(skip_serializing_if = "Vec::is_empty")]
        tags: Vec<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        applies_to_capability: Option<String>,
    },
    #[serde(rename = "edit_project_memory")]
    Edit {
        #[serde(skip_serializing_if = "Option::is_none")]
        project: Option<PathBuf>,
        id: String,
        expected_seq: u64,
        text: String,
    },
    #[serde(rename = "pin_project_memory")]
    Pin {
        #[serde(skip_serializing_if = "Option::is_none")]
        project: Option<PathBuf>,
        id: String,
        pin: bool,
    },
    #[serde(rename = "reverify_project_memory")]
    Reverify {
        #[serde(skip_serializing_if = "Option::is_none")]
        project: Option<PathBuf>,
        id: String,
    },
    #[serde(rename = "keep_project_memory")]
    Keep {
        #[serde(skip_serializing_if = "Option::is_none")]
        project: Option<PathBuf>,
        id: String,
    },
    #[serde(rename = "forget_project_memory")]
    Forget {
        #[serde(skip_serializing_if = "Option::is_none")]
        project: Option<PathBuf>,
        id: String,
    },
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
    Verified,
    Kept,
    StillStale,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) scope_value: Option<String>,
    pub(crate) kind: String,
    pub(crate) sensitivity: String,
    pub(crate) pinned: bool,
    pub(crate) saved_here: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) edit: Option<Revision>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) verified_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) verified_host: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) applies_to_capability: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) stale_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) stale_since: Option<i64>,
}

impl Entry {
    /// The metadata line the browser settings page shows, plus the kind the
    /// host already includes in the projection.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn detail(&self) -> String {
        self.detail_for(false)
    }

    /// Formats the metadata line, showing the concrete project or host value when
    /// viewing all scopes so entries from multiple projects stay distinguishable.
    pub(crate) fn detail_for(&self, all_scopes: bool) -> String {
        let scope = match (self.scope.as_str(), self.scope_value.as_deref()) {
            ("project", Some(id)) if all_scopes && !id.is_empty() => format!("Project · {id}"),
            ("project", _) => "This project".to_owned(),
            ("global", _) => "All projects".to_owned(),
            ("host", Some(name)) if all_scopes && !name.is_empty() => format!("Host · {name}"),
            ("host", _) => "This host".to_owned(),
            (other, _) => other.to_owned(),
        };
        [
            Some(scope.as_str()),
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

    pub(crate) fn matches_query(&self, query: &str) -> bool {
        let needle = query.trim().to_lowercase();
        if needle.is_empty() {
            return true;
        }
        self.text.to_lowercase().contains(&needle)
            || self.scope.to_lowercase().contains(&needle)
            || self
                .scope_value
                .as_deref()
                .is_some_and(|v| v.to_lowercase().contains(&needle))
            || self.kind.to_lowercase().contains(&needle)
            || self.sensitivity.to_lowercase().contains(&needle)
            || self.detail_for(true).to_lowercase().contains(&needle)
            || self
                .applies_to_capability
                .as_deref()
                .is_some_and(|cap| cap.to_lowercase().contains(&needle))
            || self
                .verified_host
                .as_deref()
                .is_some_and(|h| h.to_lowercase().contains(&needle))
            || self
                .stale_reason
                .as_deref()
                .is_some_and(|r| r.to_lowercase().contains(&needle))
            || (self.stale_reason.is_some() && "stale".contains(&needle))
    }

    #[cfg_attr(not(any(target_os = "ios", target_os = "android")), allow(dead_code))]
    pub(crate) fn provenance_line(&self) -> Option<String> {
        let mut parts = Vec::new();
        if let Some(cap) = self
            .applies_to_capability
            .as_deref()
            .filter(|s| !s.is_empty())
        {
            parts.push(format!("Requires {cap}"));
        }
        if let Some(vhost) = self.verified_host.as_deref().filter(|s| !s.is_empty()) {
            parts.push(format!("Verified on {vhost}"));
        }
        (!parts.is_empty()).then(|| parts.join(" · "))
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
