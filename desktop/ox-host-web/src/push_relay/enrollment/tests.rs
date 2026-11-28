use super::*;
use std::{
    collections::BTreeMap,
    ffi::CString,
    fs,
    os::unix::{
        ffi::OsStrExt,
        fs::{DirBuilderExt, PermissionsExt, symlink},
    },
    path::{Path, PathBuf},
    sync::mpsc,
    time::Duration,
};

fn device(value: &str) -> DeviceId {
    DeviceId::new(value).unwrap()
}

fn routing(value: &str) -> RoutingToken {
    RoutingToken::new(value).unwrap()
}

/// A synthetic state directory, private like the host's own.
fn host() -> (tempfile::TempDir, PathBuf) {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("host");
    fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
    (root, dir)
}

fn read(dir: &Path) -> Vec<u8> {
    fs::read(dir.join(FILE_NAME)).unwrap()
}

fn contains(haystack: &[u8], needle: &str) -> bool {
    haystack
        .windows(needle.len())
        .any(|window| window == needle.as_bytes())
}

fn install(
    store: &mut Store,
    device: &DeviceId,
    provider: Provider,
    token: &str,
) -> InstallationId {
    assert_eq!(
        store.enroll(device, provider, &routing(token)).unwrap(),
        Enrollment::Register
    );
    store
        .pending_registration(device)
        .unwrap()
        .installation_id()
        .clone()
}

fn active(store: &mut Store, device: &DeviceId, provider: Provider, token: &str) -> InstallationId {
    let installation = install(store, device, provider, token);
    store
        .confirm_registration(device, &installation, 1)
        .unwrap();
    installation
}

fn write_private(dir: &Path, bytes: &[u8]) {
    let path = dir.join(FILE_NAME);
    fs::write(&path, bytes).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
}

#[test]
fn a_pending_registration_survives_a_restart_with_one_installation_id() {
    let (_root, dir) = host();
    let phone = device("phone-a");
    let mut store = Store::open(&dir).unwrap();

    assert_eq!(
        store
            .enroll(&phone, Provider::Apns, &routing("routing-token-a"))
            .unwrap(),
        Enrollment::Register
    );
    let first = store.pending_registration(&phone).unwrap();
    assert_eq!(first.generation(), 1);
    assert_eq!(first.provider(), Provider::Apns);
    assert_eq!(first.installation_id().0.len(), 43);
    assert!(store.delivery(&phone).is_none());
    assert_eq!(
        store.view(&phone).unwrap().state(),
        State::PendingRegistration
    );
    let installation = first.installation_id().clone();
    drop(store);

    let mut store = Store::open(&dir).unwrap();
    let again = store.pending_registration(&phone).unwrap();
    assert_eq!(again.installation_id(), &installation);
    assert_eq!(again.generation(), 1);
    assert_eq!(again.routing_token(), &routing("routing-token-a"));
    assert!(store.delivery(&phone).is_none());

    store
        .confirm_registration(&phone, &installation, 1)
        .unwrap();
    assert_eq!(store.view(&phone).unwrap().state(), State::Active);
    assert_eq!(
        store.delivery(&phone).unwrap().routing_token(),
        &routing("routing-token-a")
    );
    drop(store);

    let store = Store::open(&dir).unwrap();
    assert_eq!(store.view(&phone).unwrap().installation_id(), &installation);
    assert_eq!(store.delivery(&phone).unwrap().provider(), Provider::Apns);
}

#[test]
fn a_retry_reuses_the_pending_operation_and_a_confirmed_one_is_known_success() {
    let (_root, dir) = host();
    let phone = device("phone-a");
    let mut store = Store::open(&dir).unwrap();

    let installation = install(&mut store, &phone, Provider::Fcm, "routing-token-a");
    let pending = read(&dir);
    assert_eq!(
        store
            .enroll(&phone, Provider::Fcm, &routing("routing-token-a"))
            .unwrap(),
        Enrollment::Register
    );
    assert_eq!(store.pending_registration(&phone).unwrap().generation(), 1);
    assert_eq!(
        store
            .pending_registration(&phone)
            .unwrap()
            .installation_id(),
        &installation
    );
    assert_eq!(read(&dir), pending);

    store
        .confirm_registration(&phone, &installation, 1)
        .unwrap();
    let confirmed = read(&dir);
    assert_eq!(
        store
            .enroll(&phone, Provider::Fcm, &routing("routing-token-a"))
            .unwrap(),
        Enrollment::Registered
    );
    assert!(store.pending_registration(&phone).is_none());
    assert!(store.delivery(&phone).is_some());
    assert_eq!(read(&dir), confirmed);
}

