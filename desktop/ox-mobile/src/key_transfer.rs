//! Read-only key transfer review for OX Mobile's Settings screen.
//!
//! The wire contract is the host's signed settings actions in
//! `desktop/ox-host-web/src/key_transfer.rs`, used the same way the browser
//! settings page uses them (`desktop/ox-host-web/assets/settings.js`).
//!
//! The projection is deliberately narrow: a destination keeps only the name and origin
//! shown to the user and the opaque id sent back to select it. A review keeps
//! only the key label, scope, host status and availability. Key values,
//! credentials, pairing or key revisions, and filesystem paths are never
//! deserialized, stored or rendered here. Extra reply fields are ignored.
use serde::{Deserialize, Serialize};

/// A settings request this screen may send. There is no variant for pairing a
/// destination or sending keys: this build is a review only.
#[derive(Debug, Serialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub(crate) enum Request {
    KeyDestinations,
    ReviewKeyTransfer { host: String },
}

/// The metadata needed to distinguish the saved destinations.
#[derive(Debug, Deserialize, Serialize)]
pub(crate) struct Destinations {
    pub(crate) hosts: Vec<Destination>,
}

/// One paired destination. Its origin distinguishes hosts with the same name.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct Destination {
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) origin: Option<String>,
}

impl Destination {
    pub(crate) fn label(&self) -> String {
        self.origin.as_deref().map_or_else(
            || self.name.clone(),
            |origin| format!("{} · {origin}", self.name),
        )
    }
}

/// The metadata-only `review_key_transfer` reply. The host also answers with
/// its identity, pairing id and the source and target key revisions; none of
/// them belong to this projection.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct Review {
    pub(crate) rows: Vec<Row>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct Row {
    pub(crate) key: Key,
    pub(crate) status: String,
    pub(crate) available: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct Key {
    pub(crate) name: String,
    pub(crate) scope: String,
}

impl Row {
    /// The label the browser settings page shows for this row.
    pub(crate) fn label(&self) -> String {
        if self.key.scope == "https://api.search.brave.com/" {
            format!("Brave Search · {}", self.key.name)
        } else {
            self.key.name.clone()
        }
    }
}

#[cfg(test)]
mod tests;
