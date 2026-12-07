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

fn own(dir: &Path) -> Config {
    match Setting::load(dir).unwrap() {
        Setting::Own(config) => config,
        other => panic!("not an own relay: {other:?}"),
    }
}

#[test]
fn the_setting_is_private_and_never_shows_the_token() {
    let dir = private_dir();
    // Without a setting the host uses the OX relay once admitted.
    assert_eq!(Setting::load(dir.path()).unwrap(), Setting::Ox);
    let unset = status(dir.path());
    assert_eq!(unset.choice, Some(Choice::Ox));
    assert_eq!(unset.url.as_deref(), Some(OX_RELAY));
    assert_eq!(unset.admitted_until, None);
    apply(dir.path(), set(OX_RELAY, "")).unwrap();
    let file = dir.path().join("relay.json");
    let meta = std::fs::metadata(&file).unwrap();
    assert_eq!(meta.mode() & 0o777, 0o600);
    let config = own(dir.path());
    assert_eq!(config.url, OX_RELAY);
    assert_eq!(config.gate, OX_GATE);
    assert!(!format!("{config:?}").contains(TOKEN));

    let shown = status(dir.path());
    assert_eq!(shown.url.as_deref(), Some(OX_RELAY));
    assert_eq!(shown.gate.as_deref(), Some(OX_GATE));
    assert!(!serde_json::to_string(&shown).unwrap().contains(TOKEN));
    assert!(!shown.lines().join("\n").contains(TOKEN));

    assert_eq!(shown.choice, Some(Choice::Own));

    // A file others can read is refused, not used.
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert!(Setting::load(dir.path()).is_err());
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();

    // Off is the public relays, and stays so: no file would mean the OX relay.
    apply(dir.path(), Edit::Off).unwrap();
    assert_eq!(Setting::load(dir.path()).unwrap(), Setting::Public);
    assert!(!std::fs::read_to_string(&file).unwrap().contains(TOKEN));
    apply(dir.path(), Edit::Off).unwrap();
    assert_eq!(status(dir.path()).choice, Some(Choice::Public));
}

#[test]
fn a_choice_is_kept_and_own_needs_a_relay_set_first() {
    let dir = private_dir();
    let file = dir.path().join("relay.json");
    let choose = |choice| apply(dir.path(), Edit::Use { choice });
    choose(Choice::Public).unwrap();
    assert_eq!(Setting::load(dir.path()).unwrap(), Setting::Public);
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&std::fs::read(&file).unwrap()).unwrap(),
        serde_json::json!({"choice": "public"})
    );
    let refused = choose(Choice::Own).unwrap_err();
    assert_eq!(refused.kind(), std::io::ErrorKind::InvalidInput);
    assert!(
        refused.to_string().contains("ox host relay set"),
        "{refused}"
    );
    assert_eq!(Setting::load(dir.path()).unwrap(), Setting::Public);
    choose(Choice::Ox).unwrap();
    assert_eq!(Setting::load(dir.path()).unwrap(), Setting::Ox);

    apply(
        dir.path(),
        set("https://relay.example", "https://gate.example"),
    )
    .unwrap();
    assert_eq!(own(dir.path()).url, "https://relay.example");
    // Choosing the OX relay drops the token; own again needs it again.
    choose(Choice::Own).unwrap();
    assert_eq!(own(dir.path()).gate, "https://gate.example");
    choose(Choice::Ox).unwrap();
    assert!(!std::fs::read_to_string(&file).unwrap().contains(TOKEN));
    assert!(choose(Choice::Own).is_err());
}

