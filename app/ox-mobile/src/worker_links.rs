//! Worker link fields returned for a signed settings request. The host scopes
//! incoming registrations to the phone's login.
use ox_desk_core::{modes::Level, settings_protocol::model::Secret};
use ox_host_web::client::Invitation;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[cfg(any(target_os = "ios", target_os = "android"))]
mod screen;
#[cfg(any(target_os = "ios", target_os = "android"))]
pub(crate) use screen::WorkerLinks;

#[derive(Deserialize)]
struct Inventory {
    #[serde(rename = "hosts")]
    outgoing: Vec<Outgoing>,
    incoming: Vec<Incoming>,
    #[serde(default)]
    supports_session_moves: bool,
    #[serde(default)]
    supports_routine_access: bool,
    mode_policy: Option<ox_desk_core::host_policy::HostPolicy>,
    host_use: Option<std::collections::HashMap<String, ox_host_web::devices::HostUse>>,
    cleanup: Option<std::collections::HashMap<String, bool>>,
    paused: Option<std::collections::HashMap<String, ox_host_web::devices::HostPause>>,
    project_checks: Option<std::collections::HashMap<String, ox_host_web::devices::ProjectCheck>>,
}

#[derive(Deserialize)]
struct Outgoing {
    id: Option<String>,
    name: String,
    origin: String,
}

#[derive(Clone)]
struct Link {
    id: String,
    origin: String,
}

#[cfg(any(target_os = "ios", target_os = "android"))]
impl Outgoing {
    fn link(&self) -> Option<Link> {
        Some(Link {
            id: self.id.as_ref().filter(|id| !id.trim().is_empty())?.clone(),
            origin: self.origin.clone(),
        })
    }
}

enum LinkEdit {
    Add { address: Secret, origin: String },
    Remove(Link),
    RevokeIncoming(String),
}

impl LinkEdit {
    fn from_clipboard(text: String) -> Result<Self, &'static str> {
        let text = Secret::from(text);
        let address = text.expose().trim();
        let invite = Invitation::parse(address, "")
            .map_err(|_| "Copy a full host invitation from the receiving host and try again.")?;
        if invite.target().is_some() {
            return Err("Copy a host invitation from the receiving host, without a conversation.");
        }
        Ok(Self::Add {
            address: Secret::from(address.to_owned()),
            origin: invite.origin,
        })
    }

    fn request(&self) -> Value {
        match self {
            Self::Add { address, .. } => {
                json!({"action": "add_worker_link", "address": address, "code": ""})
            }
            Self::Remove(link) => json!({"action": "remove_worker_link", "host": link.id}),
            Self::RevokeIncoming(id) => json!({"action": "revoke_device", "id": id}),
        }
    }

    fn verified(&self, reply: &Value, inventory: &Inventory) -> Result<&'static str, &'static str> {
        match self {
            Self::Add { origin, .. } => {
                let link = reply["id"].as_str().map(|id| Link {
                    id: id.into(),
                    origin: origin.clone(),
                });
                if reply["origin"].as_str() == Some(origin.as_str())
                    && link.as_ref().is_some_and(|link| inventory.contains(link))
                {
                    return Ok(
                        "Host linked. It may use what the invitation granted: workers, commands or both.",
                    );
                }
            }
            Self::Remove(link)
                if reply["removed"] == true
                    && !inventory.outgoing.iter().any(|row| {
                        row.id.as_deref() == Some(link.id.as_str()) || row.origin == link.origin
                    }) =>
            {
                return if reply["revoked"] == true {
                    Ok("Worker link removed.")
                } else {
                    Err("Removed here. Revoke the incoming worker grant on the receiving host.")
                };
            }
            Self::Remove(_) => {}
            Self::RevokeIncoming(id)
                if reply["status"] == "applied"
                    && !inventory
                        .incoming
                        .iter()
                        .any(|row| row.id.as_deref() == Some(id.as_str())) =>
            {
                return Ok("Incoming worker link revoked.");
            }
            Self::RevokeIncoming(_) => {}
        }
        Err("The change could not be confirmed. Review the refreshed links before trying again.")
    }
}

#[derive(Deserialize)]
struct Incoming {
    id: Option<String>,
    label: String,
    worker: Grant,
}

#[derive(Clone, PartialEq, Eq, Deserialize, Serialize)]
struct Grant {
    source: Option<String>,
    may_launch: bool,
    ceiling: Level,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    may_sync_memory: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    may_accept_moves: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    may_manage_routines: bool,
    /// The host compares the whole grant, so this is kept even though only
    /// the commands switch changes it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    may_run_commands: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum GrantKind {
    Launch,
    Ceiling(Level),
    Memory,
    Moves,
    Routines,
    Commands,
}