#[test]
fn a_rotation_disables_delivery_until_its_own_generation_is_confirmed() {
    let (_root, dir) = host();
    let phone = device("phone-a");
    let mut store = Store::open(&dir).unwrap();
    let installation = active(&mut store, &phone, Provider::Apns, "routing-token-a");

    assert_eq!(
        store
            .enroll(&phone, Provider::Apns, &routing("routing-token-b"))
            .unwrap(),
        Enrollment::Register
    );
    let rotated = store.pending_registration(&phone).unwrap();
    assert_eq!(rotated.installation_id(), &installation);
    assert_eq!(rotated.generation(), 2);
    assert_eq!(rotated.routing_token(), &routing("routing-token-b"));
    assert!(store.delivery(&phone).is_none());
    assert_eq!(
        store.confirm_registration(&phone, &installation, 1),
        Err(Error::Stale)
    );
    assert!(store.delivery(&phone).is_none());

    store
        .confirm_registration(&phone, &installation, 2)
        .unwrap();
    assert_eq!(
        store.delivery(&phone).unwrap().routing_token(),
        &routing("routing-token-b")
    );
    drop(store);

    let store = Store::open(&dir).unwrap();
    assert_eq!(
        store.delivery(&phone).unwrap().routing_token(),
        &routing("routing-token-b")
    );
}

#[test]
fn a_stale_confirmation_cannot_settle_a_newer_rotation() {
    let (_root, dir) = host();
    let phone = device("phone-a");
    let mut store = Store::open(&dir).unwrap();
    let installation = active(&mut store, &phone, Provider::Apns, "routing-token-a");

    assert_eq!(
        store
            .enroll(&phone, Provider::Apns, &routing("routing-token-b"))
            .unwrap(),
        Enrollment::Register
    );
    let before = read(&dir);
    assert_eq!(
        store.confirm_registration(&phone, &installation, 1),
        Err(Error::Stale)
    );
    assert_eq!(read(&dir), before);
    assert_eq!(
        store.confirm_revocation(&phone, &installation, 1),
        Err(Error::Stale)
    );
    assert_eq!(read(&dir), before);
    assert!(store.delivery(&phone).is_none());
    assert_eq!(store.pending_registration(&phone).unwrap().generation(), 2);

    store
        .confirm_registration(&phone, &installation, 2)
        .unwrap();
    assert_eq!(
        store.delivery(&phone).unwrap().routing_token(),
        &routing("routing-token-b")
    );
}

#[test]
fn a_local_revocation_is_immediate_and_leaves_a_tombstone_until_confirmed() {
    let (_root, dir) = host();
    let phone = device("phone-a");
    let mut store = Store::open(&dir).unwrap();
    let installation = active(&mut store, &phone, Provider::Apns, "routing-token-a");
    assert!(contains(&read(&dir), "routing-token-a"));

    let revocation = store.revoke(&phone).unwrap();
    assert_eq!(revocation.installation_id(), &installation);
    assert_eq!(revocation.generation(), 2);
    assert!(store.delivery(&phone).is_none());
    assert_eq!(
        store.view(&phone).unwrap().state(),
        State::PendingRevocation
    );
    assert!(!contains(&read(&dir), "routing-token-a"));

    let tombstone = read(&dir);
    let retry = store.revoke(&phone).unwrap();
    assert_eq!(retry.generation(), 2);
    assert_eq!(read(&dir), tombstone);
    assert_eq!(
        store
            .enroll(&phone, Provider::Apns, &routing("routing-token-b"))
            .unwrap(),
        Enrollment::RevocationPending
    );
    assert_eq!(read(&dir), tombstone);
    drop(store);

    let mut store = Store::open(&dir).unwrap();
    assert_eq!(store.pending_revocation(&phone).unwrap().generation(), 2);
    assert!(store.delivery(&phone).is_none());
    assert_eq!(
        store.confirm_revocation(&phone, &installation, 1),
        Err(Error::Stale)
    );
    assert_eq!(read(&dir), tombstone);
    store.confirm_revocation(&phone, &installation, 2).unwrap();
    assert!(store.view(&phone).is_none());
    assert!(!contains(&read(&dir), "routing-token-a"));
    drop(store);

    let mut store = Store::open(&dir).unwrap();
    assert!(store.view(&phone).is_none());
    let fresh = install(&mut store, &phone, Provider::Fcm, "routing-token-c");
    assert_ne!(fresh, installation, "a new binding gets a fresh id");
    assert_eq!(store.pending_registration(&phone).unwrap().generation(), 1);
    assert!(store.delivery(&phone).is_none());
    store.confirm_registration(&phone, &fresh, 1).unwrap();
    assert_eq!(store.delivery(&phone).unwrap().provider(), Provider::Fcm);
}

