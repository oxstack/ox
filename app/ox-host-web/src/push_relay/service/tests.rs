use super::*;
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use serde_json::json;
use std::{
    collections::{HashSet, VecDeque},
    fs,
    io::Write as _,
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::Path,
};
use tokio::sync::oneshot;

fn credential() -> String {
    URL_SAFE_NO_PAD.encode([7u8; 32])
}

fn routing(value: &str) -> RoutingToken {
    RoutingToken::new(value).unwrap()
}

#[test]
fn routing_hint_v1_matches_the_wire_vector() {
    let installation = InstallationId::new(&URL_SAFE_NO_PAD.encode([0u8; 32])).unwrap();
    assert_eq!(
        installation.routing_hint_v1(),
        "AotRyyBJqaA9SJpj5QmKEth9c6Q0fAgK1whvlSmTBmQ"
    );
}

#[tokio::test]
async fn disable_persists_revocation_before_notifying_reconciler() {
    let dir = state_dir();
    write_config(dir.path());
    let service = Service::new(dir.path().to_path_buf());
    let status = service
        .enable(
            "phone-1",
            Provider::Apns,
            routing("deadbeefdeadbeefdeadbeefdeadbeef"),
        )
        .await
        .unwrap();
    assert_eq!(status, Status::Pending);
    // Drain the notification stored by enable().
    service.notify.notified().await;

    let notified = service.notify.notified();
    tokio::pin!(notified);
    notified.as_mut().enable();

    let disable = service.disable("phone-1");
    let (_, res) = tokio::join!(
        async {
            notified.await;
            // By the time the reconciler wakes, the local revocation must already be persisted.
            assert_eq!(service.status("phone-1").await, Status::Disabled);
        },
        disable
    );
    assert_eq!(res.unwrap(), Status::Disabled);
}

fn state_dir() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
    dir
}

fn write_config(dir: &Path) {
    write_config_with_mode(dir, 0o600);
}

fn write_config_with_mode(dir: &Path, mode: u32) {
    let path = dir.join(host_config::FILE_NAME);
    let mut file = fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(mode)
        .open(&path)
        .unwrap();
    write!(
        file,
        "{}",
        json!({"origin": "https://relay.example", "credential": credential()})
    )
    .unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
}

fn present(devices: &[&str]) -> Arc<Mutex<HashSet<String>>> {
    Arc::new(Mutex::new(
        devices.iter().map(|device| device.to_string()).collect(),
    ))
}

fn on_present(devices: &Arc<Mutex<HashSet<String>>>) -> impl Fn(&str) -> bool + Sync {
    let devices = devices.clone();
    move |device: &str| devices.lock().unwrap().contains(device)
}

#[derive(Clone)]
enum Call {
    Register {
        provider: Provider,
        token: RoutingToken,
        version: u64,
        approval_actions: bool,
    },
    Revoke {
        version: u64,
    },
}

struct Fake {
    register: Mutex<VecDeque<Result<RegistrationStatus, RelayError>>>,
    revoke: Mutex<VecDeque<Result<RevocationStatus, RelayError>>>,
    calls: Mutex<Vec<Call>>,
    pause: Mutex<Option<oneshot::Receiver<()>>>,
    started: tokio::sync::Notify,
}

impl Fake {
    fn new(
        registrations: impl IntoIterator<Item = Result<RegistrationStatus, RelayError>>,
        revocations: impl IntoIterator<Item = Result<RevocationStatus, RelayError>>,
    ) -> Self {
        Self {
            register: Mutex::new(registrations.into_iter().collect()),
            revoke: Mutex::new(revocations.into_iter().collect()),
            calls: Mutex::new(Vec::new()),
            pause: Mutex::new(None),
            started: tokio::sync::Notify::new(),
        }
    }

    fn pause_next_registration(&self, receiver: oneshot::Receiver<()>) {
        *self.pause.lock().unwrap() = Some(receiver);
    }

    fn calls(&self) -> Vec<Call> {
        self.calls.lock().unwrap().clone()
    }
}

