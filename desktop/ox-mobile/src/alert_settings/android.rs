//! Signed session-alert settings for the Android Firebase pilot.

#[cfg(all(target_os = "android", feature = "android-fcm"))]
use ox_host_web::client::{self, PairedClient};
use serde::Deserialize;
use serde_json::{Value, json};
use std::io;

/// The host's answer to `native_fcm_session_alerts`: whether this phone can
/// enable typed session alerts right now, and the stored per-phone opt-in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SessionAlertsReply {
    pub(crate) support: bool,
    pub(crate) enabled: bool,
}

/// What this phone knows about the host's typed session-alert setting.
///
/// A paused opt-in stays visible so the phone can turn it off while the
/// relay is unavailable. Enabling always needs confirmed support.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum SessionAlerts {
    #[default]
    Unknown,
    Unsupported,
    Off,
    On,
    Paused,
}

impl SessionAlerts {
    pub(crate) fn from_read(reply: SessionAlertsReply) -> Self {
        match (reply.support, reply.enabled) {
            (true, false) => Self::Off,
            (true, true) => Self::On,
            (false, false) => Self::Unsupported,
            (false, true) => Self::Paused,
        }
    }

    /// Keep a known opt-in available to turn off after a failed refresh.
    pub(crate) fn after_failed_read(self) -> Self {
        if self.is_on() {
            Self::Paused
        } else {
            Self::Unsupported
        }
    }

    pub(crate) fn shows_control(self) -> bool {
        matches!(self, Self::Off | Self::On | Self::Paused)
    }

    pub(crate) fn is_on(self) -> bool {
        matches!(self, Self::On | Self::Paused)
    }

    pub(crate) fn can_change_to(self, enabled: bool) -> bool {
        if enabled {
            self == Self::Off
        } else {
            self.is_on()
        }
    }

    /// A failed or not-yet-issued read may be tried again; an old host's
    /// answer and a known setting may not, until a manual check.
    pub(crate) fn needs_read(self) -> bool {
        self == Self::Unknown
    }
}

fn session_alerts_request(enabled: Option<bool>) -> Value {
    match enabled {
        Some(enabled) => json!({"action": "native_fcm_session_alerts", "enabled": enabled}),
        None => json!({"action": "native_fcm_session_alerts"}),
    }
}

fn parse_session_alerts(reply: &Value) -> io::Result<SessionAlertsReply> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Reply {
        support: bool,
        enabled: bool,
    }

    // Serde also decodes a struct from a sequence; the contract is one
    // object with exactly these two booleans.
    if !reply.is_object() {
        return Err(io::Error::other(
            "The host returned an unknown session alert setting.",
        ));
    }
    let reply: Reply = serde_json::from_value(reply.clone())
        .map_err(|_| io::Error::other("The host returned an unknown session alert setting."))?;
    Ok(SessionAlertsReply {
        support: reply.support,
        enabled: reply.enabled,
    })
}

/// Read or change the host's dedicated typed session-alert opt-in. An old
/// host has no such action and answers with an error.
#[cfg(all(target_os = "android", feature = "android-fcm"))]
pub(crate) fn session_alerts(
    client: &PairedClient,
    enabled: Option<bool>,
) -> io::Result<SessionAlertsReply> {
    parse_session_alerts(
        &client::runtime()?.block_on(client.settings(session_alerts_request(enabled)))?,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_session_alert_request_is_explicit_and_has_no_device_field() {
        assert_eq!(
            session_alerts_request(None),
            json!({"action": "native_fcm_session_alerts"})
        );
        assert_eq!(
            session_alerts_request(Some(true)),
            json!({"action": "native_fcm_session_alerts", "enabled": true})
        );
        assert_eq!(
            session_alerts_request(Some(false)),
            json!({"action": "native_fcm_session_alerts", "enabled": false})
        );
    }

    #[test]
    fn the_session_alert_reply_needs_both_exact_booleans() {
        assert_eq!(
            parse_session_alerts(&json!({"support": true, "enabled": false})).unwrap(),
            SessionAlertsReply {
                support: true,
                enabled: false,
            }
        );
        assert_eq!(
            parse_session_alerts(&json!({"support": false, "enabled": true})).unwrap(),
            SessionAlertsReply {
                support: false,
                enabled: true,
            }
        );
        // An old host answers with its old preference shape, and anything
        // that is not the exact capability object is refused.
        for reply in [
            json!({"preferences": {"fcm_session_alerts": true}}),
            json!({"status": "disabled"}),
            json!({"support": false}),
            json!({"support": true, "enabled": "true"}),
            json!({"support": true, "enabled": true, "extra": 1}),
            json!([true, true]),
            json!(null),
        ] {
            assert!(parse_session_alerts(&reply).is_err(), "{reply}");
        }
    }

    #[test]
    fn support_and_stored_opt_in_determine_the_control() {
        assert_eq!(
            SessionAlerts::from_read(SessionAlertsReply {
                support: false,
                enabled: false,
            }),
            SessionAlerts::Unsupported
        );
        assert_eq!(
            SessionAlerts::from_read(SessionAlertsReply {
                support: false,
                enabled: true,
            }),
            SessionAlerts::Paused
        );
        assert_eq!(
            SessionAlerts::from_read(SessionAlertsReply {
                support: true,
                enabled: false,
            }),
            SessionAlerts::Off
        );
        assert_eq!(
            SessionAlerts::from_read(SessionAlertsReply {
                support: true,
                enabled: true,
            }),
            SessionAlerts::On
        );

        assert!(SessionAlerts::Unknown.needs_read());
        assert!(!SessionAlerts::Unsupported.needs_read());
    }

    #[test]
    fn a_paused_opt_in_can_only_be_turned_off() {
        let paused = SessionAlerts::On.after_failed_read();
        assert_eq!(paused, SessionAlerts::Paused);
        assert!(paused.shows_control());
        assert!(paused.is_on());
        assert!(paused.can_change_to(false));
        assert!(!paused.can_change_to(true));
        assert!(SessionAlerts::Off.can_change_to(true));
        assert!(!SessionAlerts::Off.can_change_to(false));
        assert!(!SessionAlerts::Unsupported.shows_control());
        assert!(!SessionAlerts::Unsupported.can_change_to(true));
    }
}
