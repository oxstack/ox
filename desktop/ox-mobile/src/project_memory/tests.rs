//! The screen's request and projection must match the host's settings action
//! exactly. These literals are the shape `remote_settings.rs` writes and
//! `settings.js` `memory()` reads.
use super::*;
use serde_json::json;

#[test]
fn the_screen_sends_only_the_authenticated_projects_read_request() {
    assert_eq!(
        serde_json::to_value(Request::ReadProjectMemory {
            project: PathBuf::from("/srv/checkout"),
        })
        .unwrap(),
        json!({"action": "read_project_memory", "project": "/srv/checkout"})
    );
}

#[test]
fn a_note_uses_the_existing_project_memory_request() {
    assert_eq!(
        serde_json::to_value(Request::AddProjectMemory {
            project: PathBuf::from("/srv/checkout"),
            text: "Run the checks in the staging account.".into(),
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
        kind: "preference".into(),
        sensitivity: "private".into(),
        pinned: true,
        saved_here: true,
    };
    assert_eq!(
        entry.detail(),
        "This project · preference · private · Pinned · Saved on this host"
    );
    assert_eq!(
        Entry {
            scope: "global".into(),
            pinned: false,
            saved_here: false,
            ..entry.clone()
        }
        .detail(),
        "All projects · preference · private"
    );
    assert_eq!(
        Entry {
            scope: "host".into(),
            ..entry.clone()
        }
        .detail(),
        "This host · preference · private · Pinned · Saved on this host"
    );
    // A scope name a later host adds is shown as the host wrote it.
    assert_eq!(
        Entry {
            scope: "workspace".into(),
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
