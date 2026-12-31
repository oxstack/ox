//! The screen's request and projection must match the host's settings action
//! exactly. These literals are the shape `remote_settings.rs` writes and
//! `settings.js` `memory()` reads.
use super::*;
use serde_json::json;

#[test]
fn the_screen_sends_only_the_authenticated_projects_read_request() {
    assert_eq!(
        serde_json::to_value(Request::Read {
            project: Some(PathBuf::from("/srv/checkout")),
        })
        .unwrap(),
        json!({"action": "read_project_memory", "project": "/srv/checkout"})
    );
    assert_eq!(
        serde_json::to_value(Request::Read { project: None }).unwrap(),
        json!({"action": "read_project_memory"})
    );
}

#[test]
fn a_note_uses_the_existing_project_memory_request() {
    assert_eq!(
        serde_json::to_value(Request::Add {
            project: Some(PathBuf::from("/srv/checkout")),
            text: "Run the checks in the staging account.".into(),
            scope: None,
            kind: None,
            sensitivity: None,
            pin: false,
            tags: Vec::new(),
            applies_to_capability: None,
        })
        .unwrap(),
        json!({
            "action": "add_project_memory",
            "project": "/srv/checkout",
            "text": "Run the checks in the staging account.",
        })
    );
}

#[test]
fn a_full_add_request_serializes_scope_kind_sensitivity_pin_and_tags() {
    assert_eq!(
        serde_json::to_value(Request::Add {
            project: None,
            text: "Use Claude subscription for confidential banking work.".into(),
            scope: Some(ScopeChoice::Global.as_str().into()),
            kind: Some(KindChoice::RoutingPolicy.as_str().into()),
            sensitivity: Some(SensitivityChoice::LocalOnly.as_str().into()),
            pin: true,
            tags: parse_tags(" banking , policy , banking "),
            applies_to_capability: None,
        })
        .unwrap(),
        json!({
            "action": "add_project_memory",
            "text": "Use Claude subscription for confidential banking work.",
            "scope": "global",
            "kind": "routing_policy",
            "sensitivity": "local_only",
            "pin": true,
            "tags": ["banking", "policy"],
        })
    );
    assert_eq!(
        serde_json::to_value(Request::Reverify {
            project: Some(PathBuf::from("/srv/checkout")),
            id: "note-1".into(),
        })
        .unwrap(),
        json!({"action": "reverify_project_memory", "project": "/srv/checkout", "id": "note-1"})
    );
    assert_eq!(
        serde_json::to_value(Request::Keep {
            project: None,
            id: "note-1".into(),
        })
        .unwrap(),
        json!({"action": "keep_project_memory", "id": "note-1"})
    );
    assert_eq!(
        normalize_capability("  iOS-Simulator "),
        Some("ios-simulator".into())
    );
    assert_eq!(normalize_capability("   "), None);
    assert_eq!(validate_capability("   "), Ok(None));
    assert_eq!(
        validate_capability("  iOS-Simulator "),
        Ok(Some("ios-simulator".into()))
    );
    assert!(
        validate_capability("ios simulator").is_err(),
        "invalid non-empty capability must report a validation error rather than coercing to None"
    );
    assert!(validate_capability(&"x".repeat(65)).is_err());
    for scope in ScopeChoice::ALL {
        assert!(!scope.as_str().is_empty() && !scope.label().is_empty());
    }
    for kind in KindChoice::ALL {
        assert!(!kind.as_str().is_empty() && !kind.label().is_empty());
    }
    for sensitivity in SensitivityChoice::ALL {
        assert!(!sensitivity.as_str().is_empty() && !sensitivity.label().is_empty());
    }
}