impl Relay for Fake {
    fn register<'a>(
        &'a self,
        installation: &'a Installation,
        version: u64,
        approval_actions: bool,
    ) -> Pin<Box<dyn Future<Output = Result<RegistrationStatus, RelayError>> + Send + 'a>> {
        self.calls.lock().unwrap().push(Call::Register {
            provider: installation.provider,
            token: installation.routing_token.clone(),
            version,
            approval_actions,
        });
        let pause = self.pause.lock().unwrap().take();
        self.started.notify_one();
        Box::pin(async move {
            if let Some(receiver) = pause {
                let _ = receiver.await;
            }
            self.register
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or(Ok(RegistrationStatus::Registered))
        })
    }

    fn revoke<'a>(
        &'a self,
        _installation_id: &'a InstallationId,
        version: u64,
    ) -> Pin<Box<dyn Future<Output = Result<RevocationStatus, RelayError>> + Send + 'a>> {
        self.calls.lock().unwrap().push(Call::Revoke { version });
        Box::pin(async move {
            self.revoke
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or(Ok(RevocationStatus::Revoked))
        })
    }
}

#[tokio::test]
async fn approval_actions_are_reconciled_with_the_durable_fcm_generation() {
    let dir = state_dir();
    write_config(dir.path());
    let service = Service::new(dir.path().to_path_buf());
    let token = routing("routing-token-fixture");
    let member = |_: &str| true;
    let fake = Fake::new([], []);
    let device = "phone-1";

    assert_eq!(
        service
            .enable(device, Provider::Fcm, token.clone())
            .await
            .unwrap(),
        Status::Pending
    );
    assert_eq!(
        service.reconcile_one(device, &member, Some(&fake)).await,
        Outcome::Done
    );
    assert_eq!(service.status(device).await, Status::Enabled);
    let (initial, initial_hint, mode) = service.status_with_hint(device).await;
    assert_eq!(initial, Status::Enabled);
    assert_eq!(mode, Some(false));
    assert_eq!(
        service.set_fcm_approval_actions(device, true).await,
        Ok(Status::Pending)
    );
    assert_eq!(
        service.status_with_hint(device).await,
        (Status::Pending, None, Some(true))
    );
    assert!(service.current_delivery(device).await.is_none());
    drop(service);

    let service = Service::new(dir.path().to_path_buf());
    assert_eq!(
        service.reconcile_one(device, &member, Some(&fake)).await,
        Outcome::Done
    );
    assert_eq!(
        service.current_delivery(device).await.unwrap().generation(),
        2
    );
    assert_eq!(
        service.status_with_hint(device).await,
        (Status::Enabled, initial_hint.clone(), Some(true))
    );
    assert_eq!(
        service.set_fcm_approval_actions(device, false).await,
        Ok(Status::Pending)
    );
    assert!(service.current_delivery(device).await.is_none());
    assert_eq!(
        service.reconcile_one(device, &member, Some(&fake)).await,
        Outcome::Done
    );
    assert_eq!(
        service.status_with_hint(device).await,
        (Status::Enabled, initial_hint, Some(false))
    );
    let calls = fake.calls();
    assert!(matches!(
        calls.as_slice(),
        [
            Call::Register {
                version: 1,
                approval_actions: false,
                ..
            },
            Call::Register {
                version: 2,
                approval_actions: true,
                ..
            },
            Call::Register {
                version: 3,
                approval_actions: false,
                ..
            },
        ]
    ));
}

