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
    mode_policy: Option<ox_desk_core::host_policy::HostPolicy>,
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
}

impl LinkEdit {
    fn from_clipboard(text: String) -> Result<Self, &'static str> {
        let text = Secret::from(text);
        let address = text.expose().trim();
        let invite = Invitation::parse(address, "")
            .map_err(|_| "Copy a full worker invitation from the receiving host and try again.")?;
        if invite.target().is_some() {
            return Err(
                "Copy a worker invitation from the receiving host, without a conversation.",
            );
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
                    return Ok("Worker host linked.");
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
}

/// Exact incoming registration and the full receiver-side grant the user saw.
#[derive(Clone, PartialEq, Eq)]
struct MemoryEdit {
    id: String,
    before: Grant,
}

impl Incoming {
    fn memory_edit(&self) -> Option<MemoryEdit> {
        let id = self.id.as_ref().filter(|id| !id.trim().is_empty())?;
        let source = self.worker.source.as_ref()?;
        uuid::Uuid::parse_str(source).ok()?;
        Some(MemoryEdit {
            id: id.clone(),
            before: self.worker.clone(),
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

    fn matches(&self, binding: &MemoryEdit) -> bool {
        let mut registered = self
            .incoming
            .iter()
            .filter(|row| row.id.as_deref() == Some(binding.id.as_str()));
        registered.next().and_then(Incoming::memory_edit).as_ref() == Some(binding)
            && registered.next().is_none()
    }
}

impl MemoryEdit {
    fn enabled(&self) -> bool {
        !self.before.may_sync_memory
    }

    fn request(&self) -> Value {
        // Required by the existing edit action. Copy both from the value the
        // host will compare, and omit the optional session-move change.
        json!({
            "action": "edit_worker_link",
            "id": self.id,
            "before": self.before,
            "may_launch": self.before.may_launch,
            "ceiling": self.before.ceiling,
            "may_sync_memory": self.enabled(),
        })
    }

    fn verified(&self, inventory: &Inventory) -> bool {
        let mut applied = self.clone();
        applied.before.may_sync_memory = self.enabled();
        inventory.matches(&applied)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const SOURCE: &str = "673a874d-a552-4db0-83d2-ec67e1e1ce4a";
    const REPLACEMENT: &str = "d9852581-0de3-4116-82b2-e24b0109eb34";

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
        assert_eq!(edit.verified(&row, &view), Ok("Worker host linked."));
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
    fn the_signed_edit_changes_only_memory_sync_at_the_reviewed_registration() {
        for enabled in [true, false] {
            let mut projected = row();
            projected["worker"]["may_sync_memory"] = json!(!enabled);
            let view = inventory(vec![projected]);
            let edit = view.incoming[0].memory_edit().unwrap();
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
            .memory_edit()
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
        assert!(inventory.incoming[0].memory_edit().is_none());
        assert!(serde_json::from_value::<Inventory>(json!({"hosts": []})).is_err());
    }
}
