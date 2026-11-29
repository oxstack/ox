//! The host's move mark for the opened conversation, as OX Mobile may show it.
//!
//! The host projects an in-flight move onto the source session's `detail.move`
//! (and `store.session_mark(id, "move")` exposes exactly that projection). This
//! module only reads it. It does not start, cancel or retry a move, and it
//! keeps no IDs, receipts or paths: only the destination display name, the
//! phase and whether the host's receipt verifies that destination are kept.
//!
//! Anything malformed or unknown is hidden rather than guessed at.

use serde_json::Value;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Phase {
    Waiting,
    WaitingForWorkers,
    Preparing,
    Closing,
    Checking,
    Ready,
    Failed,
    Cancelled,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub(crate) struct Progress {
    /// The destination's display name, as the host gave it.
    name: String,
    phase: Phase,
    /// True only when the host's receipt names this exact destination and a
    /// non-empty destination thread. Only then may the UI say the source host
    /// can be shut down.
    verified: bool,
}

impl Progress {
    pub(crate) fn title(&self) -> String {
        match self.phase {
            Phase::Waiting => format!("Moves to {} after this turn", self.name),
            Phase::WaitingForWorkers => "Waiting for workers".into(),
            Phase::Preparing => format!("Preparing {}", self.name),
            Phase::Closing => "Closing on the source host".into(),
            Phase::Checking => "Confirming the move".into(),
            Phase::Ready if self.verified => format!("Ready on {}", self.name),
            Phase::Ready => "Confirming the move".into(),
            Phase::Failed => format!("Couldn’t prepare {}", self.name),
            Phase::Cancelled => "Move cancelled".into(),
        }
    }

    pub(crate) fn detail(&self) -> String {
        match self.phase {
            Phase::Waiting => "Keep the source host on until the move is ready.".into(),
            Phase::WaitingForWorkers => {
                format!("The move to {} starts after the workers finish.", self.name)
            }
            Phase::Preparing => {
                "Copying the conversation and working files. Keep the source host on.".into()
            }
            Phase::Closing => format!(
                "Closing can take a minute. Keep the source host on until {} confirms the move.",
                self.name
            ),
            Phase::Checking => format!(
                "Keep the source host on while OX checks whether {} can continue.",
                self.name
            ),
            Phase::Ready if self.verified => "You can shut down the source host.".into(),
            Phase::Ready => format!(
                "Keep the source host on while OX checks whether {} can continue.",
                self.name
            ),
            Phase::Failed => "Your session is still on the source host.".into(),
            Phase::Cancelled => "Your session is still on the source host.".into(),
        }
    }
}

/// Read the mark for the opened session.
///
/// `ready` is the live replica's connection state: a mark kept from an
/// earlier connection is never shown as current. The mark is shown only when
/// its phase is one OX knows and it names a destination.
pub(crate) fn read(ready: bool, mark: Option<&Value>) -> Option<Progress> {
    if !ready {
        return None;
    }
    let mark = mark?;
    let phase = match mark.get("phase")?.as_str()? {
        "waiting" => Phase::Waiting,
        "waiting_for_workers" => Phase::WaitingForWorkers,
        "preparing" => Phase::Preparing,
        "closing" => Phase::Closing,
        "checking" => Phase::Checking,
        "ready" => Phase::Ready,
        "failed" => Phase::Failed,
        "cancelled" => Phase::Cancelled,
        _ => return None,
    };
    let destination = mark.get("destination")?;
    let name = destination.get("name")?.as_str()?;
    if name.trim().is_empty() {
        return None;
    }
    Some(Progress {
        name: name.to_owned(),
        phase,
        verified: phase == Phase::Ready && verified_receipt(mark),
    })
}

/// The host's receipt proves the destination only when it names the same
/// operation, the same destination and a non-empty destination thread.
fn verified_receipt(mark: &Value) -> bool {
    let Some(receipt) = mark.get("receipt").and_then(Value::as_object) else {
        return false;
    };
    let Some(operation) = mark.get("id").and_then(Value::as_str) else {
        return false;
    };
    let Some(host) = mark
        .get("destination")
        .and_then(|destination| destination.get("id"))
        .and_then(Value::as_str)
    else {
        return false;
    };
    receipt.get("operation").and_then(Value::as_str) == Some(operation)
        && receipt.get("host").and_then(Value::as_str) == Some(host)
        && receipt
            .get("thread")
            .and_then(Value::as_str)
            .is_some_and(|thread| !thread.is_empty())
}

#[cfg(test)]
mod tests {
    use super::{Phase, Progress, read};
    use serde_json::{Value, json};

    fn mark(phase: &str, name: &str) -> Value {
        json!({
            "id": "op-1",
            "phase": phase,
            "destination": {"id": "host-1", "name": name, "origin": "https://hidden"},
            "message": null,
            "receipt": null,
        })
    }

    fn read_mark(phase: &str, name: &str) -> Option<Progress> {
        read(true, Some(&mark(phase, name)))
    }

    #[test]
    fn every_known_phase_has_compact_wording() {
        for (phase, expected) in [
            ("waiting", Phase::Waiting),
            ("waiting_for_workers", Phase::WaitingForWorkers),
            ("preparing", Phase::Preparing),
            ("closing", Phase::Closing),
            ("checking", Phase::Checking),
            ("ready", Phase::Ready),
            ("failed", Phase::Failed),
            ("cancelled", Phase::Cancelled),
        ] {
            let progress = read_mark(phase, "Studio").expect(phase);
            assert_eq!(progress.phase, expected);
            assert!(!progress.title().is_empty(), "{phase} title");
            assert!(!progress.detail().is_empty(), "{phase} detail");
        }
    }

    #[test]
    fn wording_names_only_the_destination() {
        let progress = read_mark("preparing", "Studio").unwrap();
        assert_eq!(progress.title(), "Preparing Studio");
        assert!(progress.detail().contains("Keep the source host on."));
        for phase in [
            "waiting",
            "waiting_for_workers",
            "preparing",
            "closing",
            "checking",
            "failed",
            "cancelled",
        ] {
            let progress = read_mark(phase, "Studio").unwrap();
            let shown = format!("{} {}", progress.title(), progress.detail());
            assert!(!shown.contains("host-1"), "{phase} leaked an ID");
            assert!(!shown.contains("op-1"), "{phase} leaked an operation");
            assert!(!shown.contains("https://"), "{phase} leaked a URL");
        }
    }

    #[test]
    fn a_ready_move_is_safe_only_with_a_verified_receipt() {
        let mut value = mark("ready", "Studio");
        let progress = read(true, Some(&value)).unwrap();
        assert_eq!(progress.title(), "Confirming the move");
        assert!(progress.detail().contains("Keep the source host on"));

        value["receipt"] = json!({
            "operation": "op-1",
            "host": "host-1",
            "thread": "thread-1",
            "scope": {"project": "/secret", "route": {}},
        });
        let progress = read(true, Some(&value)).unwrap();
        assert_eq!(progress.title(), "Ready on Studio");
        assert_eq!(progress.detail(), "You can shut down the source host.");

        for receipt in [
            json!({"operation": "other", "host": "host-1", "thread": "thread-1"}),
            json!({"operation": "op-1", "host": "other", "thread": "thread-1"}),
            json!({"operation": "op-1", "host": "host-1", "thread": ""}),
            json!({"operation": "op-1", "host": "host-1"}),
            json!({"operation": "op-1", "host": "host-1", "thread": 7}),
        ] {
            let mut value = mark("ready", "Studio");
            value["receipt"] = receipt.clone();
            let progress = read(true, Some(&value)).unwrap();
            assert_eq!(
                progress.title(),
                "Confirming the move",
                "unverified receipt {receipt}"
            );
            assert!(progress.detail().contains("Keep the source host on"));
        }
    }

    #[test]
    fn a_destination_without_an_id_can_still_be_shown_but_not_trusted() {
        let value = json!({
            "id": "op-1",
            "phase": "ready",
            "destination": {"name": "Studio"},
            "receipt": {"operation": "op-1", "host": "host-1", "thread": "thread-1"},
        });
        let progress = read(true, Some(&value)).unwrap();
        assert_eq!(progress.title(), "Confirming the move");
    }

    #[test]
    fn a_cached_or_absent_mark_is_not_shown() {
        let value = mark("preparing", "Studio");
        assert!(read(false, Some(&value)).is_none());
        assert!(read(true, None).is_none());
        assert!(read(false, None).is_none());
    }

    #[test]
    fn malformed_or_unknown_marks_are_hidden() {
        for value in [
            json!(null),
            json!("preparing"),
            json!({}),
            json!({"phase": 7}),
            json!({"phase": "unknown", "destination": {"name": "Studio"}}),
            json!({"phase": "preparing"}),
            json!({"phase": "preparing", "destination": null}),
            json!({"phase": "preparing", "destination": {"name": null}}),
            json!({"phase": "preparing", "destination": {"name": 4}}),
            json!({"phase": "preparing", "destination": {"name": "   "}}),
        ] {
            assert!(read(true, Some(&value)).is_none(), "should hide {value}");
        }
    }
}
