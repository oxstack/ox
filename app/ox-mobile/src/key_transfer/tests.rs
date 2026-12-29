//! The screen's request and projection must match the host's settings
//! actions exactly. These literals are the shapes used by `ox-host-web`.
use super::*;
use serde_json::json;

#[test]
fn pairs_from_the_full_destination_invitation() {
    let origin = format!("iroh://{}", "a".repeat(64));
    let link = format!("{origin}/#pair={}", "b".repeat(43));
    let request = PairDestination::from_clipboard(format!(" {link}\n")).unwrap();
    assert_eq!(
        serde_json::to_value(request).unwrap(),
        json!({"action":"pair_key_destination", "address":link, "code":""})
    );
}

#[test]
fn destination_pairing_requires_a_host_invitation() {
    let host = "iroh://bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    let scoped = format!(
        "{host}/#pair={}&thread=session~{}",
        "b".repeat(43),
        "A".repeat(43)
    );
    assert_eq!(
        PairDestination::from_clipboard(scoped).err(),
        Some("Copy a host invitation link from the destination, without a conversation.")
    );
    assert!(PairDestination::from_clipboard(host.into()).is_err());
    assert!(
        PairDestination::from_clipboard("https://example.com/#pair=ABCD1234EFGH".into()).is_err()
    );
}

fn review_reply() -> serde_json::Value {
    // `KeyAction::ReviewKeyTransfer` writes the destination, pairing id, rows
    // and both key revisions. A key value is added here only to prove the
    // projection drops fields it does not name.
    json!({
        "host": {
            "id": "host-1",
            "name": "Studio",
            "origin": "iroh://bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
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
            {
                "key": {"name": "openai", "scope": "https://api.openai.com/"},
                "status": "Replace key for https://api.openai.com/",
                "selected": false,
                "available": true,
            },
        ],
        "source": "revision-source",
        "target": "revision-target",
        "value": "sk-never-shown",
    })
}

fn selection(name: &str, scope: &str) -> Selection {
    Selection {
        name: name.into(),
        scope: scope.into(),
    }
}

#[test]
fn the_screen_sends_only_the_review_and_explicit_send_actions() {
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
    // `KeyAction::SendKeyTransfer` names exactly these fields. The selection
    // carries names and scopes from the review, never a key value.
    assert_eq!(
        serde_json::to_value(Request::SendKeyTransfer {
            host: "host-1".into(),
            pairing: "pairing-7".into(),
            source: "revision-source".into(),
            target: "revision-target".into(),
            selected: vec![selection("anthropic", "https://api.anthropic.com/")],
        })
        .unwrap(),
        json!({
            "action": "send_key_transfer",
            "host": "host-1",
            "pairing": "pairing-7",
            "source": "revision-source",
            "target": "revision-target",
            "selected": [{
                "name": "anthropic",
                "scope": "https://api.anthropic.com/",
            }],
        })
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
            "origin": "iroh://bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
            "credentials": "never",
        }],
        "unexpected": true,
    });
    let destinations: Destinations = serde_json::from_value(reply).unwrap();
    assert_eq!(destinations.hosts.len(), 1);
    assert_eq!(destinations.hosts[0].id, "host-1");
    assert_eq!(
        destinations.hosts[0].label(),
        "Studio · iroh://bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"
    );
    assert_eq!(
        serde_json::to_value(&destinations.hosts[0]).unwrap(),
        json!({"id": "host-1", "name": "Studio", "origin": "iroh://bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"})
    );
}

