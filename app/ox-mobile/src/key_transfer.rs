//! Key transfer review and explicit send for OX Mobile's Settings screen.
//!
//! The wire contract is the host's signed settings actions in
//! `app/ox-host-web/src/key_transfer.rs`.
//!
//! The projection is deliberately narrow. A destination keeps the name and
//! origin shown to the user and the opaque id sent back to select it. A review
//! keeps the destination id, its pairing id, both key revisions and one row per
//! key. A row keeps only the key label, scope, host status, availability and
//! whether the host pre-selected it. Key values, credentials and filesystem
//! paths are never deserialized, stored or rendered here. Extra reply fields,
//! including any value the host might add, are ignored.
//!
//! Sending is one explicit step. The request carries only the destination id,
//! the pairing and revisions copied from the review on screen, and the names
//! and scopes the user selected from that same review. It never carries a key
//! value, a document, or any URL other than the reviewed key scope the host
//! already showed. The iPhone may verify the device owner before dispatching
//! the signed host request.
use ox_desk_core::settings_protocol::model::Secret;
use ox_host_web::client::Invitation;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

/// The one-use invitation goes to the source host. That host pairs with
/// the destination and keeps the resulting credential.
#[derive(Serialize)]
pub(crate) struct PairDestination {
    action: &'static str,
    address: Secret,
    code: &'static str,
}

impl PairDestination {
    pub(crate) fn from_clipboard(text: String) -> Result<Self, &'static str> {
        let text = Secret::from(text);
        let address = text.expose().trim();
        let invitation = Invitation::parse(address, "").map_err(
            |_| "Copy the full invitation link from the destination host and try again.",
        )?;
        if invitation.target().is_some() {
            return Err(
                "Copy a host invitation link from the destination, without a conversation.",
            );
        }
        Ok(Self {
            action: "pair_key_destination",
            address: Secret::from(address.to_owned()),
            code: "",
        })
    }
}

/// A settings request to list destinations, review or send.
#[derive(Debug, Serialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub(crate) enum Request {
    KeyDestinations,
    ReviewKeyTransfer {
        host: String,
    },
    SendKeyTransfer {
        host: String,
        pairing: String,
        source: String,
        target: String,
        selected: Vec<Selection>,
    },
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

/// One key the user may send, as the host names it in the review. `name` and
/// `scope` identify a key; neither is a value.
#[derive(Clone, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
pub(crate) struct Selection {
    pub(crate) name: String,
    pub(crate) scope: String,
}

/// The destination a review belongs to. Only the id is kept: it is compared
/// with the selected destination before a send.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct ReviewedHost {
    pub(crate) id: String,
}

/// The metadata-only `review_key_transfer` reply. The pairing and both key
/// revisions are opaque tokens the host compares again when it receives
/// `send_key_transfer`; they are not key values.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct Review {
    pub(crate) host: ReviewedHost,
    pub(crate) pairing: String,
    pub(crate) source: String,
    pub(crate) target: String,
    pub(crate) rows: Vec<Row>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct Row {
    pub(crate) key: Key,
    pub(crate) status: String,
    pub(crate) selected: bool,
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

    /// This row's identity in the send request.
    pub(crate) fn selection(&self) -> Selection {
        Selection {
            name: self.key.name.clone(),
            scope: self.key.scope.clone(),
        }
    }
}

/// Why the reviewed rows cannot become a send request. Either the user chose
/// nothing, or the choices no longer describe this exact review.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum SendError {
    NothingSelected,
    Stale,
}

impl SendError {
    pub(crate) fn message(&self) -> &'static str {
        match self {
            Self::NothingSelected => "Select at least one key to send.",
            Self::Stale => "This review is out of date. Refresh it before sending.",
        }
    }
}

impl Review {
    /// The host's own initial choice: available rows it marked as selected.
    pub(crate) fn default_selection(&self) -> BTreeSet<Selection> {
        self.rows
            .iter()
            .filter(|row| row.available && row.selected)
            .map(Row::selection)
            .collect()
    }

    /// Whether this review offers the key as an available row.
    pub(crate) fn allows(&self, selection: &Selection) -> bool {
        self.rows
            .iter()
            .any(|row| row.available && row.selection() == *selection)
    }

    /// Build the one send request this review authorizes.
    ///
    /// `destination` is the id of the destination currently selected on the
    /// screen. It must be the destination the host described, so a review left
    /// over from another selection cannot send. Every chosen name and scope
    /// must still be an available row of this review; a single foreign or
    /// unavailable entry refuses the whole request rather than sending a
    /// partial selection. The returned count is what travels in `selected`.
    pub(crate) fn send_request(
        &self,
        destination: &str,
        chosen: &BTreeSet<Selection>,
    ) -> Result<(Request, usize), SendError> {
        if destination != self.host.id {
            return Err(SendError::Stale);
        }
        if chosen.iter().any(|selection| !self.allows(selection)) {
            return Err(SendError::Stale);
        }
        let selected: Vec<Selection> = self
            .rows
            .iter()
            .filter(|row| row.available && chosen.contains(&row.selection()))
            .map(Row::selection)
            .collect();
        if selected.is_empty() {
            return Err(SendError::NothingSelected);
        }
        let count = selected.len();
        Ok((
            Request::SendKeyTransfer {
                host: self.host.id.clone(),
                pairing: self.pairing.clone(),
                source: self.source.clone(),
                target: self.target.clone(),
                selected,
            },
            count,
        ))
    }
}

/// The host's confirmed `send_key_transfer` reply. `sent` is how many keys the
/// destination confirmed. The optional message already names the destination.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct Receipt {
    pub(crate) sent: usize,
    #[serde(default)]
    pub(crate) message: Option<String>,
}

impl Receipt {
    /// What the screen says after a confirmed reply, and whether the host
    /// confirmed fewer keys than the request carried.
    pub(crate) fn summary(&self, requested: usize) -> (String, bool) {
        let message = self.message.clone().unwrap_or_else(|| {
            let keys = if self.sent == 1 { "key" } else { "keys" };
            format!("Sent {} {keys}.", self.sent)
        });
        (message, self.sent != requested)
    }
}

#[cfg(test)]
mod tests;