#[test]
fn a_setting_from_the_first_relay_release_is_an_own_relay() {
    let dir = private_dir();
    let file = dir.path().join("relay.json");
    // What `ox host relay set` wrote before there was a choice.
    write_private(
        &file,
        &serde_json::json!({"url": OX_RELAY, "gate": OX_GATE, "token": TOKEN}),
    );
    let config = own(dir.path());
    assert_eq!(
        (config.url.as_str(), config.gate.as_str()),
        (OX_RELAY, OX_GATE)
    );
    assert_eq!(status(dir.path()).choice, Some(Choice::Own));
    // A damaged own relay is not used, and asks no gate.
    write_private(
        &file,
        &serde_json::json!({"url": "http://relay.example", "gate": OX_GATE, "token": TOKEN}),
    );
    assert_eq!(Setting::load(dir.path()).unwrap(), Setting::Public);
    write_private(
        &file,
        &serde_json::json!({"choice": "own", "url": OX_RELAY, "gate": OX_GATE, "token": "short"}),
    );
    assert_eq!(Setting::load(dir.path()).unwrap(), Setting::Public);
    // The new format, written back, reads the same.
    apply(dir.path(), set(OX_RELAY, OX_GATE)).unwrap();
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&std::fs::read(&file).unwrap()).unwrap(),
        serde_json::json!({"choice": "own", "url": OX_RELAY, "gate": OX_GATE, "token": TOKEN})
    );
    // Neither format takes fields it does not know.
    write_private(
        &file,
        &serde_json::json!({"url": OX_RELAY, "gate": OX_GATE, "token": TOKEN, "x": 1}),
    );
    assert!(Setting::load(dir.path()).is_err());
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
    let choose = serde_json::to_value(crate::admin::Request::Relay {
        edit: Some(Edit::Use { choice: Choice::Ox }),
    })
    .unwrap();
    assert_eq!(
        choose,
        serde_json::json!({"type": "relay", "edit": {"action": "use", "choice": "ox"}})
    );
    // A host that knows only set and off refuses a choice rather than
    // misreading it.
    #[derive(serde::Deserialize)]
    #[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
    #[allow(dead_code)]
    enum OldEdit {
        Set {
            url: String,
            gate: String,
            token: String,
        },
        Off,
    }
    assert!(serde_json::from_value::<OldEdit>(choose["edit"].clone()).is_err());
    // A reply from a host of the previous release has no relay status.
    let old: crate::admin::Reply = serde_json::from_value(
        serde_json::json!({"enabled": false, "devices": [], "pairing": null}),
    )
    .unwrap();
    assert!(old.relay.is_none());
}

#[test]
fn without_a_home_the_host_keeps_irohs_public_relays() {
    assert!(matches!(relay_mode(None), iroh::RelayMode::Default));
    assert_eq!(
        relay_mode(None).relay_map(),
        iroh::defaults::prod::default_relay_map()
    );
    // The public relays never have a home of their own, and the OX relay
    // only once the gate admits this host.
    assert_eq!(home(&Setting::Public), None);
    assert_eq!(home(&Setting::Ox), None);
}

#[test]
fn an_own_relay_is_always_home_and_the_ox_relay_once_admitted() {
    let config = Config::new("https://relay.example", Some("https://gate.example"), TOKEN).unwrap();
    assert_eq!(
        home(&Setting::Own(config.clone())),
        Some(config.relay_url())
    );
    let _guard = STATUS_TEST.lock().unwrap();
    let now = crate::state::now();
    let set_status = |status: Status| *STATUS.lock().unwrap() = status;
    let admitted = |until: i64, source: Source| Status {
        choice: Some(Choice::Ox),
        admitted_until: Some(until),
        source: Some(source),
        ..Default::default()
    };
    let ox: iroh::RelayUrl = OX_RELAY.parse().unwrap();
    // Any source admits, also a pairing, while the admission lasts.
    for source in [
        Source::Phone,
        Source::Operator,
        Source::Endpoint,
        Source::Pairing,
    ] {
        set_status(admitted(now + 3600, source));
        assert_eq!(home(&Setting::Ox), Some(ox.clone()), "{source:?}");
    }
    // Not within two minutes of its end, not after it, and not an admission
    // left over from another choice.
    set_status(admitted(now + 60, Source::Phone));
    assert_eq!(home(&Setting::Ox), None);
    set_status(admitted(now - 1, Source::Phone));
    assert_eq!(home(&Setting::Ox), None);
    set_status(Status {
        choice: Some(Choice::Own),
        ..admitted(now + 3600, Source::Operator)
    });
    assert_eq!(home(&Setting::Ox), None);
    set_status(Status::default());
}