#[test]
fn the_review_keeps_the_exact_revisions_and_no_secret() {
    let review: Review = serde_json::from_value(review_reply()).unwrap();
    assert_eq!(review.host.id, "host-1");
    assert_eq!(review.pairing, "pairing-7");
    assert_eq!(review.source, "revision-source");
    assert_eq!(review.target, "revision-target");
    assert_eq!(review.rows.len(), 3);
    assert_eq!(review.rows[0].label(), "anthropic");
    assert_eq!(review.rows[1].label(), "Brave Search · brave");
    assert!(review.rows[0].available);
    assert!(!review.rows[1].available);

    let projected = serde_json::to_value(&review).unwrap();
    assert_eq!(
        projected,
        json!({
            "host": {"id": "host-1"},
            "pairing": "pairing-7",
            "source": "revision-source",
            "target": "revision-target",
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
                {
                    "key": {"name": "openai", "scope": "https://api.openai.com/"},
                    "status": "Replace key for https://api.openai.com/",
                    "selected": false,
                    "available": true,
                },
            ],
        })
    );
    let text = projected.to_string();
    for hidden in [
        "Studio",
        "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
        "sk-never-shown",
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

#[test]
fn the_hosts_default_selection_is_available_and_prechecked() {
    let review: Review = serde_json::from_value(review_reply()).unwrap();
    let expected: BTreeSet<Selection> =
        [selection("anthropic", "https://api.anthropic.com/")].into();
    assert_eq!(review.default_selection(), expected);

    // An unavailable row is never offered, even if the host marked it.
    assert!(!review.allows(&selection("brave", "https://api.search.brave.com/")));
    // An available row may be chosen by the user later.
    assert!(review.allows(&selection("openai", "https://api.openai.com/")));
}

#[test]
fn a_send_uses_only_the_reviewed_identities_and_revisions() {
    let review: Review = serde_json::from_value(review_reply()).unwrap();
    let chosen: BTreeSet<Selection> = [
        selection("openai", "https://api.openai.com/"),
        selection("anthropic", "https://api.anthropic.com/"),
    ]
    .into();
    let (request, count) = review.send_request("host-1", &chosen).unwrap();
    assert_eq!(count, 2);
    // Rows travel in the review's order, not the set's.
    assert_eq!(
        serde_json::to_value(request).unwrap(),
        json!({
            "action": "send_key_transfer",
            "host": "host-1",
            "pairing": "pairing-7",
            "source": "revision-source",
            "target": "revision-target",
            "selected": [
                {"name": "anthropic", "scope": "https://api.anthropic.com/"},
                {"name": "openai", "scope": "https://api.openai.com/"},
            ],
        })
    );
}

#[test]
fn a_stale_or_partial_selection_is_refused_whole() {
    let review: Review = serde_json::from_value(review_reply()).unwrap();
    let anthropic = selection("anthropic", "https://api.anthropic.com/");

    // Nothing chosen is a UI mistake, not a send.
    assert_eq!(
        review.send_request("host-1", &BTreeSet::new()).unwrap_err(),
        SendError::NothingSelected
    );

    // The review belongs to another destination.
    assert_eq!(
        review
            .send_request("host-2", &[anthropic.clone()].into())
            .unwrap_err(),
        SendError::Stale
    );

    // A row the host marked unavailable cannot be sent.
    assert_eq!(
        review
            .send_request(
                "host-1",
                &[selection("brave", "https://api.search.brave.com/")].into(),
            )
            .unwrap_err(),
        SendError::Stale
    );

    // An identity the review never offered cannot be sent.
    assert_eq!(
        review
            .send_request(
                "host-1",
                &[selection("other", "https://api.other.com/")].into(),
            )
            .unwrap_err(),
        SendError::Stale
    );

    // One stale entry refuses the valid ones too: no partial send is built.
    let partial: BTreeSet<Selection> =
        [anthropic, selection("other", "https://api.other.com/")].into();
    assert_eq!(
        review.send_request("host-1", &partial).unwrap_err(),
        SendError::Stale
    );
    assert_eq!(
        SendError::Stale.message(),
        "This review is out of date. Refresh it before sending."
    );
    assert_eq!(
        SendError::NothingSelected.message(),
        "Select at least one key to send."
    );
}

#[test]
fn a_receipt_names_the_count_and_flags_a_partial_confirmation() {
    let host_message = Receipt {
        sent: 2,
        message: Some(
            "Sent 2 keys to Studio. 1 key still needs endpoint setup on the destination.".into(),
        ),
    };
    assert_eq!(
        host_message.summary(2),
        (
            "Sent 2 keys to Studio. 1 key still needs endpoint setup on the destination.".into(),
            false
        )
    );

    let one = Receipt {
        sent: 1,
        message: None,
    };
    assert_eq!(one.summary(1), ("Sent 1 key.".into(), false));

    let partial = Receipt {
        sent: 1,
        message: None,
    };
    assert_eq!(partial.summary(2), ("Sent 1 key.".into(), true));
    let none = Receipt {
        sent: 0,
        message: None,
    };
    assert_eq!(none.summary(2), ("Sent 0 keys.".into(), true));
}