#[test]
fn entries_keep_the_hosts_projection_and_drop_everything_else() {
    // `MemoryAction::ReadProjectMemory` writes exactly these six fields per
    // entry. The extra fields stand in for the store record and anything a
    // later host may add.
    let reply = json!({
        "entries": [{
            "text": "Use the sandbox account",
            "scope": "project",
            "kind": "preference",
            "sensitivity": "private",
            "pinned": true,
            "saved_here": true,
            "id": "entry-1",
            "tags": ["fixture-tag"],
            "source_host": "studio-host",
            "created_at_ms": 1,
            "updated_at_ms": 2,
        }],
        "project": "/srv/checkout",
    });
    let entries: Entries = serde_json::from_value(reply).unwrap();
    assert_eq!(entries.entries.len(), 1);

    let projected = serde_json::to_value(&entries).unwrap();
    assert_eq!(
        projected,
        json!({"entries": [{
            "text": "Use the sandbox account",
            "scope": "project",
            "kind": "preference",
            "sensitivity": "private",
            "pinned": true,
            "saved_here": true,
        }]})
    );
    let text = projected.to_string();
    for hidden in [
        "entry-1",
        "fixture-tag",
        "studio-host",
        "/srv/checkout",
        "created_at_ms",
    ] {
        assert!(
            !text.contains(hidden),
            "{hidden} leaked into the projection"
        );
    }
}

#[test]
fn the_detail_line_labels_the_projection_like_the_browser_and_adds_kind() {
    let entry = Entry {
        text: "Use the sandbox account".into(),
        scope: "project".into(),
        scope_value: Some("github.com/oxstack/ox".into()),
        kind: "preference".into(),
        sensitivity: "private".into(),
        pinned: true,
        saved_here: true,
        edit: None,
        verified_at: None,
        verified_host: None,
        applies_to_capability: None,
        stale_reason: None,
        stale_since: None,
    };
    assert_eq!(
        entry.detail(),
        "This project · preference · private · Pinned · Saved on this host"
    );
    assert_eq!(
        entry.detail_for(true),
        "Project · github.com/oxstack/ox · preference · private · Pinned · Saved on this host"
    );
    assert!(entry.matches_query(""));
    assert!(entry.matches_query("sandbox"));
    assert!(entry.matches_query("oxstack/ox"));
    assert!(entry.matches_query("pinned"));
    assert!(entry.matches_query("preference"));
    assert!(!entry.matches_query("nonexistent"));
    assert_eq!(
        Entry {
            scope: "global".into(),
            scope_value: None,
            pinned: false,
            saved_here: false,
            ..entry.clone()
        }
        .detail_for(true),
        "All projects · preference · private"
    );
    let host_entry = Entry {
        scope: "host".into(),
        scope_value: Some("studio-mac".into()),
        ..entry.clone()
    };
    assert_eq!(
        host_entry.detail(),
        "This host · preference · private · Pinned · Saved on this host"
    );
    assert_eq!(
        host_entry.detail_for(true),
        "Host · studio-mac · preference · private · Pinned · Saved on this host"
    );
    // Deserializing the host's all-scopes projection preserves scope_value.
    let decoded: Entries = serde_json::from_value(json!({
        "entries": [{
            "text": "Keep deploys blue-green",
            "scope": "project",
            "scope_value": "github.com/acme/api",
            "kind": "fact",
            "sensitivity": "private",
            "pinned": false,
            "saved_here": true,
        }]
    }))
    .unwrap();
    assert_eq!(
        decoded.entries[0].scope_value.as_deref(),
        Some("github.com/acme/api")
    );
    assert!(
        decoded.entries[0]
            .detail_for(true)
            .starts_with("Project · github.com/acme/api · ")
    );
    // A scope name a later host adds is shown as the host wrote it.
    assert_eq!(
        Entry {
            scope: "workspace".into(),
            scope_value: None,
            sensitivity: "public".into(),
            pinned: false,
            saved_here: false,
            ..entry
        }
        .detail(),
        "workspace · preference · public"
    );
}

#[test]
fn a_reply_without_entries_is_not_an_empty_list() {
    // The client turns `{"error": ...}` into an error before this point; an
    // unrelated successful body must not be mistaken for an empty list.
    assert!(serde_json::from_value::<Entries>(json!({"status": "ok"})).is_err());
    assert!(serde_json::from_value::<Entries>(json!({"error": "boom"})).is_err());
    assert!(
        serde_json::from_value::<Entries>(json!({"entries": []}))
            .unwrap()
            .entries
            .is_empty()
    );
}

fn editable_reply(seq: u64, text: &str) -> serde_json::Value {
    json!({
        "entries":[{
            "text":text, "scope":"project", "kind":"preference", "sensitivity":"private",
            "pinned":false, "saved_here":true, "edit":{"id":"fixture-note", "seq":seq},
        }],
    })
}

