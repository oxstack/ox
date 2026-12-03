//! Which alerts this phone gets from a paired host, and the host's push
//! service. Both are host settings read and changed with signed requests;
//! this module holds the wire shapes and the rules, apart from any screen.
use ox_host_web::{
    client::{self, PairedClient},
    push_service::{Edit, PushService},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::io;

/// One kind of alert a phone can turn on or off.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Event {
    Approval,
    Question,
    Finished,
    GoalReached,
    Failed,
}

impl Event {
    pub(crate) const ALL: [Self; 5] = [
        Self::Approval,
        Self::Question,
        Self::Finished,
        Self::GoalReached,
        Self::Failed,
    ];

    /// The host's name for it in `push_preferences`.
    pub(crate) fn key(self) -> &'static str {
        match self {
            Self::Approval => "approval",
            Self::Question => "question",
            Self::Finished => "finished",
            Self::GoalReached => "goal_reached",
            Self::Failed => "failed",
        }
    }

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Approval => "Approvals",
            Self::Question => "Questions",
            Self::Finished => "Finished",
            Self::GoalReached => "Goal reached",
            Self::Failed => "Failed",
        }
    }

    /// A stable element id for its control.
    pub(crate) fn control_id(self) -> &'static str {
        match self {
            Self::Approval => "alert-kind-approval",
            Self::Question => "alert-kind-question",
            Self::Finished => "alert-kind-finished",
            Self::GoalReached => "alert-kind-goal-reached",
            Self::Failed => "alert-kind-failed",
        }
    }
}

/// The host's record of this device's choices. The defaults are the host's:
/// everything but the goal alert.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub(crate) struct Preferences {
    pub(crate) enabled: bool,
    pub(crate) approval: bool,
    pub(crate) question: bool,
    pub(crate) finished: bool,
    pub(crate) goal_reached: bool,
    pub(crate) failed: bool,
}

impl Default for Preferences {
    fn default() -> Self {
        Self {
            enabled: true,
            approval: true,
            question: true,
            finished: true,
            goal_reached: false,
            failed: true,
        }
    }
}

impl Preferences {
    pub(crate) fn get(&self, event: Event) -> bool {
        match event {
            Event::Approval => self.approval,
            Event::Question => self.question,
            Event::Finished => self.finished,
            Event::GoalReached => self.goal_reached,
            Event::Failed => self.failed,
        }
    }

    /// The label for one kind's control, which states what a tap leaves.
    pub(crate) fn control_label(&self, event: Event) -> String {
        format!(
            "{}: {}",
            event.label(),
            if self.get(event) { "on" } else { "off" }
        )
    }
}

fn read_request() -> Value {
    json!({"action": "push_preferences"})
}

fn change_request(event: &'static str, value: bool) -> Value {
    json!({"action": "push_preferences", "change": {"event": event, "value": value}})
}

/// One signed per-kind preference change.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Change {
    Event(Event, bool),
}

impl Change {
    fn request(self) -> Value {
        match self {
            Self::Event(event, value) => change_request(event.key(), value),
        }
    }
}

/// The host's answer to `native_fcm_session_alerts`: whether this phone can
/// enable typed session alerts right now, and the stored per-phone opt-in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SessionAlertsReply {
    pub(crate) support: bool,
    pub(crate) enabled: bool,
}

/// What this phone knows about the host's typed session-alert setting.
///
/// An old host answers with an error, and an unsupported or transient answer
/// is a definite "hide" until the next manual check. Only a supported answer
/// shows the control.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum SessionAlerts {
    #[default]
    Unknown,
    Unsupported,
    Off,
    On,
}

impl SessionAlerts {
    pub(crate) fn from_read(reply: SessionAlertsReply) -> Self {
        match (reply.support, reply.enabled) {
            (true, false) => Self::Off,
            (true, true) => Self::On,
            (false, _) => Self::Unsupported,
        }
    }

    /// Apply a successful change. An enable honours the host's refusal. An
    /// explicit disable keeps the control available: the host stores it even
    /// when it could not reach the relay, and the next manual check refreshes
    /// the capability.
    pub(crate) fn after_write(self, on: bool, reply: SessionAlertsReply) -> Self {
        match (on, reply.support, reply.enabled) {
            (true, true, true) => Self::On,
            (true, false, _) => Self::Unsupported,
            (false, _, false) => Self::Off,
            _ => self,
        }
    }

    /// Whether the host has the setting and the control belongs on the card.
    pub(crate) fn supported(self) -> bool {
        matches!(self, Self::Off | Self::On)
    }