#[tokio::test]
async fn status_is_not_configured_while_push_is_off_or_the_file_is_unusable() {
    // With no file the host uses the built-in service: a phone is simply not
    // enrolled yet.
    let dir = state_dir();
    let service = Service::new(dir.path().to_path_buf());
    assert_eq!(service.status("phone-1").await, Status::Disabled);

    // Turned off by the operator: nothing is offered and nothing is written.
    let path = dir.path().join(host_config::FILE_NAME);
    fs::write(&path, r#"{"enabled":false}"#).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    assert_eq!(service.status("phone-1").await, Status::NotConfigured);
    assert_eq!(
        service
            .enable("phone-1", Provider::Apns, routing("routing-token-one"))
            .await,
        Ok(Status::NotConfigured)
    );
    assert!(!dir.path().join(enrollment::FILE_NAME).exists());
    fs::remove_file(&path).unwrap();

    // A present but unsafe file is the same refusal, and never an error the
    // rest of the settings service has to handle.
    write_config_with_mode(dir.path(), 0o644);
    assert_eq!(service.status("phone-1").await, Status::NotConfigured);
    assert_eq!(
        service
            .enable("phone-1", Provider::Fcm, routing("routing-token-two"))
            .await,
        Ok(Status::NotConfigured)
    );
    assert!(!dir.path().join(enrollment::FILE_NAME).exists());
}

#[tokio::test]
async fn an_open_notification_feed_cannot_keep_using_a_removed_relay() {
    let dir = state_dir();
    write_config(dir.path());
    let service = Service::new(dir.path().to_path_buf());
    let client = service.relay().await.unwrap();
    assert!(service.still_configured_for(&client).await);

    let path = dir.path().join(host_config::FILE_NAME);
    fs::remove_file(&path).unwrap();
    assert!(!service.still_configured_for(&client).await);

    write_config(dir.path());
    let replacement = URL_SAFE_NO_PAD.encode([8u8; 32]);
    let contents = fs::read_to_string(&path).unwrap();
    fs::write(&path, contents.replace(&credential(), &replacement)).unwrap();
    assert!(!service.still_configured_for(&client).await);
    assert!(
        service
            .still_configured_for(&service.relay().await.unwrap())
            .await
    );
}

#[tokio::test]
async fn enable_stays_pending_until_the_relay_confirms_the_exact_generation() {
    let dir = state_dir();
    write_config(dir.path());
    let service = Service::new(dir.path().to_path_buf());
    let devices = present(&["phone-1"]);
    let member = on_present(&devices);
    let fake = Fake::new([Ok(RegistrationStatus::Registered)], []);

    assert_eq!(
        service
            .enable("phone-1", Provider::Apns, routing("routing-token-one"))
            .await,
        Ok(Status::Pending)
    );
    assert_eq!(service.status("phone-1").await, Status::Pending);

    assert_eq!(
        service.reconcile_one("phone-1", &member, Some(&fake)).await,
        Outcome::Done
    );
    assert_eq!(service.status("phone-1").await, Status::Enabled);
    let calls = fake.calls();
    assert_eq!(calls.len(), 1);
    match &calls[0] {
        Call::Register {
            provider,
            token,
            version,
            ..
        } => {
            assert_eq!(*provider, Provider::Apns);
            assert_eq!(*token, routing("routing-token-one"));
            assert_eq!(*version, 1);
        }
        _ => panic!("expected a registration"),
    }
}

#[tokio::test]
async fn routing_hint_survives_token_rotation_and_changes_after_reenrollment() {
    let dir = state_dir();
    write_config(dir.path());
    let service = Service::new(dir.path().to_path_buf());
    let member = |_: &str| true;
    let fake = Fake::new([], []);
    let phone = "phone-1";

    assert_eq!(
        service.status_with_hint(phone).await,
        (Status::Disabled, None, None)
    );
    service
        .enable(phone, Provider::Apns, routing("routing-token-one"))
        .await
        .unwrap();
    assert_eq!(
        service.status_with_hint(phone).await,
        (Status::Pending, None, None)
    );
    assert_eq!(
        service.reconcile_one(phone, &member, Some(&fake)).await,
        Outcome::Done
    );
    let (status, hint, actions) = service.status_with_hint(phone).await;
    assert_eq!(status, Status::Enabled);
    assert_eq!(actions, None);
    let hint = hint.unwrap();
    assert_eq!(hint.len(), 43);

    service
        .enable(phone, Provider::Apns, routing("routing-token-two"))
        .await
        .unwrap();
    assert_eq!(
        service.status_with_hint(phone).await,
        (Status::Pending, None, None)
    );
    assert_eq!(
        service.reconcile_one(phone, &member, Some(&fake)).await,
        Outcome::Done
    );
    assert_eq!(
        service.status_with_hint(phone).await,
        (Status::Enabled, Some(hint.clone()), None)
    );

    assert_eq!(service.disable(phone).await, Ok(Status::Disabled));
    assert_eq!(
        service.status_with_hint(phone).await,
        (Status::Disabled, None, None)
    );
    assert_eq!(
        service.reconcile_one(phone, &member, Some(&fake)).await,
        Outcome::Done
    );
    service
        .enable(phone, Provider::Apns, routing("routing-token-two"))
        .await
        .unwrap();
    assert_eq!(
        service.reconcile_one(phone, &member, Some(&fake)).await,
        Outcome::Done
    );
    let (status, new_hint, actions) = service.status_with_hint(phone).await;
    assert_eq!(status, Status::Enabled);
    assert_eq!(actions, None);
    assert_ne!(new_hint.unwrap(), hint);
}

#[tokio::test]
async fn disable_persists_a_token_free_revocation_before_any_relay_work() {
    let dir = state_dir();
    write_config(dir.path());
    let service = Service::new(dir.path().to_path_buf());
    let devices = present(&["phone-1"]);
    let member = on_present(&devices);
    let fake = Fake::new(
        [Ok(RegistrationStatus::Registered)],
        [Ok(RevocationStatus::Revoked)],
    );
    service
        .enable("phone-1", Provider::Apns, routing("routing-token-one"))
        .await
        .unwrap();
    service.reconcile_one("phone-1", &member, Some(&fake)).await;
    assert_eq!(service.status("phone-1").await, Status::Enabled);

    assert_eq!(service.disable("phone-1").await, Ok(Status::Disabled));
    // The local file is already ineligible: no routing token and no enabled
    // delivery, even though the relay has not been contacted yet.
    let stored = fs::read_to_string(dir.path().join(enrollment::FILE_NAME)).unwrap();
    assert!(!stored.contains("routing-token-one"));
    assert_eq!(fake.calls().len(), 1);
    assert_eq!(service.status("phone-1").await, Status::Disabled);

    assert_eq!(
        service.reconcile_one("phone-1", &member, Some(&fake)).await,
        Outcome::Done
    );
    match &fake.calls()[1] {
        Call::Revoke { version, .. } => assert_eq!(*version, 2),
        _ => panic!("expected a revocation"),
    }
    // The confirmed revocation removes the tombstone and frees the slot.
    let stored = fs::read_to_string(dir.path().join(enrollment::FILE_NAME)).unwrap();
    assert!(!stored.contains("phone-1"));
    assert_eq!(service.status("phone-1").await, Status::Disabled);
}

#[tokio::test]
async fn a_removed_pairing_is_revoked_in_the_background_without_registering() {
    let dir = state_dir();
    write_config(dir.path());
    let service = Service::new(dir.path().to_path_buf());
    let devices = present(&["phone-1"]);
    let member = on_present(&devices);
    let fake = Fake::new(
        [Ok(RegistrationStatus::Registered)],
        [Ok(RevocationStatus::Revoked)],
    );
    service
        .enable("phone-1", Provider::Fcm, routing("routing-token-one"))
        .await
        .unwrap();
    service.reconcile_one("phone-1", &member, Some(&fake)).await;
    assert_eq!(service.status("phone-1").await, Status::Enabled);

    devices.lock().unwrap().clear();
    assert_eq!(
        service.reconcile_one("phone-1", &member, Some(&fake)).await,
        Outcome::Done
    );
    let calls = fake.calls();
    assert_eq!(calls.len(), 2);
    assert!(matches!(calls[0], Call::Register { .. }));
    assert!(matches!(calls[1], Call::Revoke { .. }));
    assert_eq!(service.status("phone-1").await, Status::Disabled);
    assert!(service.devices().await.is_empty());
}

#[tokio::test]
async fn a_relay_timeout_is_never_treated_as_success() {
    let dir = state_dir();
    write_config(dir.path());
    let service = Service::new(dir.path().to_path_buf());
    let devices = present(&["phone-1"]);
    let member = on_present(&devices);
    let fake = Fake::new(
        [Err(RelayError::Timeout), Ok(RegistrationStatus::Registered)],
        [],
    );
    service
        .enable("phone-1", Provider::Apns, routing("routing-token-one"))
        .await
        .unwrap();
    assert_eq!(
        service.reconcile_one("phone-1", &member, Some(&fake)).await,
        Outcome::Retry
    );
    assert_eq!(service.status("phone-1").await, Status::Pending);
    assert_eq!(
        service.reconcile_one("phone-1", &member, Some(&fake)).await,
        Outcome::Done
    );
    assert_eq!(service.status("phone-1").await, Status::Enabled);
}

#[tokio::test]
async fn a_pending_operation_survives_a_restart_and_is_retried() {
    let dir = state_dir();
    write_config(dir.path());
    {
        let service = Service::new(dir.path().to_path_buf());
        assert_eq!(
            service
                .enable("phone-1", Provider::Apns, routing("routing-token-one"))
                .await,
            Ok(Status::Pending)
        );
    }
    // A new process opens the file and finds the same pending generation.
    let service = Service::new(dir.path().to_path_buf());
    assert_eq!(service.status("phone-1").await, Status::Pending);
    let devices = present(&["phone-1"]);
    let member = on_present(&devices);
    let fake = Fake::new([Ok(RegistrationStatus::Registered)], []);
    assert_eq!(
        service.reconcile_one("phone-1", &member, Some(&fake)).await,
        Outcome::Done
    );
    assert_eq!(service.status("phone-1").await, Status::Enabled);
    match &fake.calls()[0] {
        Call::Register { version, .. } => assert_eq!(*version, 1),
        _ => panic!("expected a registration"),
    }
}

#[tokio::test]
async fn a_late_confirmation_never_overwrites_a_newer_operation() {
    let dir = state_dir();
    write_config(dir.path());
    let service = Arc::new(Service::new(dir.path().to_path_buf()));
    let devices = present(&["phone-1"]);
    let member = on_present(&devices);
    let fake = Arc::new(Fake::new(
        [Ok(RegistrationStatus::Registered)],
        Vec::<Result<RevocationStatus, RelayError>>::new(),
    ));
    let (release, paused) = oneshot::channel();
    fake.pause_next_registration(paused);

    service
        .enable("phone-1", Provider::Apns, routing("routing-token-one"))
        .await
        .unwrap();
    let task = {
        let service = service.clone();
        let devices = devices.clone();
        let fake = fake.clone();
        tokio::spawn(async move {
            let member = on_present(&devices);
            service
                .reconcile_one("phone-1", &member, Some(&*fake))
                .await
        })
    };
    // The first registration is in flight and paused at the relay.
    fake.started.notified().await;
    // A rotation starts a newer generation while the old answer is pending.
    service
        .enable("phone-1", Provider::Apns, routing("routing-token-two"))
        .await
        .unwrap();
    release.send(()).unwrap();
    assert_eq!(task.await.unwrap(), Outcome::Done);
    // The late "registered" answer belongs to generation 1 and settles
    // nothing; the rotation is still pending.
    assert_eq!(service.status("phone-1").await, Status::Pending);

    assert_eq!(
        service
            .reconcile_one("phone-1", &member, Some(&*fake))
            .await,
        Outcome::Done
    );
    assert_eq!(service.status("phone-1").await, Status::Enabled);
    let versions: Vec<u64> = fake
        .calls()
        .into_iter()
        .filter_map(|call| match call {
            Call::Register { version, .. } => Some(version),
            Call::Revoke { .. } => None,
        })
        .collect();
    assert_eq!(versions, vec![1, 2]);
}

#[tokio::test]
async fn a_removed_pairing_that_answered_registered_is_revoked_not_enabled() {
    let dir = state_dir();
    write_config(dir.path());
    let service = Service::new(dir.path().to_path_buf());
    let devices = present(&["phone-1"]);
    let member = on_present(&devices);
    let fake = Fake::new(Vec::new(), [Ok(RevocationStatus::Revoked)]);
    service
        .enable("phone-1", Provider::Apns, routing("routing-token-one"))
        .await
        .unwrap();

    // The register call observes the device as present, succeeds, and only
    // the post-answer membership check sees it gone.
    let calls = std::sync::atomic::AtomicUsize::new(0);
    // Present for the enqueue and registration checks, gone when the answer
    // comes back.
    let racing = |_device: &str| calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst) < 2;
    assert_eq!(
        service.reconcile_one("phone-1", &racing, Some(&fake)).await,
        Outcome::Retry
    );
    assert!(matches!(fake.calls().first(), Some(Call::Register { .. })));
    assert_eq!(service.status("phone-1").await, Status::Disabled);
    // The next pass, with the real registry now only knowing the removal,
    // sends the revocation instead of enabling delivery.
    assert_eq!(
        service.reconcile_one("phone-1", &member, Some(&fake)).await,
        Outcome::Done
    );
    assert!(matches!(fake.calls().get(1), Some(Call::Revoke { .. })));
}

