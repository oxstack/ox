//! Worker link fields returned for a signed settings request. The host scopes
//! incoming registrations to the phone's login.
use ox_desk_core::modes::Level;
use serde::Deserialize;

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
}

#[derive(Deserialize)]
struct Outgoing {
    name: String,
    origin: String,
}

#[derive(Deserialize)]
struct Incoming {
    label: String,
    worker: Grant,
}

#[derive(Deserialize)]
struct Grant {
    may_launch: bool,
    ceiling: Level,
    #[serde(default)]
    may_sync_memory: bool,
    #[serde(default)]
    may_accept_moves: bool,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn linked_hosts_and_saved_grants_use_the_worker_links_projection() {
        let inventory: Inventory = serde_json::from_value(json!({
            "hosts": [{
                "id": "fixture-stable-id",
                "name": "Build machine",
                "origin": "https://build.fixture.ts.net"
            }],
            "available": [{"name": "Unlinked host", "origin": "https://unused.fixture.ts.net"}],
            "incoming": [{
                "id": "fixture-registration",
                "label": "Laptop",
                "login": "fixture@example.test",
                "worker": {
                    "source": "fixture-source",
                    "ceiling": "classifier",
                    "may_launch": false,
                    "may_sync_memory": true,
                    "may_accept_moves": true
                }
            }],
            "supports_session_moves": true
        }))
        .unwrap();

        assert_eq!(inventory.outgoing.len(), 1);
        assert_eq!(inventory.outgoing[0].name, "Build machine");
        assert_eq!(inventory.outgoing[0].origin, "https://build.fixture.ts.net");
        assert_eq!(inventory.incoming.len(), 1);
        assert_eq!(inventory.incoming[0].label, "Laptop");
        let grant = &inventory.incoming[0].worker;
        assert_eq!(grant.ceiling, Level::Classifier);
        assert!(!grant.may_launch);
        assert!(grant.may_sync_memory);
        assert!(grant.may_accept_moves);
        assert!(inventory.supports_session_moves);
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
        assert!(serde_json::from_value::<Inventory>(json!({"hosts": []})).is_err());
    }
}
