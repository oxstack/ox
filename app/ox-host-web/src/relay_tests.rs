use super::*;
use crate::server::App;
use std::{
    os::unix::fs::{MetadataExt as _, PermissionsExt as _},
    path::Path,
    sync::{Arc, Mutex},
};

const TOKEN: &str = "operator-token-for-tests";

fn private_dir() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    dir
}

fn set(url: &str, gate: &str) -> Edit {
    Edit::Set {
        url: url.into(),
        gate: gate.into(),
        token: TOKEN.into(),
    }
}

#[test]
fn only_the_ox_relay_has_a_default_gate() {
    assert_eq!(default_gate("https://relay-hel1.oxstack.eu"), Some(OX_GATE));
    assert_eq!(
        default_gate("https://relay-hel1.oxstack.eu/"),
        Some(OX_GATE)
    );
    assert_eq!(default_gate("https://relay.example"), None);
    let ox = Config::new(OX_RELAY, None, TOKEN).unwrap();
    assert_eq!((ox.url.as_str(), ox.gate.as_str()), (OX_RELAY, OX_GATE));
    let named = Config::new(
        "https://relay.example/",
        Some("https://gate.example"),
        TOKEN,
    )
    .unwrap();
    assert_eq!(
        (named.url.as_str(), named.gate.as_str()),
        ("https://relay.example", "https://gate.example")
    );
    let missing = Config::new("https://relay.example", None, TOKEN).unwrap_err();
    assert!(missing.to_string().contains("--gate"), "{missing}");
}

#[test]
fn a_relay_setting_is_https_origins_and_a_plain_token() {
    for (url, gate, token) in [
        ("http://relay.example", "https://gate.example", TOKEN),
        ("https://relay.example/path", "https://gate.example", TOKEN),
        ("https://192.0.2.1", "https://gate.example", TOKEN),
        ("https://user@relay.example", "https://gate.example", TOKEN),
        ("https://relay.example", "https://gate.example/v1", TOKEN),
        ("https://relay.example", "https://gate.example?x=1", TOKEN),
        ("https://relay.example", "https://gate.example", "short"),
        (
            "https://relay.example",
            "https://gate.example",
            "with a space in it",
        ),
    ] {
        let refused = Config::new(url, Some(gate), token).unwrap_err();
        assert_eq!(
            refused.kind(),
            std::io::ErrorKind::InvalidInput,
            "{url} {gate}"
        );
        assert!(!refused.to_string().contains(token), "{refused}");
    }
}

#[test]
fn the_setting_is_private_and_never_shows_the_token() {
    let dir = private_dir();
    assert!(Config::load(dir.path()).unwrap().is_none());
    assert_eq!(status(dir.path()), Status::default());
    apply(dir.path(), set(OX_RELAY, "")).unwrap();
    let file = dir.path().join("relay.json");
    let meta = std::fs::metadata(&file).unwrap();
    assert_eq!(meta.mode() & 0o777, 0o600);
    let config = Config::load(dir.path()).unwrap().unwrap();
    assert_eq!(config.url, OX_RELAY);
    assert_eq!(config.gate, OX_GATE);
    assert!(!format!("{config:?}").contains(TOKEN));

    let shown = status(dir.path());
    assert_eq!(shown.url.as_deref(), Some(OX_RELAY));
    assert_eq!(shown.gate.as_deref(), Some(OX_GATE));
    assert!(!serde_json::to_string(&shown).unwrap().contains(TOKEN));
    assert!(!shown.lines().join("\n").contains(TOKEN));

    // A file others can read is refused, not used.
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert!(Config::load(dir.path()).is_err());
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();

    apply(dir.path(), Edit::Off).unwrap();
    assert!(!file.exists());
    assert!(Config::load(dir.path()).unwrap().is_none());
    apply(dir.path(), Edit::Off).unwrap();
}

#[test]
fn the_setting_travels_to_the_host_and_its_status_back() {
    let sent = serde_json::to_value(crate::admin::Request::Relay {
        edit: Some(set(OX_RELAY, OX_GATE)),
    })
    .unwrap();
    assert_eq!(
        sent,
        serde_json::json!({"type": "relay", "edit": {
            "action": "set", "url": OX_RELAY, "gate": OX_GATE, "token": TOKEN
        }})
    );
    let read: crate::admin::Request = serde_json::from_value(sent).unwrap();
    assert!(matches!(
        read,
        crate::admin::Request::Relay {
            edit: Some(Edit::Set { .. })
        }
    ));
    let off = serde_json::json!({"type": "relay", "edit": {"action": "off"}});
    assert!(matches!(
        serde_json::from_value(off).unwrap(),
        crate::admin::Request::Relay {
            edit: Some(Edit::Off)
        }
    ));
    // A reply from a host of the previous release has no relay status.
    let old: crate::admin::Reply = serde_json::from_value(
        serde_json::json!({"enabled": false, "devices": [], "pairing": null}),
    )
    .unwrap();
    assert!(old.relay.is_none());
}

#[test]
fn without_a_setting_the_host_keeps_irohs_public_relays() {
    assert!(matches!(relay_mode(None), iroh::RelayMode::Default));
    assert_eq!(
        relay_mode(None).relay_map(),
        iroh::defaults::prod::default_relay_map()
    );
}

