use super::*;
use std::{fs, os::unix::fs::PermissionsExt, path::Path};

fn dir() -> tempfile::TempDir {
    tempfile::tempdir().unwrap()
}

fn edit(dir: &Path, change: impl FnOnce(&mut PushService)) -> std::io::Result<PushService> {
    let before = PushService::read(dir)?;
    let mut after = before.clone();
    change(&mut after);
    Edit { before, after }.save(dir)
}

fn file(dir: &Path) -> Option<serde_json::Value> {
    fs::read(dir.join("mobile-push-relay.json"))
        .ok()
        .map(|bytes| serde_json::from_slice(&bytes).unwrap())
}

#[test]
fn a_host_without_a_file_uses_the_built_in_service() {
    let dir = dir();
    assert_eq!(
        PushService::read(dir.path()).unwrap(),
        PushService::default()
    );
    assert_eq!(PushService::default().origin, "https://push.ox.oxstack.eu");
    assert!(PushService::default().enabled);
}

#[test]
fn only_the_enabled_built_in_service_supports_approval_actions() {
    assert!(PushService::default().supports_approval_actions());
    assert!(
        !PushService {
            enabled: false,
            ..PushService::default()
        }
        .supports_approval_actions()
    );
    assert!(
        !PushService {
            origin: "https://push.example".into(),
            ..PushService::default()
        }
        .supports_approval_actions()
    );
    // A host credential belongs to a relay that uses its own alert path.
    assert!(
        !PushService {
            credential: true,
            ..PushService::default()
        }
        .supports_approval_actions()
    );
}

#[test]
fn a_saved_legacy_origin_keeps_its_approval_actions_across_an_off_on_cycle() {
    let dir = dir();
    let saved = edit(dir.path(), |s| s.origin = LEGACY_ORIGIN.into()).unwrap();
    assert!(saved.supports_approval_actions());
    assert!(
        !edit(dir.path(), |s| s.enabled = false)
            .unwrap()
            .supports_approval_actions()
    );
    assert_eq!(edit(dir.path(), |s| s.enabled = true).unwrap(), saved);
    assert_eq!(
        file(dir.path()).unwrap(),
        serde_json::json!({"origin": LEGACY_ORIGIN})
    );
    assert!(
        !PushService {
            credential: true,
            ..saved
        }
        .supports_approval_actions()
    );
}

#[test]
fn turning_push_off_and_on_keeps_a_chosen_origin() {
    let dir = dir();
    let custom = edit(dir.path(), |s| s.origin = "https://push.example".into()).unwrap();
    assert_eq!(custom.origin, "https://push.example");
    assert_eq!(
        file(dir.path()).unwrap(),
        serde_json::json!({"origin": "https://push.example"})
    );

    let off = edit(dir.path(), |s| s.enabled = false).unwrap();
    assert!(!off.enabled);
    assert_eq!(off.origin, "https://push.example");

    let on = edit(dir.path(), |s| s.enabled = true).unwrap();
    assert!(on.enabled);
    assert_eq!(on.origin, "https://push.example");

    // Back to the built-in service: the default leaves no file behind.
    let default = edit(dir.path(), |s| s.origin = DEFAULT_ORIGIN.into()).unwrap();
    assert_eq!(default, PushService::default());
    assert_eq!(file(dir.path()), None);
}

#[test]
fn a_credential_stays_with_its_relay_and_never_leaves_the_file() {
    let dir = dir();
    let secret = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
    let path = dir.path().join("mobile-push-relay.json");
    fs::write(
        &path,
        format!(r#"{{"origin":"https://relay.example","credential":"{secret}"}}"#),
    )
    .unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();

    let read = PushService::read(dir.path()).unwrap();
    assert!(read.credential);
    assert!(!serde_json::to_string(&read).unwrap().contains(secret));

    // Off and on again keeps the relay and its credential.
    edit(dir.path(), |s| s.enabled = false).unwrap();
    let on = edit(dir.path(), |s| s.enabled = true).unwrap();
    assert!(on.credential);
    assert_eq!(file(dir.path()).unwrap()["credential"], secret);

    // Another origin is another service: the credential is not sent to it.
    let moved = edit(dir.path(), |s| s.origin = "https://push.example".into()).unwrap();
    assert!(!moved.credential);
    assert_eq!(
        file(dir.path()).unwrap(),
        serde_json::json!({"origin": "https://push.example"})
    );
}

#[test]
fn a_stale_or_malformed_edit_changes_nothing() {
    let dir = dir();
    let stale = Edit {
        before: PushService {
            enabled: false,
            ..PushService::default()
        },
        after: PushService::default(),
    };
    assert_eq!(
        stale.save(dir.path()).unwrap_err().kind(),
        std::io::ErrorKind::AlreadyExists
    );
    for origin in [
        "http://push.example",
        "https://push.example/path",
        "push.example",
        "",
    ] {
        assert!(
            edit(dir.path(), |s| s.origin = origin.into()).is_err(),
            "{origin}"
        );
    }
    assert_eq!(file(dir.path()), None);
}
