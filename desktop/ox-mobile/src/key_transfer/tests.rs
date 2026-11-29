//! The screen's request and projection must match the host's settings
//! actions exactly. These literals are the shapes `key_transfer.rs` in
//! `ox-host-web` writes and `settings.js` reads.
use super::*;
use serde_json::json;

#[test]
fn the_screen_sends_only_the_two_read_only_actions() {
    assert_eq!(
        serde_json::to_value(Request::KeyDestinations).unwrap(),
        json!({"action": "key_destinations"})
    );
    assert_eq!(
        serde_json::to_value(Request::ReviewKeyTransfer {
            host: "host-1".into(),
        })
        .unwrap(),
        json!({"action": "review_key_transfer", "host": "host-1"})
    );
}

#[test]
fn destinations_show_the_origin_and_drop_credentials() {
    // `KeyAction::KeyDestinations` writes `id`, `name` and `origin` for each
    // host. The extra fields stand in for anything a later host may add.
    let reply = json!({
        "hosts": [{
            "id": "host-1",
            "name": "Studio",
            "origin": "https://studio.example.ts.net",
            "credentials": "never",
        }],
        "unexpected": true,
    });
    let destinations: Destinations = serde_json::from_value(reply).unwrap();
    assert_eq!(destinations.hosts.len(), 1);
    assert_eq!(destinations.hosts[0].id, "host-1");
    assert_eq!(
        destinations.hosts[0].label(),
        "Studio · https://studio.example.ts.net"
    );
    assert_eq!(
        serde_json::to_value(&destinations.hosts[0]).unwrap(),
        json!({"id": "host-1", "name": "Studio", "origin": "https://studio.example.ts.net"})
    );
}

#[test]
fn the_review_projection_matches_the_hosts_metadata_reply() {
    // `KeyAction::ReviewKeyTransfer` writes the destination, pairing id, rows
    // and both key revisions. A key value is added here only to prove the
    // projection drops fields it does not name.
    let reply = json!({
        "host": {
            "id": "host-1",
            "name": "Studio",
            "origin": "https://studio.example.ts.net",
        },
        "pairing": "pairing-7",
        "rows": [
            {
                "key": {"name": "anthropic", "scope": "https://api.anthropic.com/"},
                "status": "Add key",
                "selected": true,
                "available": true,
            },
            {
                "key": {"name": "brave", "scope": "https://api.search.brave.com/"},
                "status": "This name belongs to another endpoint on the host",
                "selected": false,
                "available": false,
            },
        ],
        "source": "revision-source",
        "target": "revision-target",
        "value": "sk-never-shown",
    });
    let review: Review = serde_json::from_value(reply).unwrap();
    assert_eq!(review.rows.len(), 2);
    assert_eq!(review.rows[0].label(), "anthropic");
    assert_eq!(review.rows[1].label(), "Brave Search · brave");
    assert!(review.rows[0].available);
    assert!(!review.rows[1].available);

    let projected = serde_json::to_value(&review).unwrap();
    assert_eq!(
        projected,
        json!({"rows": [
            {
                "key": {"name": "anthropic", "scope": "https://api.anthropic.com/"},
                "status": "Add key",
                "available": true,
            },
            {
                "key": {"name": "brave", "scope": "https://api.search.brave.com/"},
                "status": "This name belongs to another endpoint on the host",
                "available": false,
            },
        ]})
    );
    let text = projected.to_string();
    for hidden in [
        "host-1",
        "Studio",
        "studio.example.ts.net",
        "pairing-7",
        "revision-source",
        "revision-target",
        "sk-never-shown",
        "selected",
    ] {
        assert!(
            !text.contains(hidden),
            "{hidden} leaked into the projection"
        );
    }
}

#[test]
fn a_reply_without_rows_is_not_a_review() {
    // The client turns `{"error": ...}` into an error before this point; an
    // unrelated successful body must not be mistaken for an empty review.
    assert!(serde_json::from_value::<Review>(json!({"host": {}})).is_err());
    assert!(serde_json::from_value::<Destinations>(json!({"status": "ok"})).is_err());
}