#[test]
fn with_a_setting_the_relay_is_home_and_the_public_relays_are_the_fallback() {
    let config = Config::new(OX_RELAY, None, TOKEN).unwrap();
    let iroh::RelayMode::Custom(map) = relay_mode(Some(&config)) else {
        panic!("a custom relay map");
    };
    let own: iroh::RelayUrl = "https://relay-hel1.oxstack.eu".parse().unwrap();
    assert_eq!(map.urls::<Vec<_>>(), vec![own.clone()]);
    let fallback = fallback_relays();
    assert!(!fallback.is_empty());
    assert!(!fallback.contains(&own));
    assert_eq!(fallback, iroh::defaults::prod::default_relay_map());
    // Both together is what the listener holds while the relay is unreachable.
    map.extend(&fallback);
    assert!(map.contains(&own));
    assert_eq!(map.len(), fallback.len() + 1);
}

#[test]
fn the_address_record_names_the_gate_for_devices_that_pair() {
    let config = Config::new(OX_RELAY, None, TOKEN).unwrap();
    let data = config.user_data().unwrap();
    assert_eq!(data.as_ref(), "ox-gate=https://gate.oxstack.eu");
    assert_eq!(
        crate::iroh_link::gate_from_user_data(data.as_ref()).as_deref(),
        Some(OX_GATE)
    );
    assert!(!data.as_ref().contains(TOKEN));
}

#[test]
fn a_vouch_takes_each_valid_id_once_and_at_most_64_per_request() {
    let a = "a".repeat(64);
    let b = "b".repeat(64);
    assert_eq!(
        vouch_ids([b.clone(), a.clone(), b.clone(), "A".repeat(64), "ab".into()]),
        vec![a.clone(), b.clone()]
    );
    let many: Vec<String> = (0..130).map(|n| format!("{n:064x}")).collect();
    let bodies = vouch_bodies(&many);
    assert_eq!(bodies.len(), 3);
    assert_eq!(bodies[0]["endpointIds"].as_array().unwrap().len(), 64);
    assert_eq!(bodies[2]["endpointIds"].as_array().unwrap().len(), 2);
    assert_eq!(
        bodies[0].as_object().unwrap().keys().collect::<Vec<_>>(),
        ["endpointIds"]
    );
}

fn write_private(path: &Path, value: &serde_json::Value) {
    std::fs::write(path, serde_json::to_vec(value).unwrap()).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).unwrap();
}

#[test]
fn a_vouch_names_the_host_its_devices_and_its_linked_hosts() {
    let dir = private_dir();
    let phone = "1".repeat(64);
    let quiet = "2".repeat(64);
    let worker = "3".repeat(64);
    let now = crate::state::now();
    let device = |id: &str, last_used: i64, endpoint: Option<&str>| {
        let mut row = serde_json::json!({
            "device": {"class": "phone", "id": id, "label": id, "login": "ox-iroh", "last_used": last_used},
            "token_hash": format!("hash-{id}"),
            "key": "key",
        });
        if let Some(endpoint) = endpoint {
            row["endpoint"] = endpoint.into();
        }
        row
    };
    write_private(
        &dir.path().join("remote.json"),
        &serde_json::json!({"devices": {
            "phone": device("phone", now, Some(&phone)),
            // Unused for longer than a pairing lasts: forgotten, not vouched for.
            "old": device("old", now - 31 * 24 * 3600, Some(&quiet)),
            // Paired by an older release: no key known yet.
            "older": device("older", now, None),
        }}),
    );
    write_private(
        &dir.path().join("worker-links.json"),
        &serde_json::json!([{
            "id": "00000000-0000-4000-8000-000000000001",
            "name": "Studio",
            "origin": format!("iroh://{worker}"),
            "key_id": "00000000000000000000000000000001",
            "storage": "Keychain",
        }]),
    );
    let state = crate::state::State::load(dir.path()).unwrap();
    let host = iroh::SecretKey::from_bytes(&state.iroh_key().unwrap())
        .public()
        .to_string();
    let app = App {
        jobs: None,
        moves: None,
        state: Arc::new(Mutex::new(state)),
        host: Arc::new(dir.path().join("host.sock")),
        slots: Arc::new(tokio::sync::Semaphore::new(1)),
        inventory: Default::default(),
        discovered: Default::default(),
        push_relay: None,
    };
    let ids = known_ids(&app);
    let client = iroh::SecretKey::from_bytes(
        &crate::iroh_link::load_or_create_key(&client_key_path(dir.path())).unwrap(),
    )
    .public()
    .to_string();
    let mut expected = vec![host, client, phone.clone(), worker];
    expected.sort();
    assert_eq!(ids, expected);
    assert!(!ids.contains(&quiet));
    assert_eq!(
        vouch_bodies(&ids),
        vec![serde_json::json!({"endpointIds": ids})]
    );
    // The same keys on the next round: nothing new to vouch for.
    assert_eq!(known_ids(&app), ids);
}

#[test]
fn the_status_reads_as_lines() {
    assert_eq!(Status::default().lines(), ["Relay: iroh's public relays"]);
    let status = Status {
        url: Some(OX_RELAY.into()),
        gate: Some(OX_GATE.into()),
        fallback: true,
        last_vouch: Some(1_800_000_000),
        admitted_until: Some(1_802_592_000),
        vouched: 4,
        error: Some("the gate answered 401 Unauthorized unauthorized".into()),
    };
    assert_eq!(
        status.lines(),
        [
            "Relay: https://relay-hel1.oxstack.eu (unreachable; also using iroh's public relays)",
            "Gate: https://gate.oxstack.eu",
            "Last vouch: 2027-01-15 08:00 UTC for 4 endpoint keys",
            "Admitted until: 2027-02-14 08:00 UTC",
            "Vouch failed: the gate answered 401 Unauthorized unauthorized",
        ]
    );
}