#[test]
fn a_delayed_confirmation_from_an_old_installation_cannot_settle_a_new_binding() {
    let (_root, dir) = host();
    let phone = device("phone-a");
    let mut store = Store::open(&dir).unwrap();
    let old = active(&mut store, &phone, Provider::Apns, "routing-token-a");
    let revocation = store.revoke(&phone).unwrap();
    store
        .confirm_revocation(&phone, &old, revocation.generation())
        .unwrap();

    let fresh = install(&mut store, &phone, Provider::Apns, "routing-token-b");
    assert_ne!(fresh, old);
    assert_eq!(
        store.pending_registration(&phone).unwrap().generation(),
        1,
        "a fresh binding starts at generation one"
    );
    let before = read(&dir);
    assert_eq!(
        store.confirm_registration(&phone, &old, 1),
        Err(Error::Stale),
        "the old installation id must not match the new binding"
    );
    assert_eq!(
        store.confirm_registration(&phone, &old, revocation.generation()),
        Err(Error::Stale)
    );
    assert_eq!(
        store.confirm_revocation(&phone, &old, revocation.generation()),
        Err(Error::Stale)
    );
    assert_eq!(read(&dir), before);
    assert!(store.delivery(&phone).is_none());
    assert_eq!(
        store
            .pending_registration(&phone)
            .unwrap()
            .installation_id(),
        &fresh
    );

    store.confirm_registration(&phone, &fresh, 1).unwrap();
    assert_eq!(store.delivery(&phone).unwrap().installation_id(), &fresh);
}

#[test]
fn revoking_a_pending_registration_supersedes_it() {
    let (_root, dir) = host();
    let phone = device("phone-a");
    let mut store = Store::open(&dir).unwrap();
    let installation = install(&mut store, &phone, Provider::Apns, "routing-token-a");

    let revocation = store.revoke(&phone).unwrap();
    assert_eq!(revocation.generation(), 2);
    assert!(store.delivery(&phone).is_none());
    assert_eq!(
        store.confirm_registration(&phone, &installation, 1),
        Err(Error::Stale)
    );
    assert_eq!(
        store.confirm_registration(&phone, &installation, 2),
        Err(Error::Stale),
        "a registration confirmation must not settle a revocation"
    );
    assert_eq!(
        store.confirm_revocation(&phone, &installation, 1),
        Err(Error::Stale)
    );
    store.confirm_revocation(&phone, &installation, 2).unwrap();
    assert!(store.view(&phone).is_none());
}