    pub(crate) fn is_on(self) -> bool {
        self == Self::On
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
pub(crate) fn session_alerts(
    client: &PairedClient,
    enabled: Option<bool>,
) -> io::Result<SessionAlertsReply> {
    parse_session_alerts(
        &client::runtime()?.block_on(client.settings(session_alerts_request(enabled)))?,
    )
}

fn parse_preferences(reply: &Value) -> io::Result<Preferences> {
    reply
        .get("preferences")
        .cloned()
        .and_then(|preferences| serde_json::from_value(preferences).ok())
        .ok_or_else(|| io::Error::other("The host returned unknown alert preferences."))
}

/// Read this device's choices, or change one and read the result.
pub(crate) fn preferences(
    client: &PairedClient,
    change: Option<Change>,
) -> io::Result<Preferences> {
    let request = match change {
        Some(change) => change.request(),
        None => read_request(),
    };
    parse_preferences(&client::runtime()?.block_on(client.settings(request))?)
}

/// The edit that turns the host's push service on and leaves the rest as it
/// is, or `None` when it is already on.
fn turn_on(current: PushService) -> Option<Edit> {
    (!current.enabled).then(|| Edit {
        after: PushService {
            enabled: true,
            ..current.clone()
        },
        before: current,
    })
}

/// Turn the paired host's push service on. An older host has no such setting
/// and answers with an error.
pub(crate) fn turn_on_host_push(client: &PairedClient) -> io::Result<()> {
    let runtime = client::runtime()?;
    let current: PushService = serde_json::from_value(
        runtime.block_on(client.settings(json!({"action": "push_service"})))?,
    )
    .map_err(io::Error::other)?;
    if let Some(edit) = turn_on(current) {
        runtime.block_on(client.settings(json!({"action": "push_service", "edit": edit})))?;
    }
    Ok(())
}

/// Whether to offer alerts on the home screen: the host can deliver them and
/// this phone has not yet said yes or no for this pairing.
pub(crate) fn offer_due(host_ready: bool, has_chosen: bool) -> bool {
    host_ready && !has_chosen
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_use_the_hosts_names() {
        assert_eq!(read_request(), json!({"action": "push_preferences"}));
        let keys: Vec<_> = Event::ALL.iter().map(|event| event.key()).collect();
        assert_eq!(
            keys,
            ["approval", "question", "finished", "goal_reached", "failed"]
        );
        assert_eq!(
            Change::Event(Event::GoalReached, true).request(),
            json!({"action": "push_preferences", "change": {"event": "goal_reached", "value": true}})
        );
    }

    #[test]
    fn a_reply_is_read_and_a_missing_field_takes_the_hosts_default() {
        let reply = json!({
            "preferences": {"enabled": true, "approval": false, "goal_reached": true},
            "subscribed": false,
        });
        let preferences = parse_preferences(&reply).unwrap();
        assert!(!preferences.get(Event::Approval));
        assert!(preferences.get(Event::GoalReached));
        assert!(preferences.get(Event::Question));
        assert_eq!(preferences.control_label(Event::Approval), "Approvals: off");
        assert_eq!(
            preferences.control_label(Event::GoalReached),
            "Goal reached: on"
        );

        assert_eq!(
            parse_preferences(&json!({"preferences": {}})).unwrap(),
            Preferences::default()
        );
        assert!(parse_preferences(&json!({"status": "disabled"})).is_err());
        assert!(parse_preferences(&json!({"preferences": "all"})).is_err());
    }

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
    fn an_unsupported_read_hides_the_control_and_an_explicit_disable_keeps_it() {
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
            SessionAlerts::Unsupported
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

        // A supported switch stays visible and off after disabling, even if
        // the relay dropped away during the write.
        assert_eq!(
            SessionAlerts::On.after_write(
                false,
                SessionAlertsReply {
                    support: false,
                    enabled: false,
                },
            ),
            SessionAlerts::Off
        );
        // Enabling is refused while unsupported.
        assert_eq!(
            SessionAlerts::Off.after_write(
                true,
                SessionAlertsReply {
                    support: false,
                    enabled: false,
                },
            ),
            SessionAlerts::Unsupported
        );
        assert_eq!(
            SessionAlerts::Off.after_write(
                true,
                SessionAlertsReply {
                    support: true,
                    enabled: true,
                },
            ),
            SessionAlerts::On
        );
        assert!(SessionAlerts::Unknown.needs_read());
        assert!(!SessionAlerts::Unsupported.needs_read());
    }

    #[test]
    fn every_kind_has_its_own_label_and_control() {
        let mut labels: Vec<_> = Event::ALL.iter().map(|event| event.label()).collect();
        let mut ids: Vec<_> = Event::ALL.iter().map(|event| event.control_id()).collect();
        labels.sort_unstable();
        labels.dedup();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!((labels.len(), ids.len()), (5, 5));
    }

    #[test]
    fn turning_the_host_on_keeps_its_service_and_does_nothing_when_on() {
        assert!(turn_on(PushService::default()).is_none());
        let off = PushService {
            enabled: false,
            origin: "https://push.example".into(),
            credential: false,
        };
        let edit = turn_on(off.clone()).unwrap();
        assert_eq!(edit.before, off);
        assert!(edit.after.enabled);
        assert_eq!(edit.after.origin, "https://push.example");
        // The wire form is what the host's signed action reads.
        assert_eq!(
            serde_json::to_value(&edit).unwrap(),
            json!({
                "before": {"enabled": false, "origin": "https://push.example"},
                "after": {"enabled": true, "origin": "https://push.example"},
            })
        );
    }

    #[test]
    fn alerts_are_offered_once_the_host_is_ready_and_until_the_phone_chooses() {
        assert!(offer_due(true, false));
        assert!(!offer_due(true, true));
        assert!(!offer_due(false, false));
    }
}
