//! Read the source host's session move status for the opened conversation.
//! The destination has to be opened separately to confirm that it can continue.

use serde_json::Value;

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Progress {
    pub title: String,
    pub detail: String,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Control {
    Cancel,
    Check,
    Retry,
}

pub(crate) struct Controls<'a> {
    pub(crate) operation: &'a str,
    pub(crate) actions: &'static [Control],
}

/// The actions offered by the browser for these same signed host phases.
pub(crate) fn controls(ready: bool, mark: Option<&Value>) -> Option<Controls<'_>> {
    use Control::{Cancel, Check, Retry};
    if !ready {
        return None;
    }
    let mark = mark?;
    let operation = mark["id"].as_str()?;
    uuid::Uuid::parse_str(operation).ok()?;
    let actions: &[Control] = match mark["phase"].as_str()? {
        "waiting" | "waiting_for_workers" | "preparing" => &[Cancel],
        "checking" | "ready" => &[Check],
        "failed" => &[Retry, Cancel],
        _ => return None,
    };
    Some(Controls { operation, actions })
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

/// Read the progress only when the host's mark names this exact operation.
///
/// A review that scheduled a move shows the host's own words for that move,
/// never progress left over from an earlier one.
pub(crate) fn read_operation(
    ready: bool,
    mark: Option<&Value>,
    operation: &str,
) -> Option<Progress> {
    let mark = mark.filter(|mark| mark["id"].as_str() == Some(operation))?;
    read(ready, Some(mark))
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
    fn controls_require_known_phases_and_the_exact_host_operation() {
        let operation = "17af6140-d07e-455f-8be0-45c2081851b2";
        for (phase, actions) in [
            ("waiting", &[Control::Cancel][..]),
            ("waiting_for_workers", &[Control::Cancel][..]),
            ("preparing", &[Control::Cancel][..]),
            ("failed", &[Control::Retry, Control::Cancel][..]),
            ("checking", &[Control::Check][..]),
            ("ready", &[Control::Check][..]),
        ] {
            let mut signed = mark(phase);
            assert!(controls(true, Some(&signed)).is_none());
            signed["id"] = json!(operation);
            assert!(controls(false, Some(&signed)).is_none());
            let got = controls(true, Some(&signed)).unwrap();
            assert_eq!(got.operation, operation);
            assert_eq!(got.actions, actions);
        }
        for phase in ["closing", "cancelled", "unknown"] {
            let mut signed = mark(phase);
            signed["id"] = json!(operation);
            assert!(controls(true, Some(&signed)).is_none());
        }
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

    #[test]
    fn progress_from_another_operation_is_not_this_schedule() {
        let value = mark("waiting");
        let progress = read_operation(true, Some(&value), "operation-id").expect("this operation");
        assert_eq!(progress.title, "Moves to Studio after this turn");
        assert!(
            read_operation(true, Some(&value), "another-operation").is_none(),
            "an earlier move is not this review's acknowledgement"
        );
        assert!(read_operation(true, None, "operation-id").is_none());
        assert!(
            read_operation(false, Some(&value), "operation-id").is_none(),
            "a mark from a connection that is not ready is not live"
        );
        assert!(
            read_operation(true, Some(&json!({"phase": "waiting"})), "operation-id").is_none(),
            "a mark with no operation answers nothing"
        );
    }
}
