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

fn change_request(event: Event, value: bool) -> Value {
    json!({"action": "push_preferences", "change": {"event": event.key(), "value": value}})
}

fn approval_actions_request(enabled: Option<bool>) -> Value {
    match enabled {
        Some(enabled) => json!({"action": "native_push_approval_actions", "enabled": enabled}),
        None => json!({"action": "native_push_approval_actions"}),
    }
}

fn parse_approval_actions(reply: &Value) -> io::Result<bool> {
    let invalid = || io::Error::other("The host returned an unknown approval action setting.");
    let object = reply.as_object().ok_or_else(invalid)?;
    let mut fields = object.iter();
    let (key, enabled) = fields.next().ok_or_else(invalid)?;
    if key != "enabled" || fields.next().is_some() {
        return Err(invalid());
    }
    enabled.as_bool().ok_or_else(invalid)
}

/// The paired host's opt-in for notification actions, as this phone knows it.
///
/// A host that predates the setting refuses the signed action; the control is
/// hidden. A failed read stays [`Self::Unknown`] so the next explicit check can
/// try again. An explicit `false` is a supported setting shown as off.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum ApprovalActions {
    #[default]
    Unknown,
    Unsupported,
    Off,
    On,
}

impl ApprovalActions {
    pub(crate) fn from_read(result: io::Result<bool>) -> Self {
        match result {
            Ok(true) => Self::On,
            Ok(false) => Self::Off,
            // An old host answers the unknown action with a bad request, and
            // a newer host that does not know it answers as unsupported.
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::InvalidInput | io::ErrorKind::Unsupported
                ) =>
            {
                Self::Unsupported
            }
            Err(_) => Self::Unknown,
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
    /// refusal may not be polled.
    pub(crate) fn needs_read(self) -> bool {
        self == Self::Unknown
    }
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
    change: Option<(Event, bool)>,
) -> io::Result<Preferences> {
    let request = match change {
        Some((event, value)) => change_request(event, value),
        None => read_request(),
    };
    parse_preferences(&client::runtime()?.block_on(client.settings(request))?)
}

/// Read or change this phone's notification-action opt-in. The request carries
/// no device id: only the signed caller's own pairing can be read or written.
pub(crate) fn approval_actions(client: &PairedClient, enabled: Option<bool>) -> io::Result<bool> {
    let reply = client::runtime()?.block_on(client.settings(approval_actions_request(enabled)))?;
    parse_approval_actions(&reply)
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
            change_request(Event::GoalReached, true),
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
    fn approval_action_requests_read_or_set_only_the_callers_pairing() {
        assert_eq!(
            approval_actions_request(None),
            json!({"action": "native_push_approval_actions"})
        );
        assert_eq!(
            approval_actions_request(Some(true)),
            json!({"action": "native_push_approval_actions", "enabled": true})
        );
        assert_eq!(
            approval_actions_request(Some(false)),
            json!({"action": "native_push_approval_actions", "enabled": false})
        );
    }

    #[test]
    fn an_approval_action_reply_is_exactly_one_enabled_bool() {
        assert!(parse_approval_actions(&json!({"enabled": true})).unwrap());
        assert!(!parse_approval_actions(&json!({"enabled": false})).unwrap());
        for reply in [
            json!({}),
            json!({"enabled": null}),
            json!({"enabled": 1}),
            json!({"enabled": "true"}),
            json!({"enabled": true, "subscribed": false}),
            json!({"status": "enabled"}),
            json!(true),
            json!([true]),
        ] {
            assert!(parse_approval_actions(&reply).is_err(), "{reply}");
        }
    }

    #[test]
    fn approval_actions_hide_until_supported_and_retry_only_an_unknown_read() {
        assert_eq!(ApprovalActions::from_read(Ok(true)), ApprovalActions::On);
        assert_eq!(ApprovalActions::from_read(Ok(false)), ApprovalActions::Off);
        assert!(ApprovalActions::Off.supported());
        assert!(!ApprovalActions::Off.is_on());
        assert!(!ApprovalActions::Off.needs_read());
        assert!(ApprovalActions::On.supported());
        assert!(ApprovalActions::On.is_on());

        let unsupported =
            || ApprovalActions::from_read(Err(io::Error::from(io::ErrorKind::InvalidInput)));
        assert_eq!(unsupported(), ApprovalActions::Unsupported);
        assert_eq!(
            ApprovalActions::from_read(Err(io::Error::from(io::ErrorKind::Unsupported))),
            ApprovalActions::Unsupported
        );
        assert!(!unsupported().supported());
        assert!(!unsupported().needs_read());

        let unknown = ApprovalActions::from_read(Err(io::Error::from(io::ErrorKind::WouldBlock)));
        assert_eq!(unknown, ApprovalActions::Unknown);
        assert!(!unknown.supported());
        assert!(unknown.needs_read());
        assert_eq!(ApprovalActions::default(), ApprovalActions::Unknown);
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