/// Tests that set the process-wide status take turns.
static STATUS_TEST: Mutex<()> = Mutex::new(());

#[test]
fn a_relay_home_has_the_public_relays_as_its_fallback() {
    let config = Config::new(OX_RELAY, None, TOKEN).unwrap();
    let iroh::RelayMode::Custom(map) = relay_mode(Some(&config.relay_url())) else {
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
fn a_custom_gate_must_fit_the_published_address_record() {
    let label = "a".repeat(60);
    let prefix = format!("https://{label}.{label}.{label}.");
    let available = iroh::address_lookup::UserData::MAX_LENGTH
        - crate::iroh_link::GATE_PREFIX.len()
        - prefix.len();
    let gate = format!("{prefix}{}", "b".repeat(available));
    assert!(Config::new(OX_RELAY, Some(&gate), TOKEN).is_ok());
    assert!(Config::new(OX_RELAY, Some(&(gate + "b")), TOKEN).is_err());
}

#[test]
fn the_address_record_names_the_gate_for_devices_that_pair() {
    // The OX relay's gate is named also before the host is admitted, so a
    // device that pairs admits itself and can follow the host there.
    let key = iroh::SecretKey::from_bytes(&[1; 32]);
    for (setting, gate) in [
        (Setting::Ox, OX_GATE),
        (
            Setting::Own(Config::new(OX_RELAY, None, TOKEN).unwrap()),
            OX_GATE,
        ),
        (
            Setting::Own(
                Config::new(
                    "https://relay.example",
                    Some("https://gate.example:8443"),
                    TOKEN,
                )
                .unwrap(),
            ),
            "https://gate.example:8443",
        ),
    ] {
        let info = iroh::endpoint_info::EndpointInfo::new(key.public())
            .with_user_data(setting.user_data());
        let packet = info.to_pkarr_signed_packet(&key, 60).unwrap();
        let received =
            iroh::endpoint_info::EndpointInfo::from_pkarr_signed_packet(&packet).unwrap();
        assert_eq!(
            received
                .user_data()
                .and_then(|data| crate::iroh_link::gate_from_user_data(data.as_ref()))
                .as_deref(),
            Some(gate)
        );
        assert!(!info.to_txt_strings().join(" ").contains(TOKEN));
    }
    assert_eq!(Setting::Public.user_data(), None);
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
        &serde_json::json!({
            "inactive_expiry_secs": crate::state::INACTIVE,
            "devices": {
                "phone": device("phone", now, Some(&phone)),
                // Unused for longer than the configured expiry: forgotten, not vouched for.
                "old": device("old", now - 31 * 24 * 3600, Some(&quiet)),
                // Paired by an older release: no key known yet.
                "older": device("older", now, None),
            }
        }),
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
        terminals: Default::default(),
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
        ..Default::default()
    };
    // A host of the first relay release names no choice: its relay is its own.
    assert_eq!(status.chosen(), Choice::Own);
    assert_eq!(
        status.lines(),
        [
            "Relay: https://relay-hel1.oxstack.eu (unreachable; also using iroh's public relays)",
            "Gate: https://gate.oxstack.eu",
            "Admitted until: 2027-02-14 08:00 UTC",
            "Last vouch: 2027-01-15 08:00 UTC for 4 endpoint keys",
            "Gate failed: the gate answered 401 Unauthorized unauthorized",
        ]
    );
    let ox = Status {
        choice: Some(Choice::Ox),
        url: Some(OX_RELAY.into()),
        gate: Some(OX_GATE.into()),
        ..Default::default()
    };
    assert_eq!(
        ox.lines(),
        [
            "Relay: OX relay in Helsinki (https://relay-hel1.oxstack.eu) once admitted; iroh's public relays until then",
            "Gate: https://gate.oxstack.eu",
            "Admitted: not yet; open OX on your iPhone, or link this host from an admitted one",
            "Last vouch: not yet",
        ]
    );
    let admitted = Status {
        admitted_until: Some(1_802_592_000),
        source: Some(Source::Phone),
        last_vouch: Some(1_800_000_000),
        vouched: 3,
        ..ox.clone()
    };
    assert_eq!(
        admitted.lines()[..3],
        [
            "Relay: OX relay in Helsinki (https://relay-hel1.oxstack.eu)",
            "Gate: https://gate.oxstack.eu",
            "Admitted until: 2027-02-14 08:00 UTC by your phone",
        ]
    );
    let public = Status {
        choice: Some(Choice::Public),
        ..Default::default()
    };
    assert_eq!(public.lines(), ["Relay: iroh's public relays"]);
}

#[test]
fn settings_say_in_one_line_what_the_relay_does() {
    let now = 1_800_000_000;
    let ox = Status {
        choice: Some(Choice::Ox),
        url: Some(OX_RELAY.into()),
        gate: Some(OX_GATE.into()),
        ..Default::default()
    };
    assert_eq!(
        ox.summary(now),
        "Not admitted yet — open OX on your iPhone. Using public relays until then."
    );
    let by = |source| Status {
        admitted_until: Some(1_802_592_000),
        source: Some(source),
        ..ox.clone()
    };
    assert_eq!(
        by(Source::Phone).summary(now),
        "Admitted until 2027-02-14 by your phone"
    );
    assert_eq!(
        by(Source::Endpoint).summary(now),
        "Admitted until 2027-02-14 by another OX host"
    );
    assert_eq!(by(Source::Other).summary(now), "Admitted until 2027-02-14");
    // An admission that has ended is none.
    assert_eq!(by(Source::Phone).summary(1_802_592_000), ox.summary(now));
    assert_eq!(
        Status {
            fallback: true,
            ..by(Source::Phone)
        }
        .summary(now),
        "Admitted until 2027-02-14 by your phone. The relay is unreachable, so the public relays are used too."
    );
    assert_eq!(
        Status {
            choice: Some(Choice::Public),
            ..Default::default()
        }
        .summary(now),
        "Using public relays"
    );
    let own = Status {
        choice: Some(Choice::Own),
        url: Some("https://relay.example".into()),
        admitted_until: Some(1_802_592_000),
        source: Some(Source::Operator),
        ..Default::default()
    };
    assert_eq!(
        own.summary(now),
        "https://relay.example: Admitted until 2027-02-14 by the relay operator"
    );
}

#[test]
fn a_status_from_another_release_reads_with_defaults_and_ignores_new_fields() {
    // The first relay release: no choice and no source.
    let old: Status = serde_json::from_value(serde_json::json!({
        "url": OX_RELAY, "gate": OX_GATE, "admitted_until": 1_802_592_000_i64, "vouched": 2
    }))
    .unwrap();
    assert_eq!(old.chosen(), Choice::Own);
    assert_eq!(old.source, None);
    // A later release may add fields and sources.
    let newer: Status = serde_json::from_value(serde_json::json!({
        "choice": "ox", "source": "satellite", "future": true
    }))
    .unwrap();
    assert_eq!(newer.chosen(), Choice::Ox);
    assert_eq!(newer.source, Some(Source::Other));
    // What a host writes reads back the same.
    let full = Status {
        choice: Some(Choice::Ox),
        url: Some(OX_RELAY.into()),
        gate: Some(OX_GATE.into()),
        admitted_until: Some(1_802_592_000),
        source: Some(Source::Endpoint),
        ..Default::default()
    };
    let text = serde_json::to_value(&full).unwrap();
    assert_eq!(text["choice"], "ox");
    assert_eq!(text["source"], "endpoint");
    assert_eq!(serde_json::from_value::<Status>(text).unwrap(), full);
}

#[test]
fn an_endpoint_vouch_is_signed_by_the_host_key_as_the_gate_reads_it() {
    use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD as B64};
    let key = iroh::SecretKey::from_bytes(&[5; 32]);
    let id = key.public().to_string();
    let ids: Vec<String> = (0..70).map(|n| format!("{n:064x}")).collect();
    let bodies = endpoint_vouch_bodies(&key, 1_800_000_000_000, &ids);
    assert_eq!(bodies.len(), 2);
    for (body, chunk) in bodies.iter().zip(ids.chunks(64)) {
        // serde_json keeps insertion order when another crate in the build
        // enables `preserve_order`, so compare the names, not their order.
        let mut fields: Vec<_> = body
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        fields.sort_unstable();
        assert_eq!(
            fields,
            ["endpointId", "endpointIds", "issuedAt", "signature"]
        );
        assert_eq!(body["endpointId"], id.as_str());
        assert_eq!(body["issuedAt"], 1_800_000_000_000_i64);
        assert_eq!(body["endpointIds"], serde_json::json!(chunk));
        let signature: [u8; 64] = B64
            .decode(body["signature"].as_str().unwrap())
            .unwrap()
            .try_into()
            .unwrap();
        let message = format!(
            "ox-relay-gate/endpoint-vouch/1\n{id}\n1800000000000\n{}",
            chunk.join(",")
        );
        key.public()
            .verify(message.as_bytes(), &iroh::Signature::from_bytes(&signature))
            .unwrap();
    }
    let status = status_request(&key, 1_800_000_000_000);
    assert_eq!(
        status.as_object().unwrap().keys().collect::<Vec<_>>(),
        ["endpointId", "issuedAt", "signature"]
    );
    let signature: [u8; 64] = B64
        .decode(status["signature"].as_str().unwrap())
        .unwrap()
        .try_into()
        .unwrap();
    key.public()
        .verify(
            format!("ox-relay-gate/status/1\n{id}\n1800000000000").as_bytes(),
            &iroh::Signature::from_bytes(&signature),
        )
        .unwrap();
}

