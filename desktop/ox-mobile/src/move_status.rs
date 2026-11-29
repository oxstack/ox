//! Read the source host's session move status for the opened conversation.
//! The destination has to be opened separately to confirm that it can continue.

use serde_json::Value;

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Progress {
    pub title: String,
    pub detail: String,
}

/// Read only a known phase and destination label from the active replica.
pub(crate) fn read(ready: bool, mark: Option<&Value>) -> Option<Progress> {
    if !ready {
        return None;
    }
    let mark = mark?;
    let destination = mark.get("destination")?.get("name")?.as_str()?.trim();
    if destination.is_empty() {
        return None;
    }
    let (title, detail) = match mark.get("phase")?.as_str()? {
        "waiting" => (
            format!("Moves to {destination} after this turn"),
            "Keep the source host on until the move is ready.".into(),
        ),
        "waiting_for_workers" => (
            "Waiting for workers".into(),
            format!("The move to {destination} starts after the workers finish."),
        ),
        "preparing" => (
            format!("Preparing {destination}"),
            "Copying the conversation and working files. Keep the source host on.".into(),
        ),
        "closing" => (
            "Closing on the source host".into(),
            format!("Keep the source host on until {destination} confirms the move."),
        ),
        "checking" => (
            "Confirming the move".into(),
            format!("Keep the source host on while OX checks whether {destination} can continue."),
        ),
        "ready" => (
            "Source reports the move is ready".into(),
            format!("Open the session on {destination} to confirm it can continue."),
        ),
        "failed" => (
            format!("Couldn’t prepare {destination}"),
            "Your session is still on the source host.".into(),
        ),
        "cancelled" => (
            "Move cancelled".into(),
            "Your session is still on the source host.".into(),
        ),
        _ => return None,
    };
    Some(Progress { title, detail })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn mark(phase: &str) -> Value {
        json!({
            "id": "operation-id",
            "phase": phase,
            "destination": {"id": "host-id", "name": "Studio", "origin": "https://hidden"},
            "receipt": {"operation": "operation-id", "host": "host-id", "thread": "thread-id"}
        })
    }

    #[test]
    fn uses_the_host_phase_and_only_the_destination_name() {
        for (phase, title) in [
            ("waiting", "Moves to Studio after this turn"),
            ("waiting_for_workers", "Waiting for workers"),
            ("preparing", "Preparing Studio"),
            ("closing", "Closing on the source host"),
            ("checking", "Confirming the move"),
            ("ready", "Source reports the move is ready"),
            ("failed", "Couldn’t prepare Studio"),
            ("cancelled", "Move cancelled"),
        ] {
            let progress = read(true, Some(&mark(phase))).expect(phase);
            assert_eq!(progress.title, title);
            assert!(!progress.detail.is_empty());
            for private in ["operation-id", "host-id", "thread-id", "https://"] {
                assert!(!progress.detail.contains(private));
                assert!(!progress.title.contains(private));
            }
        }
    }

    #[test]
    fn a_source_ready_status_does_not_verify_the_destination() {
        let with_receipt = mark("ready");
        let mut without_receipt = with_receipt.clone();
        without_receipt["receipt"] = Value::Null;
        let progress = read(true, Some(&with_receipt)).unwrap();
        assert_eq!(
            read(true, Some(&without_receipt)),
            Some(Progress {
                title: progress.title,
                detail: "Open the session on Studio to confirm it can continue.".into(),
            })
        );
    }

    #[test]
    fn unavailable_or_malformed_status_stays_hidden() {
        let value = mark("preparing");
        assert!(read(false, Some(&value)).is_none());
        assert!(read(true, None).is_none());
        for value in [
            Value::Null,
            json!({"phase": "preparing"}),
            json!({"phase": "unknown", "destination": {"name": "Studio"}}),
            json!({"phase": "preparing", "destination": {"name": " "}}),
            json!({"phase": "preparing", "destination": {"name": 7}}),
        ] {
            assert!(read(true, Some(&value)).is_none(), "{value}");
        }
    }
}