#[test]
fn edit_sends_the_exact_project_id_revision_and_draft() {
    let initial: Entries = serde_json::from_value(editable_reply(12, "Host note")).unwrap();
    let target = EditTarget::find(&initial.entries, "fixture-note").unwrap();
    assert_eq!(target.text, "Host note");
    assert_eq!(
        serde_json::to_value(Request::Edit {
            project: Some("/srv/checkout".into()),
            id: target.revision.id,
            expected_seq: target.revision.seq,
            text: "Edited\nproject note".into(),
        })
        .unwrap(),
        json!({"action":"edit_project_memory", "project":"/srv/checkout",
            "id":"fixture-note", "expected_seq":12, "text":"Edited\nproject note"})
    );
}

#[test]
fn old_replies_and_ambiguous_rows_have_no_edit_target_while_all_host_entries_do() {
    let mut old = editable_reply(12, "Saved note");
    old["entries"][0].as_object_mut().unwrap().remove("edit");
    let old: Entries = serde_json::from_value(old).unwrap();
    assert_eq!(old.status, None);
    assert!(EditTarget::find(&old.entries, "fixture-note").is_none());

    let valid: Entries = serde_json::from_value(editable_reply(12, "Saved note")).unwrap();
    let mut duplicate = valid.entries[0].clone();
    duplicate.scope = "global".into();
    assert!(EditTarget::find(&[valid.entries[0].clone(), duplicate], "fixture-note").is_none());
    for (key, value) in [
        ("scope", json!("global")),
        ("scope", json!("host")),
        ("kind", json!("fact")),
        ("sensitivity", json!("local_only")),
        ("saved_here", json!(false)),
    ] {
        let mut value_reply = editable_reply(12, "Saved note");
        value_reply["entries"][0][key] = value;
        let value_reply: Entries = serde_json::from_value(value_reply).unwrap();
        assert!(EditTarget::find(&value_reply.entries, "fixture-note").is_some());
    }
}

#[test]
fn pin_and_forget_serialize_the_host_memory_actions() {
    assert_eq!(
        serde_json::to_value(Request::Pin {
            project: Some("/srv/checkout".into()),
            id: "note-1".into(),
            pin: true,
        })
        .unwrap(),
        json!({"action": "pin_project_memory", "project": "/srv/checkout", "id": "note-1", "pin": true})
    );
    assert_eq!(
        serde_json::to_value(Request::Forget {
            project: Some("/srv/checkout".into()),
            id: "note-1".into(),
        })
        .unwrap(),
        json!({"action": "forget_project_memory", "project": "/srv/checkout", "id": "note-1"})
    );
    assert_eq!(
        serde_json::to_value(Request::Pin {
            project: None,
            id: "note-1".into(),
            pin: false,
        })
        .unwrap(),
        json!({"action": "pin_project_memory", "id": "note-1", "pin": false})
    );
}

#[test]
fn stale_edit_requires_review_of_the_exact_latest_visible_revision_and_text() {
    let base: Entries = serde_json::from_value(editable_reply(12, "Saved note")).unwrap();
    let mut draft = EditDraft {
        base: EditTarget::find(&base.entries, "fixture-note").unwrap(),
        review_required: false,
    };
    assert!(draft.can_save(&base.entries));

    let mut stale = editable_reply(14, "Current host note");
    stale["status"] = "stale".into();
    let stale: Entries = serde_json::from_value(stale).unwrap();
    assert_eq!(stale.status, Some(EditStatus::Stale));
    draft.review_required = true;
    let reviewed = draft.latest(&stale.entries).unwrap();
    assert_eq!(reviewed.text, "Current host note");
    assert!(!draft.can_save(&stale.entries));
    let changed: Entries = serde_json::from_value(editable_reply(15, "Another host note")).unwrap();
    draft.review(&changed.entries, reviewed.clone());
    assert!(!draft.can_save(&changed.entries));
    draft.review(&stale.entries, reviewed);
    assert_eq!(draft.base.revision.seq, 14);
    assert!(draft.can_save(&stale.entries));
    assert!(!draft.can_save(&changed.entries));

    let gone: Entries =
        serde_json::from_value(json!({"status":"unavailable", "entries":[]})).unwrap();
    assert_eq!(gone.status, Some(EditStatus::Unavailable));
    assert!(draft.latest(&gone.entries).is_none());
    assert!(!draft.can_save(&gone.entries));
}