#[test]
fn unsafe_identifiers_and_file_contents_are_refused_without_echoing_them() {
    for value in ["", "with space", &"x".repeat(129)] {
        assert_eq!(DeviceId::new(value).unwrap_err(), Error::InvalidDeviceId);
    }

    let (_root, dir) = host();
    let secret = "routing-token with spaces";
    let document = serde_json::to_vec(&File {
        version: VERSION,
        enrollments: BTreeMap::from([(
            "phone-a".to_owned(),
            Stored {
                installation_id: "installation-fixture".to_owned(),
                provider: Provider::Apns,
                routing_token: Some(secret.to_owned()),
                generation: 1,
                pending: Some(Pending {
                    operation: Operation::Register,
                    generation: 1,
                }),
                revoked: false,
            },
        )]),
    })
    .unwrap();
    write_private(&dir, &document);
    let error = Store::open(&dir).unwrap_err();
    assert_eq!(error, Error::InvalidFile);
    let rendered = format!("{error} {error:?}");
    assert!(!rendered.contains(secret));
    assert!(!rendered.contains(dir.to_str().unwrap()));

    let unknown = format!(
        r#"{{"version":1,"enrollments":{{"phone-a":{{"installation_id":"installation-fixture","provider":"apns","routing_token":"routing-token-a","generation":1,"pending":{{"operation":"register","generation":1}},"revoked":false,"extra":"{secret}"}}}}}}"#
    );
    write_private(&dir, unknown.as_bytes());
    let error = Store::open(&dir).unwrap_err();
    assert_eq!(error, Error::InvalidFile);
    assert!(!format!("{error} {error:?}").contains(secret));
}