#[test]
fn the_gates_status_answer_is_read_in_seconds_with_its_source() {
    use serde_json::json;
    assert_eq!(
        parse_status(
            &json!({"status": "admitted", "admittedUntil": 1_802_592_000_123_i64, "source": "phone"})
        ),
        Some(Some((1_802_592_000, Source::Phone)))
    );
    assert_eq!(
        parse_status(
            &json!({"status": "admitted", "admittedUntil": 1_802_592_000_000_i64, "source": "endpoint", "more": 1})
        ),
        Some(Some((1_802_592_000, Source::Endpoint)))
    );
    assert_eq!(
        parse_status(&json!({"status": "admitted", "admittedUntil": 1_802_592_000_000_i64})),
        Some(Some((1_802_592_000, Source::Other)))
    );
    assert_eq!(
        parse_status(&json!({"status": "not_admitted", "admittedUntil": null})),
        Some(None)
    );
    assert_eq!(parse_status(&json!({"status": "admitted"})), None);
    assert_eq!(parse_status(&json!({"admittedUntil": "soon"})), None);
}

#[test]
fn a_host_that_cannot_vouch_sleeps_until_its_next_admission_check() {
    use std::time::{Duration, Instant};
    let now = Instant::now();
    let stale_vouch = now - Duration::from_secs(60);
    let check = now + Duration::from_secs(15 * 60);
    // Not admitted, pairing-only or no peers yet: the old vouch deadline must
    // not wake the watcher in a loop.
    assert_eq!(super::next_wake(false, stale_vouch, check), check);
    // Able to vouch: the sooner of the two.
    assert_eq!(super::next_wake(true, stale_vouch, check), stale_vouch);
    let later_vouch = now + Duration::from_secs(12 * 60 * 60);
    assert_eq!(super::next_wake(true, later_vouch, check), check);
}

#[test]
fn a_renewed_admission_is_passed_on_before_the_peers_lapse() {
    // Never vouched yet, or not admitted now: nothing to renew.
    assert!(!super::renewed(None, Some(2_000)));
    assert!(!super::renewed(Some(1_000), None));
    // The phone renewed this host past what its peers were given.
    assert!(super::renewed(Some(1_000), Some(2_000)));
    // Unchanged or shorter: the 12-hour vouch is soon enough.
    assert!(!super::renewed(Some(2_000), Some(2_000)));
    assert!(!super::renewed(Some(2_000), Some(1_500)));
}