/// Exact incoming registration and the full receiver-side grant the user saw.
#[derive(Clone, PartialEq, Eq)]
struct GrantEdit {
    id: String,
    before: Grant,
    kind: GrantKind,
}

impl Incoming {
    fn grant_edit(&self, kind: GrantKind) -> Option<GrantEdit> {
        let id = self.id.as_ref().filter(|id| !id.trim().is_empty())?;
        let source = self.worker.source.as_ref()?;
        uuid::Uuid::parse_str(source).ok()?;
        Some(GrantEdit {
            id: id.clone(),
            before: self.worker.clone(),
            kind,
        })
    }
}

impl Inventory {
    fn contains(&self, link: &Link) -> bool {
        let mut matches = self.outgoing.iter().filter(|host| {
            host.id.as_deref() == Some(link.id.as_str()) || host.origin == link.origin
        });
        matches.next().is_some_and(|host| {
            host.id.as_deref() == Some(link.id.as_str()) && host.origin == link.origin
        }) && matches.next().is_none()
    }

    fn matches(&self, binding: &GrantEdit) -> bool {
        let mut registered = self
            .incoming
            .iter()
            .filter(|row| row.id.as_deref() == Some(binding.id.as_str()));
        registered
            .next()
            .and_then(|incoming| incoming.grant_edit(binding.kind))
            .as_ref()
            == Some(binding)
            && registered.next().is_none()
    }
}

impl GrantEdit {
    fn enabled(&self) -> bool {
        match self.kind {
            GrantKind::Launch => !self.before.may_launch,
            GrantKind::Ceiling(_) => true,
            GrantKind::Memory => !self.before.may_sync_memory,
            GrantKind::Moves => !self.before.may_accept_moves,
            GrantKind::Routines => !self.before.may_manage_routines,
            GrantKind::Commands => !self.before.may_run_commands,
        }
    }

    fn request(&self) -> Value {
        match self.kind {
            GrantKind::Commands => json!({
                "action":"command_access",
                "id":self.id,
                "before":self.before,
                "enabled":self.enabled()
            }),
            GrantKind::Routines => json!({
                "action":"routine_access",
                "id":self.id,
                "before":self.before,
                "enabled":self.enabled()
            }),
            GrantKind::Memory => json!({
                "action": "edit_worker_link",
                "id": self.id,
                "before": self.before,
                "may_launch": self.before.may_launch,
                "ceiling": self.before.ceiling,
                "may_sync_memory": self.enabled(),
            }),
            GrantKind::Launch => json!({
                "action": "edit_worker_link",
                "id": self.id,
                "before": self.before,
                "may_launch": self.enabled(),
                "ceiling": self.before.ceiling,
            }),
            GrantKind::Ceiling(ceiling) => json!({
                "action": "edit_worker_link",
                "id": self.id,
                "before": self.before,
                "may_launch": self.before.may_launch,
                "ceiling": ceiling,
            }),
            GrantKind::Moves => json!({
                "action": "edit_worker_link",
                "id": self.id,
                "before": self.before,
                "may_launch": self.before.may_launch,
                "ceiling": self.before.ceiling,
                "may_accept_moves": self.enabled(),
            }),
        }
    }

