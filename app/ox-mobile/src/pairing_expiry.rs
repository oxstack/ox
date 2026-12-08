//! Pairing inactivity expiry request builder and reply validator for OX Mobile.
use serde_json::{Value, json};
use std::io;

pub(crate) fn default_pairing_expiry_days() -> Option<u32> {
    Some(30)
}

pub(crate) const PRESETS: [(Option<u32>, &str); 3] = [
    (Some(30), "30 days"),
    (Some(90), "90 days"),
    (None, "Never"),
];

pub(crate) fn request(days: Option<u32>) -> Value {
    json!({"action": "pairing_expiry", "days": days})
}

pub(crate) fn confirm(reply: &Value, expected: Option<u32>) -> io::Result<()> {
    let Some(actual) = reply.get("days") else {
        return Err(io::Error::other(
            "The host did not confirm the pairing expiry setting. Refresh and try again.",
        ));
    };
    let matches = match expected {
        None => actual.is_null(),
        Some(days) => actual.as_u64() == Some(u64::from(days)),
    };
    if matches {
        Ok(())
    } else {
        Err(io::Error::other(
            "The host did not confirm the pairing expiry setting. Refresh and try again.",
        ))
    }
}

pub(crate) fn notice(days: Option<u32>) -> String {
    match days {
        Some(days) => format!("Unused pairings now expire after {days} days."),
        None => "Unused pairings no longer expire automatically.".into(),
    }
}

pub(crate) fn summary(days: Option<u32>) -> String {
    match days {
        Some(days) if !PRESETS.iter().any(|(preset, _)| *preset == Some(days)) => format!(
            "Currently {days} days. Unused phone and desktop pairings expire after inactivity; worker links are unaffected."
        ),
        Some(days) => format!(
            "Unused phone and desktop pairings expire after {days} days of inactivity. Worker links are unaffected."
        ),
        None => "Phone and desktop pairings stay active until you revoke them.".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_serializes_days_and_null_for_never() {
        assert_eq!(
            request(Some(30)),
            json!({"action": "pairing_expiry", "days": 30})
        );
        assert_eq!(
            request(Some(90)),
            json!({"action": "pairing_expiry", "days": 90})
        );
        assert_eq!(
            request(None),
            json!({"action": "pairing_expiry", "days": null})
        );
    }

    #[test]
    fn confirm_requires_exact_days_echo_from_host() {
        assert!(confirm(&json!({"days": 30}), Some(30)).is_ok());
        assert!(confirm(&json!({"days": null}), None).is_ok());
        assert!(confirm(&json!({"days": 90}), Some(30)).is_err());
        assert!(confirm(&json!({"days": 30}), None).is_err());
        assert!(confirm(&json!({"days": null}), Some(30)).is_err());
        assert!(confirm(&json!({"status": "applied"}), Some(30)).is_err());
    }

    #[test]
    fn summary_and_notice_cover_presets_custom_and_never() {
        assert_eq!(default_pairing_expiry_days(), Some(30));
        for (preset, label) in PRESETS {
            assert!(!label.is_empty());
            assert!(!notice(preset).is_empty());
            assert!(!summary(preset).is_empty());
        }
        assert!(summary(Some(14)).contains("Currently 14 days"));
        assert!(summary(None).contains("until you revoke them"));
    }
}