#[test]
fn the_state_file_is_private_and_the_directory_holds_only_that_file() {
    let (_root, dir) = host();
    let mut store = Store::open(&dir).unwrap();
    install(
        &mut store,
        &device("phone-a"),
        Provider::Apns,
        "routing-token-a",
    );

    let path = dir.join(FILE_NAME);
    let metadata = fs::symlink_metadata(&path).unwrap();
    assert!(metadata.is_file());
    assert_eq!(metadata.mode() & 0o077, 0);
    assert_eq!(metadata.uid(), unsafe { libc::geteuid() });
    let names: Vec<_> = fs::read_dir(&dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(names, vec![std::ffi::OsString::from(FILE_NAME)]);
}

#[test]
fn an_unsafe_state_file_or_directory_is_refused() {
    let (_root, dir) = host();
    install(
        &mut Store::open(&dir).unwrap(),
        &device("phone-a"),
        Provider::Apns,
        "routing-token-a",
    );
    fs::set_permissions(dir.join(FILE_NAME), fs::Permissions::from_mode(0o644)).unwrap();
    assert_eq!(Store::open(&dir).unwrap_err(), Error::UnsafeFile);

    let (_root, dir) = host();
    let real = dir.join("real.json");
    fs::write(&real, br#"{"version":1,"enrollments":{}}"#).unwrap();
    symlink(&real, dir.join(FILE_NAME)).unwrap();
    assert_eq!(Store::open(&dir).unwrap_err(), Error::UnsafeFile);

    let (_root, dir) = host();
    let path = dir.join(FILE_NAME);
    let fifo = CString::new(path.as_os_str().as_bytes()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
    let state = dir.clone();
    let (send, receive) = mpsc::channel();
    let thread = std::thread::spawn(move || {
        let _ = send.send(Store::open(&state).map(|_| ()));
    });
    assert_eq!(
        receive.recv_timeout(Duration::from_secs(10)).unwrap(),
        Err(Error::UnsafeFile)
    );
    thread.join().unwrap();

    let (_root, dir) = host();
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
    let mut store = Store::open(&dir).unwrap();
    assert_eq!(
        store
            .enroll(
                &device("phone-a"),
                Provider::Apns,
                &routing("routing-token-a")
            )
            .unwrap_err(),
        Error::UnsafeDirectory
    );
    assert!(!dir.join(FILE_NAME).exists());
}

#[test]
fn the_state_file_and_device_count_are_bounded() {
    let (_root, dir) = host();
    write_private(&dir, &vec![b' '; MAX_BYTES + 1]);
    assert_eq!(Store::open(&dir).unwrap_err(), Error::TooLarge);

    let (_root, dir) = host();
    let mut store = Store::open(&dir).unwrap();
    for index in 0..MAX_ENROLLMENTS {
        let phone = device(&format!("phone-{index:02}"));
        let token = format!("routing-token-{index:02}");
        assert_eq!(
            store
                .enroll(&phone, Provider::Apns, &routing(&token))
                .unwrap(),
            Enrollment::Register
        );
    }
    let full = read(&dir);
    let overflow = device("phone-overflow");
    assert_eq!(
        store
            .enroll(
                &overflow,
                Provider::Apns,
                &routing("routing-token-overflow")
            )
            .unwrap_err(),
        Error::TooManyEnrollments
    );
    assert!(store.view(&overflow).is_none());
    assert_eq!(read(&dir), full);

    let enrollments = (0..=MAX_ENROLLMENTS)
        .map(|index| {
            (
                format!("phone-{index:02}"),
                Stored {
                    installation_id: format!("installation-{index:02}"),
                    provider: Provider::Apns,
                    routing_token: Some(format!("routing-token-{index:02}")),
                    generation: 1,
                    pending: Some(Pending {
                        operation: Operation::Register,
                        generation: 1,
                    }),
                    revoked: false,
                },
            )
        })
        .collect();
    let document = serde_json::to_vec(&File {
        version: VERSION,
        enrollments,
    })
    .unwrap();
    write_private(&dir, &document);
    assert_eq!(Store::open(&dir).unwrap_err(), Error::TooManyEnrollments);
}

#[test]
fn malformed_or_inconsistent_state_is_refused() {
    fn open_with(dir: &Path, file: &File) -> Result<(), Error> {
        write_private(dir, &serde_json::to_vec(file).unwrap());
        Store::open(dir).map(|_| ())
    }

    let pending = || {
        Some(Pending {
            operation: Operation::Register,
            generation: 1,
        })
    };
    let record = |installation: &str, pending, revoked, token| Stored {
        installation_id: installation.to_owned(),
        provider: Provider::Apns,
        routing_token: token,
        generation: 1,
        pending,
        revoked,
    };

    let (_root, dir) = host();
    assert_eq!(
        open_with(
            &dir,
            &File {
                version: VERSION + 1,
                enrollments: BTreeMap::new(),
            }
        )
        .unwrap_err(),
        Error::UnsupportedVersion
    );
    for file in [
        // Two devices cannot share an installation id.
        File {
            version: VERSION,
            enrollments: BTreeMap::from([
                (
                    "phone-a".to_owned(),
                    record(
                        "installation-fixture",
                        pending(),
                        false,
                        Some("routing-token-a".to_owned()),
                    ),
                ),
                (
                    "phone-b".to_owned(),
                    record(
                        "installation-fixture",
                        pending(),
                        false,
                        Some("routing-token-b".to_owned()),
                    ),
                ),
            ]),
        },
        // A pending operation names the record's own generation.
        File {
            version: VERSION,
            enrollments: BTreeMap::from([(
                "phone-a".to_owned(),
                Stored {
                    pending: Some(Pending {
                        operation: Operation::Register,
                        generation: 2,
                    }),
                    ..record(
                        "installation-fixture",
                        None,
                        false,
                        Some("routing-token-a".to_owned()),
                    )
                },
            )]),
        },
        // An active record needs a routing token.
        File {
            version: VERSION,
            enrollments: BTreeMap::from([(
                "phone-a".to_owned(),
                record("installation-fixture", None, false, None),
            )]),
        },
        // A locally revoked record always has a pending revocation.
        File {
            version: VERSION,
            enrollments: BTreeMap::from([(
                "phone-a".to_owned(),
                record("installation-fixture", None, true, None),
            )]),
        },
        // A revoked record cannot keep its routing token.
        File {
            version: VERSION,
            enrollments: BTreeMap::from([(
                "phone-a".to_owned(),
                Stored {
                    revoked: true,
                    pending: Some(Pending {
                        operation: Operation::Revoke,
                        generation: 1,
                    }),
                    ..record(
                        "installation-fixture",
                        None,
                        false,
                        Some("routing-token-a".to_owned()),
                    )
                },
            )]),
        },
        // Generation zero is not an operation.
        File {
            version: VERSION,
            enrollments: BTreeMap::from([(
                "phone-a".to_owned(),
                Stored {
                    generation: 0,
                    ..record(
                        "installation-fixture",
                        None,
                        false,
                        Some("routing-token-a".to_owned()),
                    )
                },
            )]),
        },
    ] {
        assert_eq!(open_with(&dir, &file).unwrap_err(), Error::InvalidFile);
    }

    write_private(&dir, b"");
    assert_eq!(Store::open(&dir).unwrap_err(), Error::InvalidFile);
}

#[test]
fn a_failed_write_changes_neither_memory_nor_the_fixture() {
    let (root, dir) = host();
    let mut store = Store::open(&dir).unwrap();
    let first = device("phone-a");
    install(&mut store, &first, Provider::Apns, "routing-token-a");
    let before = read(&dir);

    let aside = root.path().join("aside");
    fs::rename(&dir, &aside).unwrap();
    fs::write(&dir, b"not a directory").unwrap();
    let second = device("phone-b");
    assert_eq!(
        store
            .enroll(&second, Provider::Apns, &routing("routing-token-b"))
            .unwrap_err(),
        Error::UnsafeDirectory
    );
    assert!(store.view(&second).is_none());
    assert_eq!(
        store.view(&first).unwrap().state(),
        State::PendingRegistration
    );
    assert_eq!(fs::read(aside.join(FILE_NAME)).unwrap(), before);
}

#[test]
fn a_published_replacement_that_cannot_be_synced_stays_closed_until_retried() {
    let (_root, dir) = host();
    let phone = device("phone-a");
    let mut store = Store::open(&dir).unwrap();
    let installation = install(&mut store, &phone, Provider::Apns, "routing-token-a");

    fail_directory_sync_once();
    assert_eq!(
        store.confirm_registration(&phone, &installation, 1),
        Err(Error::Unsettled)
    );
    let published = read(&dir);
    let document: File = serde_json::from_slice(&published).unwrap();
    assert!(document.enrollments["phone-a"].pending.is_none());
    assert_eq!(store.view(&phone).unwrap().state(), State::Active);
    assert!(
        store.delivery(&phone).is_none(),
        "delivery stays closed after an unsynced replacement"
    );
    drop(store);

    let mut store = Store::open(&dir).unwrap();
    assert_eq!(
        store.delivery(&phone).unwrap().routing_token(),
        &routing("routing-token-a"),
        "reopening reads the published replacement"
    );

    assert_eq!(
        store
            .enroll(&phone, Provider::Apns, &routing("routing-token-b"))
            .unwrap(),
        Enrollment::Register
    );
    let rotated = store.pending_registration(&phone).unwrap().generation();
    fail_directory_sync_once();
    assert_eq!(
        store.confirm_registration(&phone, &installation, rotated),
        Err(Error::Unsettled)
    );
    let published = read(&dir);
    assert!(store.delivery(&phone).is_none());

    assert_eq!(
        store
            .enroll(&phone, Provider::Apns, &routing("routing-token-b"))
            .unwrap(),
        Enrollment::Registered,
        "a retry re-persists before reporting known success"
    );
    assert_eq!(
        store.delivery(&phone).unwrap().routing_token(),
        &routing("routing-token-b")
    );
    assert_eq!(read(&dir), published);
}

#[test]
fn an_unsynced_revocation_removal_is_settled_by_a_retry() {
    let (_root, dir) = host();
    let phone = device("phone-a");
    let mut store = Store::open(&dir).unwrap();
    let installation = active(&mut store, &phone, Provider::Apns, "routing-token-a");
    let revocation = store.revoke(&phone).unwrap();

    fail_directory_sync_once();
    assert_eq!(
        store.confirm_revocation(&phone, &installation, revocation.generation()),
        Err(Error::Unsettled)
    );
    let published = read(&dir);
    assert!(
        serde_json::from_slice::<File>(&published)
            .unwrap()
            .enrollments
            .is_empty()
    );
    assert!(store.view(&phone).is_none());
    assert!(!contains(&published, "routing-token-a"));

    // The retry makes the published removal durable, then reports it done.
    assert_eq!(
        store.confirm_revocation(&phone, &installation, revocation.generation()),
        Ok(())
    );
    let fresh = install(&mut store, &phone, Provider::Fcm, "routing-token-b");
    assert_ne!(fresh, installation);
    store.confirm_registration(&phone, &fresh, 1).unwrap();
    assert!(store.delivery(&phone).is_some());
}