    fn verified(&self, inventory: &Inventory) -> bool {
        let mut applied = self.clone();
        match self.kind {
            GrantKind::Launch => applied.before.may_launch = self.enabled(),
            GrantKind::Ceiling(ceiling) => applied.before.ceiling = ceiling,
            GrantKind::Memory => applied.before.may_sync_memory = self.enabled(),
            GrantKind::Moves => applied.before.may_accept_moves = self.enabled(),
            GrantKind::Routines => applied.before.may_manage_routines = self.enabled(),
            GrantKind::Commands => applied.before.may_run_commands = self.enabled(),
        }
        inventory.matches(&applied)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const SOURCE: &str = "673a874d-a552-4db0-83d2-ec67e1e1ce4a";
    const REPLACEMENT: &str = "d9852581-0de3-4116-82b2-e24b0109eb34";

    #[test]
    fn project_check_controls_are_disclosed_by_the_host() {
        assert!(inventory(vec![]).project_checks.is_none());
        let supported: Inventory = serde_json::from_value(json!({"hosts":[],"incoming":[],
            "project_checks":{(SOURCE):{"project":"/example/work","label":"Work"}}
        }))
        .unwrap();
        assert_eq!(supported.project_checks.unwrap()[SOURCE].label, "Work");
    }

    #[test]
    fn older_inventory_has_no_host_use_and_new_inventory_preserves_each_link_note() {
        let legacy = inventory(vec![]);
        assert!(legacy.host_use.is_none());
        let supported: Inventory = serde_json::from_value(json!({
            "hosts":[],
            "incoming":[],
            "host_use":{
                (SOURCE): {"by_name":true,"note":"Use for iOS builds"},
                (REPLACEMENT): {"by_name":false,"note":"Use for Linux tests"}
            }
        }))
        .unwrap();
        let policies = supported.host_use.unwrap();
        assert!(policies[SOURCE].by_name);
        assert_eq!(policies[SOURCE].note, "Use for iOS builds");
        assert!(!policies[REPLACEMENT].by_name);
        assert_eq!(policies[REPLACEMENT].note, "Use for Linux tests");
    }

    #[test]
    fn only_new_hosts_offer_pause_controls() {
        assert!(inventory(vec![]).paused.is_none());
        let supported: Inventory = serde_json::from_value(json!({
            "hosts":[], "incoming":[],
            "paused":{(SOURCE):{"until":null}}
        }))
        .unwrap();
        let paused = supported.paused.unwrap();
        assert_eq!(paused[SOURCE].until, None);
        assert!(!paused.contains_key(REPLACEMENT));
    }

    #[test]
    fn cache_cleanup_requires_support_and_the_individual_link_grant() {
        assert!(inventory(vec![]).cleanup.is_none());
        let supported: Inventory = serde_json::from_value(json!({
            "hosts":[], "incoming":[],
            "cleanup":{(SOURCE):true,(REPLACEMENT):false}
        }))
        .unwrap();
        let cleanup = supported.cleanup.unwrap();
        assert!(cleanup[SOURCE]);
        assert!(!cleanup[REPLACEMENT]);
    }

    #[test]
    fn clipboard_request_adds_a_worker_link_and_checks_the_refreshed_host() {
        let origin = format!("iroh://{}", "a".repeat(64));
        let invitation = format!("{origin}/#pair={}", "b".repeat(43));
        let edit = LinkEdit::from_clipboard(format!(" {invitation}\n")).unwrap();
        assert_eq!(
            edit.request(),
            json!({"action":"add_worker_link", "address":invitation, "code":""})
        );
        let row = json!({"id":SOURCE, "origin":origin, "name":"Builder"});
        let view: Inventory =
            serde_json::from_value(json!({"hosts":[row], "incoming":[]})).unwrap();
        assert!(
            edit.verified(&row, &view)
                .unwrap()
                .starts_with("Host linked.")
        );
        assert!(edit.verified(&row, &inventory(vec![])).is_err());
        let different = json!({"id":REPLACEMENT, "origin":origin, "name":"Other"});
        assert!(edit.verified(&different, &view).is_err());
        assert!(LinkEdit::from_clipboard(origin).is_err());
    }

    #[test]
    fn outgoing_removal_requires_a_unique_link_and_reports_remote_revocation() {
        let origin = "iroh://ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff";
        let link = Link {
            id: SOURCE.into(),
            origin: origin.into(),
        };
        let row = json!({"id":SOURCE, "origin":origin, "name":"Builder"});
        let replacement = json!({"id":SOURCE, "origin":"iroh://1111111111111111111111111111111111111111111111111111111111111111", "name":"Other"});
        let rows: Inventory = serde_json::from_value(json!({
            "hosts":[row, replacement], "incoming":[]
        }))
        .unwrap();
        assert!(!rows.contains(&link));

        let edit = LinkEdit::Remove(link);
        let empty = inventory(vec![]);
        assert_eq!(
            edit.request(),
            json!({"action":"remove_worker_link", "host":SOURCE})
        );
        let revoked = json!({"removed":true, "revoked":true});
        assert!(edit.verified(&revoked, &rows).is_err());
        assert_eq!(edit.verified(&revoked, &empty), Ok("Worker link removed."));
        assert_eq!(
            edit.verified(&json!({"removed":true, "revoked":false}), &empty),
            Err("Removed here. Revoke the incoming worker grant on the receiving host.")
        );
    }

    #[test]
    fn linked_hosts_and_saved_grants_use_the_worker_links_projection() {
        let inventory: Inventory = serde_json::from_value(json!({
            "hosts": [{
                "id": "fixture-stable-id",
                "name": "Build machine",
                "origin": "iroh://2222222222222222222222222222222222222222222222222222222222222222"
            }],
            "available": [{"name": "Unlinked host", "origin": "iroh://3333333333333333333333333333333333333333333333333333333333333333"}],
            "incoming": [{
                "id": "fixture-registration",
                "label": "Laptop",
                "login": "fixture@example.test",
                "worker": {
                    "source": SOURCE,
                    "ceiling": "classifier",
                    "may_launch": false,
                    "may_sync_memory": true,
                    "may_accept_moves": true
                }
            }],
            "supports_session_moves": true,
            "mode_policy": "yolo_asks_every_time"
        }))
        .unwrap();

        assert_eq!(inventory.outgoing.len(), 1);
        assert_eq!(inventory.outgoing[0].name, "Build machine");
        assert_eq!(
            inventory.outgoing[0].origin,
            "iroh://2222222222222222222222222222222222222222222222222222222222222222"
        );
        assert_eq!(inventory.incoming.len(), 1);
        assert_eq!(inventory.incoming[0].label, "Laptop");
        let grant = &inventory.incoming[0].worker;
        assert_eq!(grant.ceiling, Level::Classifier);
        assert!(!grant.may_launch);
        assert!(grant.may_sync_memory);
        assert!(grant.may_accept_moves);
        assert!(inventory.supports_session_moves);
        assert_eq!(
            inventory.mode_policy,
            Some(ox_desk_core::host_policy::HostPolicy::YoloAsksEveryTime)
        );
    }

    fn row() -> Value {
        json!({
            "id": "registered-device",
            "label": "Build host",
            "worker": {
                "source": SOURCE,
                "may_launch": false,
                "ceiling": "read",
                "may_sync_memory": false,
                "may_accept_moves": true,
            }
        })
    }

    fn inventory(rows: Vec<Value>) -> Inventory {
        serde_json::from_value(json!({"hosts": [], "incoming": rows})).unwrap()
    }

    #[test]
    fn routine_grant_is_negotiated_separately_from_memory_access() {
        let view: Inventory = serde_json::from_value(json!({
            "hosts": [], "incoming": [row()], "supports_routine_access": true
        }))
        .unwrap();
        assert!(view.supports_routine_access);
        let edit = view.incoming[0].grant_edit(GrantKind::Routines).unwrap();
        assert_eq!(
            edit.request(),
            json!({
                "action": "routine_access", "id": "registered-device",
                "before": edit.before, "enabled": true
            })
        );
        let mut updated = row();
        updated["worker"]["may_manage_routines"] = json!(true);
        assert!(edit.verified(&inventory(vec![updated])));
        assert!(!edit.verified(&view));
    }

    #[test]
    fn the_commands_switch_sends_its_own_request_and_keeps_the_whole_grant() {
        let mut commands = row();
        commands["worker"]["may_run_commands"] = json!(true);
        let view = inventory(vec![commands.clone()]);
        // Every other edit keeps the command grant in `before`, which the
        // host compares whole.
        let launch = view.incoming[0].grant_edit(GrantKind::Launch).unwrap();
        assert_eq!(launch.request()["before"]["may_run_commands"], true);
        let off = view.incoming[0].grant_edit(GrantKind::Commands).unwrap();
        assert_eq!(
            off.request(),
            json!({
                "action": "command_access", "id": "registered-device",
                "before": off.before, "enabled": false
            })
        );
        let mut updated = commands.clone();
        updated["worker"]["may_run_commands"] = json!(false);
        assert!(off.verified(&inventory(vec![updated.clone()])));
        assert!(!off.verified(&view));
        // Off, the field is left out, as a host without commands sends it.
        let on = inventory(vec![updated]).incoming[0]
            .grant_edit(GrantKind::Commands)
            .unwrap();
        assert!(on.request()["before"].get("may_run_commands").is_none());
        assert_eq!(on.request()["enabled"], true);
    }

    #[test]
    fn the_signed_edit_changes_only_memory_sync_at_the_reviewed_registration() {
        for enabled in [true, false] {
            let mut projected = row();
            projected["worker"]["may_sync_memory"] = json!(!enabled);
            let view = inventory(vec![projected]);
            let edit = view.incoming[0].grant_edit(GrantKind::Memory).unwrap();
            assert!(view.matches(&edit));
            let request = edit.request();
            assert_eq!(
                request,
                json!({
                    "action": "edit_worker_link",
                    "id": "registered-device",
                    "before": edit.before,
                    "may_launch": false,
                    "ceiling": "read",
                    "may_sync_memory": enabled,
                }),
            );
            assert!(request.get("may_accept_moves").is_none());
            assert_eq!(request["before"]["may_accept_moves"], true);
            #[cfg(not(any(target_os = "ios", target_os = "android")))]
            {
                // The admin module is host-only. Check the wire contract
                // against its production type where the host tests can use it.
                let before: ox_host_web::admin::WorkerGrant =
                    serde_json::from_value(request["before"].clone()).unwrap();
                assert_eq!(serde_json::to_value(before).unwrap(), request["before"]);
            }
        }
    }

    #[test]
    fn reload_requires_the_same_unique_registration_and_every_reviewed_grant() {
        let row = row();
        let edit = inventory(vec![row.clone()]).incoming[0]
            .grant_edit(GrantKind::Memory)
            .unwrap();
        assert!(!inventory(vec![]).matches(&edit));
        assert!(!inventory(vec![row.clone(), row.clone()]).matches(&edit));
        assert!(!edit.verified(&inventory(vec![row.clone()])));

        let mut updated = row.clone();
        updated["worker"]["may_sync_memory"] = json!(true);
        assert!(edit.verified(&inventory(vec![updated.clone()])));
        assert!(!inventory(vec![updated.clone()]).matches(&edit));

        for (field, value) in [
            ("/id", json!("replacement-device")),
            ("/worker/source", json!(REPLACEMENT)),
            ("/worker/ceiling", json!("yolo")),
            ("/worker/may_launch", json!(true)),
            ("/worker/may_accept_moves", json!(false)),
        ] {
            let mut changed = row.clone();
            *changed.pointer_mut(field).unwrap() = value.clone();
            assert!(!inventory(vec![changed]).matches(&edit), "{field}");

            let mut changed_after = updated.clone();
            *changed_after.pointer_mut(field).unwrap() = value;
            assert!(!edit.verified(&inventory(vec![changed_after])), "{field}");
        }
    }

    #[test]
    fn absent_optional_grants_default_to_disabled_and_missing_lists_fail() {
        let inventory: Inventory = serde_json::from_value(json!({
            "hosts": [],
            "incoming": [{"label": "Old host", "worker": {"may_launch": true, "ceiling": "read"}}]
        }))
        .unwrap();
        assert!(!inventory.supports_session_moves);
        assert!(!inventory.incoming[0].worker.may_sync_memory);
        assert!(!inventory.incoming[0].worker.may_accept_moves);
        assert!(
            inventory.incoming[0]
                .grant_edit(GrantKind::Memory)
                .is_none()
        );
        assert!(serde_json::from_value::<Inventory>(json!({"hosts": []})).is_err());
    }

    #[test]
    fn incoming_launch_ceiling_moves_and_revoke_edits_verify_cleanly() {
        let view = inventory(vec![row()]);
        // Toggle may_launch
        let launch = view.incoming[0].grant_edit(GrantKind::Launch).unwrap();
        assert_eq!(
            launch.request(),
            json!({
                "action": "edit_worker_link",
                "id": "registered-device",
                "before": launch.before,
                "may_launch": true,
                "ceiling": "read",
            })
        );
        let mut after_launch = row();
        after_launch["worker"]["may_launch"] = json!(true);
        assert!(launch.verified(&inventory(vec![after_launch])));

        // Change ceiling to Yolo
        let ceiling = view.incoming[0]
            .grant_edit(GrantKind::Ceiling(Level::Yolo))
            .unwrap();
        assert_eq!(
            ceiling.request(),
            json!({
                "action": "edit_worker_link",
                "id": "registered-device",
                "before": ceiling.before,
                "may_launch": false,
                "ceiling": "yolo",
            })
        );
        let mut after_ceiling = row();
        after_ceiling["worker"]["ceiling"] = json!("yolo");
        assert!(ceiling.verified(&inventory(vec![after_ceiling])));

        // Toggle may_accept_moves
        let moves = view.incoming[0].grant_edit(GrantKind::Moves).unwrap();
        assert_eq!(
            moves.request(),
            json!({
                "action": "edit_worker_link",
                "id": "registered-device",
                "before": moves.before,
                "may_launch": false,
                "ceiling": "read",
                "may_accept_moves": false,
            })
        );
        let mut after_moves = row();
        after_moves["worker"]["may_accept_moves"] = json!(false);
        assert!(moves.verified(&inventory(vec![after_moves])));

        // Revoke incoming link
        let revoke = LinkEdit::RevokeIncoming("registered-device".into());
        assert_eq!(
            revoke.request(),
            json!({"action": "revoke_device", "id": "registered-device"})
        );
        assert_eq!(
            revoke.verified(&json!({"status": "applied"}), &inventory(vec![])),
            Ok("Incoming worker link revoked.")
        );
        assert!(
            revoke
                .verified(&json!({"status": "applied"}), &view)
                .is_err()
        );
    }
}