#[test]
fn status_has_exactly_the_four_public_values() {
    assert_eq!(Status::NotConfigured.as_str(), "not_configured");
    assert_eq!(Status::Disabled.as_str(), "disabled");
    assert_eq!(Status::Pending.as_str(), "pending");
    assert_eq!(Status::Enabled.as_str(), "enabled");
}

#[tokio::test]
async fn an_unsynced_enrollment_is_an_error_and_is_settled_before_status() {
    let dir = state_dir();
    write_config(dir.path());
    let service = Service::new(dir.path().to_path_buf());
    let devices = present(&["phone-1"]);
    let member = on_present(&devices);

    // The replacement is visible but its directory entry is not known to be
    // durable. That is not success.
    enrollment::fail_directory_sync_for(&dir.path().join(enrollment::FILE_NAME));
    assert_eq!(
        service
            .enable("phone-1", Provider::Apns, routing("routing-token-one"))
            .await,
        Err(StateError::Unsettled)
    );

    // A later read re-persists first, so the pending record it reports is
    // durable rather than merely visible.
    assert_eq!(service.status("phone-1").await, Status::Pending);
    let fake = Fake::new([Ok(RegistrationStatus::Registered)], []);
    assert_eq!(
        service.reconcile_one("phone-1", &member, Some(&fake)).await,
        Outcome::Done
    );
    assert_eq!(service.status("phone-1").await, Status::Enabled);
}

#[tokio::test]
async fn an_unsynced_confirmation_is_retried_not_reported_as_enabled() {
    let dir = state_dir();
    write_config(dir.path());
    let service = Service::new(dir.path().to_path_buf());
    let devices = present(&["phone-1"]);
    let member = on_present(&devices);
    service
        .enable("phone-1", Provider::Fcm, routing("routing-token-one"))
        .await
        .unwrap();
    let fake = Fake::new([Ok(RegistrationStatus::Registered)], []);

    // The relay answered, but the confirmation file replacement is visible
    // without a directory sync. The pass must retry rather than claim Done.
    enrollment::fail_directory_sync_for(&dir.path().join(enrollment::FILE_NAME));
    assert_eq!(
        service.reconcile_one("phone-1", &member, Some(&fake)).await,
        Outcome::Retry
    );

    // The status read settles the visible confirmation before reporting it,
    // and a later pass has nothing left to send.
    assert_eq!(service.status("phone-1").await, Status::Enabled);
    assert_eq!(
        service.reconcile_one("phone-1", &member, Some(&fake)).await,
        Outcome::Done
    );
    assert_eq!(fake.calls().len(), 1);
}
