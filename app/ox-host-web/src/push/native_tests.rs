use super::*;
use crate::{
    push_relay::{
        self, InstallationId, Provider, RoutingToken,
        enrollment::{DeviceId, Store},
        service::Service,
    },
    state::State,
};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD as B64};
use ox_desk_core::runtime::{Billing, Route, Runtime};
use p256::ecdsa::{Signature, SigningKey, signature::Signer};
use p256::elliptic_curve::rand_core::OsRng;
use serde_json::json;
use std::{
    collections::VecDeque,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
};
use tokio::sync::{mpsc, watch};

fn state_dir() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(
        dir.path(),
        std::os::unix::fs::PermissionsExt::from_mode(0o700),
    )
    .unwrap();
    dir
}

fn paired_phone(state: &mut State, label: &str) -> String {
    paired_device(state, label, DeviceClass::Phone)
}

fn paired_device(state: &mut State, label: &str, class: DeviceClass) -> String {
    let key = SigningKey::random(&mut OsRng);
    let public = B64.encode(key.verifying_key().to_encoded_point(false).as_bytes());
    let invite = state.invite(crate::admin::Grants::DEVICE).unwrap();
    let code = invite.url.split_once("#pair=").unwrap().1;
    let signature: Signature = key.sign(code.as_bytes());
    let cookie = state
        .pair(
            code,
            &public,
            &B64.encode(signature.to_bytes()),
            label,
            class,
        )
        .unwrap();
    state.identity(&cookie).unwrap()
}

#[test]
fn preferences_survive_restart_and_apply_only_to_the_paired_device() {
    let dir = state_dir();
    let (first, second) = {
        let mut state = State::load(dir.path()).unwrap();
        state
            .set_iroh(Some(format!("iroh://{}", "c".repeat(64))))
            .unwrap();
        let first = paired_phone(&mut state, "First");
        let second = paired_phone(&mut state, "Second");
        let old = state.push_preferences(&first, None).unwrap();
        assert_eq!(old.preferences, Preferences::default());
        let finished = PreferenceEdit {
            event: Preference::Finished,
            value: false,
        };
        state.push_preferences(&first, Some(finished)).unwrap();
        let master = |value| PreferenceEdit {
            event: Preference::Enabled,
            value,
        };
        state.push_preferences(&first, Some(master(false))).unwrap();
        assert!(!state.allows_push(&first, Event::Session(NotificationKind::Approval)));
        state.push_preferences(&first, Some(master(true))).unwrap();
        (first, second)
    };
    let state = crate::state::State::load(dir.path()).unwrap();
    assert!(state.allows_push(&first, Event::Session(NotificationKind::Approval)));
    assert!(!state.allows_push(&first, Event::Session(NotificationKind::Finished)));
    assert!(state.allows_push(&second, Event::Session(NotificationKind::Finished)));
    assert!(!state.allows_push(&second, Event::GoalReached));
}

#[test]
fn fcm_session_alerts_defaults_off_for_old_preferences() {
    let old: Preferences = serde_json::from_str(
        r#"{"enabled":true,"approval":true,"question":true,"finished":true,"goal_reached":false,"failed":true}"#,
    )
    .unwrap();
    assert!(!old.fcm_session_alerts);
    assert_eq!(
        serde_json::to_value(Preferences::default()).unwrap()["fcm_session_alerts"],
        false
    );
}

#[test]
fn only_a_paired_phone_can_write_the_fcm_session_alert_opt_in() {
    let dir = state_dir();
    let mut state = State::load(dir.path()).unwrap();
    state
        .set_iroh(Some(format!("iroh://{}", "c".repeat(64))))
        .unwrap();
    let phone = paired_phone(&mut state, "Phone");
    let initial = state.push_preferences(&phone, None).unwrap();
    assert!(!initial.preferences.fcm_session_alerts);
    state
        .push_preferences(
            &phone,
            Some(PreferenceEdit {
                event: Preference::FcmSessionAlerts,
                value: true,
            }),
        )
        .unwrap();
    assert!(
        state
            .push_preferences(&phone, None)
            .unwrap()
            .preferences
            .fcm_session_alerts
    );
    assert!(state.allows_fcm_session_alerts(&phone));

    let desktop = paired_device(&mut state, "Desktop", DeviceClass::Desktop);
    assert_eq!(
        state
            .push_preferences(
                &desktop,
                Some(PreferenceEdit {
                    event: Preference::FcmSessionAlerts,
                    value: true,
                }),
            )
            .unwrap_err()
            .kind(),
        std::io::ErrorKind::PermissionDenied
    );
    assert!(!state.allows_fcm_session_alerts(&desktop));
    // The existing per-event choices keep their existing write path.
    state
        .push_preferences(
            &desktop,
            Some(PreferenceEdit {
                event: Preference::Enabled,
                value: false,
            }),
        )
        .unwrap();
}

fn app(dir: &Path, state: State, service: Arc<Service>) -> App {
    App {
        jobs: None,
        moves: None,
        state: Arc::new(std::sync::Mutex::new(state)),
        host: Arc::new(dir.join("unused.sock")),
        slots: Arc::new(tokio::sync::Semaphore::new(1)),
        inventory: Default::default(),
        discovered: Default::default(),
        terminals: Default::default(),
        shells: Default::default(),
        push_relay: Some(service),
    }
}

fn enroll_active(dir: &Path, device: &str, token: &str) -> InstallationId {
    enroll_active_provider(dir, device, token, Provider::Apns)
}

fn enroll_active_provider(
    dir: &Path,
    device: &str,
    token: &str,
    provider: Provider,
) -> InstallationId {
    let mut store = Store::open(dir).unwrap();
    let device = DeviceId::new(device).unwrap();
    store
        .enroll(&device, provider, &RoutingToken::new(token).unwrap())
        .unwrap();
    let pending = store.pending_registration(&device).unwrap();
    store
        .confirm_registration(&device, pending.installation_id(), pending.generation())
        .unwrap();
    store.view(&device).unwrap().installation_id().clone()
}

fn enroll_pending(dir: &Path, device: &str, token: &str) {
    let mut store = Store::open(dir).unwrap();
    store
        .enroll(
            &DeviceId::new(device).unwrap(),
            Provider::Fcm,
            &RoutingToken::new(token).unwrap(),
        )
        .unwrap();
}

type Callback = Box<dyn Fn(&Notification) + Send>;

struct Queue {
    calls: Mutex<Vec<Notification>>,
    session_calls: Mutex<Vec<SessionNotification>>,
    results: Mutex<VecDeque<Result<QueueStatus, push_relay::Error>>>,
    session_results: Mutex<VecDeque<Result<QueueStatus, push_relay::Error>>>,
    on_call: Mutex<Option<Callback>>,
    lifetime: Duration,
    /// A stateless worker, which has copy for session events.
    sessions: bool,
    /// The setting moved to a stateless worker since the feed opened.
    sessions_after_refresh: bool,
    refreshed: AtomicUsize,
}

impl Queue {
    fn new() -> Self {
        Self {
            calls: Mutex::new(Vec::new()),
            session_calls: Mutex::new(Vec::new()),
            results: Mutex::new(VecDeque::new()),
            session_results: Mutex::new(VecDeque::new()),
            on_call: Mutex::new(None),
            lifetime: Duration::from_secs(600),
            sessions: false,
            sessions_after_refresh: false,
            refreshed: AtomicUsize::new(0),
        }
    }

    fn stateless() -> Self {
        Self {
            sessions: true,
            ..Self::new()
        }
    }

    fn failing(result: push_relay::Error) -> Self {
        let queue = Self::new();
        queue.results.lock().unwrap().push_back(Err(result));
        queue
    }

    /// A credentialed relay from before typed session alerts: the capability
    /// read refuses the typed send.
    fn durable_without_session_alerts() -> Self {
        let queue = Self::new();
        queue
            .session_results
            .lock()
            .unwrap()
            .push_back(Err(push_relay::Error::SessionAlertsUnavailable));
        queue
    }

    fn on_call(&self, callback: impl Fn(&Notification) + Send + 'static) {
        *self.on_call.lock().unwrap() = Some(Box::new(callback));
    }

    fn calls(&self) -> Vec<Notification> {
        self.calls.lock().unwrap().clone()
    }

    fn session_calls(&self) -> Vec<SessionNotification> {
        self.session_calls.lock().unwrap().clone()
    }
}

impl QueueRelay for Queue {
    fn lifetime(&self) -> Duration {
        self.lifetime
    }

    fn session_events(&self) -> bool {
        self.sessions || self.refreshed.load(Ordering::SeqCst) > 0 && self.sessions_after_refresh
    }

    fn refresh<'a>(&'a self) -> Pin<Box<dyn Future<Output = ()> + Send + 'a>> {
        self.refreshed.fetch_add(1, Ordering::SeqCst);
        Box::pin(async {})
    }

    fn queue<'a>(
        &'a self,
        notification: &'a Notification,
    ) -> Pin<Box<dyn Future<Output = Result<QueueStatus, push_relay::Error>> + Send + 'a>> {
        self.calls.lock().unwrap().push(notification.clone());
        if let Some(callback) = self.on_call.lock().unwrap().as_ref() {
            callback(notification);
        }
        let result = self
            .results
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or(Ok(QueueStatus::Queued));
        Box::pin(async move { result })
    }

    fn queue_session<'a>(
        &'a self,
        notification: &'a SessionNotification,
    ) -> Pin<Box<dyn Future<Output = Result<QueueStatus, push_relay::Error>> + Send + 'a>> {
        self.session_calls
            .lock()
            .unwrap()
            .push(notification.clone());
        let result = self
            .session_results
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or(Ok(QueueStatus::Queued));
        Box::pin(async move { result })
    }
}

async fn wait_for_calls(queue: &Queue, count: usize) -> Vec<Notification> {
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if queue.calls.lock().unwrap().len() >= count {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("expected a native enqueue");
    queue.calls()
}

fn fixture_scope() -> Scope {
    Scope {
        project: "/p".into(),
        route: Route {
            runtime: Runtime::Claude,
            billing: Billing::Subscription,
        },
    }
}

fn reference() -> String {
    let token = "1a".repeat(16);
    crate::approval_ref::ask_ref(&token).unwrap()
}

#[test]
fn native_alerts_follow_the_same_phone_scope_rule_as_a_tap_lookup() {
    let dir = state_dir();
    let state = State::load(dir.path()).unwrap();
    let service = Arc::new(Service::new(dir.path().to_path_buf()));
    let app = app(dir.path(), state, service);
    let claude = Route {
        runtime: Runtime::Claude,
        billing: Billing::Subscription,
    };
    let access = bridge::Access::for_phone(
        [PathBuf::from("/p")].into_iter().collect(),
        [claude.clone()].into_iter().collect(),
    );
    let token = "0a".repeat(16);
    let deliver = |scope: serde_json::Value| -> Vec<NativeAsk> {
        let frame = json!({
            "type": "delta",
            "cursor": {"epoch": "e", "seq": 1},
            "scope": scope,
            "changes": [
                {"kind": "notification", "thread": "t", "title": "Fix login", "event": "approval"},
                {"kind": "asks", "asks": [{"thread": "t", "token": token, "questions": []}]}
            ]
        });
        let (Some(_), native) = notices_native(
            &serde_json::to_vec(&frame).unwrap(),
            None,
            &mut ActiveAsks::default(),
            |scope| access.reachable(&app, scope),
        )
        .unwrap() else {
            panic!("expected a delta")
        };
        native
    };
    // An advertised project and route is addressed.
    assert_eq!(
        deliver(
            json!({"project": "/p", "route": {"runtime": "claude", "billing": "subscription"}})
        )
        .len(),
        1
    );
    // OpenCode runs on an API route and is addressed like one.
    assert_eq!(
        deliver(
            json!({"project": "/p", "route": {"runtime": "opencode", "billing": {"api": "sonnet"}}})
        )
        .len(),
        1
    );
    // It has no subscription route, so a host never advertises one.
    assert!(
        deliver(
            json!({"project": "/p", "route": {"runtime": "opencode", "billing": "subscription"}})
        )
        .is_empty()
    );
    // A project the host did not advertise is not addressed.
    assert!(
        deliver(
            json!({"project": "/other", "route": {"runtime": "claude", "billing": "subscription"}})
        )
        .is_empty()
    );
    // A discovered scope is addressed even when the Hello predates it.
    app.discovered.lock().unwrap().insert(Scope {
        project: "/discovered".into(),
        route: Route {
            runtime: Runtime::Codex,
            billing: Billing::Subscription,
        },
    });
    assert_eq!(
        deliver(json!({"project": "/discovered", "route": {"runtime": "codex", "billing": "subscription"}}))
            .len(),
        1
    );
}

#[tokio::test]
async fn a_project_added_after_the_notification_feed_opens_remains_reachable() {
    let dir = state_dir();
    let state = State::load(dir.path()).unwrap();
    let service = Arc::new(Service::new(dir.path().to_path_buf()));
    let app = app(dir.path(), state, service);
    let listener = tokio::net::UnixListener::bind(&*app.host).unwrap();
    let added = Scope {
        project: "/new-project".into(),
        ..fixture_scope()
    };
    let host_scope = added.clone();
    let host = tokio::spawn(async move {
        let hello = |projects| Server::Hello {
            version: VERSION,
            capabilities: vec![],
            projects,
            routes: vec![host_scope.route.clone()],
            host: None,
        };
        let (first, _) = listener.accept().await.unwrap();
        let (reader, mut writer) = first.into_split();
        let mut reader = BufReader::new(reader);
        let mut buf = Vec::new();
        let request = bridge::line(&mut reader, &mut buf).await.unwrap();
        assert!(matches!(
            serde_json::from_slice::<Client>(&request).unwrap(),
            Client::Hello { .. }
        ));
        bridge::write(&mut writer, &hello(vec!["/p".into()]))
            .await
            .unwrap();
        let request = bridge::line(&mut reader, &mut buf).await.unwrap();
        assert!(matches!(
            serde_json::from_slice::<Client>(&request).unwrap(),
            Client::Subscribe { scope: None, .. }
        ));
        bridge::write(
            &mut writer,
            &json!({
                "type": "delta",
                "cursor": {"epoch": "e", "seq": 1},
                "scope": host_scope,
                "changes": [
                    {"kind": "asks", "asks": [{"thread": "t", "token": "0a".repeat(16)}]}
                ]
            }),
        )
        .await
        .unwrap();
        let (fresh, _) = listener.accept().await.unwrap();
        let (reader, mut writer) = fresh.into_split();
        let request = bridge::line(&mut BufReader::new(reader), &mut buf)
            .await
            .unwrap();
        assert!(matches!(
            serde_json::from_slice::<Client>(&request).unwrap(),
            Client::Hello { .. }
        ));
        bridge::write(
            &mut writer,
            &hello(vec!["/p".into(), host_scope.project.clone()]),
        )
        .await
        .unwrap();
    });
    let (native, mut native_rx) = mpsc::channel(1);
    let feed_app = app.clone();
    let feed = tokio::spawn(async move {
        notifications(&feed_app, &mut None, &native, &mut ActiveAsks::default()).await
    });
    let ask = tokio::time::timeout(Duration::from_secs(2), native_rx.recv())
        .await
        .expect("the old Hello must not drop a fresh approval")
        .unwrap();
    assert_eq!(ask.scope, added);
    assert!(ask.live());
    assert!(native_scope_reachable(app, ask.scope).await);
    host.await.unwrap();
    feed.abort();
}

#[test]
fn native_alerts_are_derived_only_from_exact_live_engine_tokens() {
    let token = "0a".repeat(16);
    let frame = json!({
        "type": "delta",
        "cursor": {"epoch": "e", "seq": 1},
        "scope": {"project": "/p", "route": {"runtime": "claude", "billing": "subscription"}},
        "changes": [
            {"kind": "notification", "thread": "t", "title": "Fix login", "event": "approval"},
            {"kind": "asks", "asks": [{"thread": "t", "token": token, "questions": []}]}
        ]
    });
    let mut asks = ActiveAsks::default();
    let (Some(_), native) = notices_native(
        &serde_json::to_vec(&frame).unwrap(),
        None,
        &mut asks,
        |_| true,
    )
    .unwrap() else {
        panic!("expected a delta")
    };
    assert_eq!(native.len(), 1);
    assert_eq!(
        native[0].reference,
        crate::approval_ref::ask_ref(&token).unwrap()
    );
    assert!(native[0].live());

    // A question is the other native kind, with the same exact derivation.
    let question = json!({
        "type": "delta",
        "cursor": {"epoch": "e", "seq": 1},
        "scope": {"project": "/p", "route": {"runtime": "claude", "billing": "subscription"}},
        "changes": [
            {"kind": "notification", "thread": "t", "title": "Fix login", "event": "question"},
            {"kind": "asks", "asks": [{"thread": "t", "token": token, "questions": [{"question": "private"}]}]}
        ]
    });
    let (_, native) = notices_native(
        &serde_json::to_vec(&question).unwrap(),
        None,
        &mut ActiveAsks::default(),
        |_| true,
    )
    .unwrap();
    assert_eq!(native.len(), 1);
    assert_eq!(
        native[0].reference,
        crate::approval_ref::ask_ref(&token).unwrap()
    );

    // A draft approval uses the same live token, without a thread id.
    let draft = json!({
        "type": "delta",
        "cursor": {"epoch": "e", "seq": 1},
        "scope": {"project": "/p", "route": {"runtime": "codex", "billing": "subscription"}},
        "changes": [{"kind": "asks", "asks": [{"id": "ox-yolo-draft", "token": token, "questions": []}]}]
    });
    let (_, native) = notices_native(
        &serde_json::to_vec(&draft).unwrap(),
        None,
        &mut ActiveAsks::default(),
        |_| true,
    )
    .unwrap();
    assert_eq!(native.len(), 1);
    assert!(crate::approval_ref::matches(&token, &native[0].reference));

    // A token outside the native format cannot produce a notification.
    let legacy = json!({
        "type": "delta",
        "cursor": {"epoch": "e", "seq": 1},
        "scope": {"project": "/p", "route": {"runtime": "codex", "billing": "subscription"}},
        "changes": [
            {"kind": "notification", "thread": "t", "title": "Fix login", "event": "approval"},
            {"kind": "asks", "asks": [{"thread": "t", "token": "private-token", "questions": []}]}
        ]
    });
    let (Some(_), native) = notices_native(
        &serde_json::to_vec(&legacy).unwrap(),
        None,
        &mut ActiveAsks::default(),
        |_| true,
    )
    .unwrap() else {
        panic!("expected a delta")
    };
    assert!(native.is_empty());

    // A snapshot is current state, not a new event, so it never queues alerts.
    let snapshot = json!({
        "type": "snapshot",
        "cursor": {"epoch": "e", "seq": 9},
        "scopes": [{
            "scope": {"project": "/p", "route": {"runtime": "claude", "billing": "subscription"}},
            "asks": [{"thread": "t", "token": token, "questions": []}]
        }]
    });
    let (Some(_), native) = notices_native(
        &serde_json::to_vec(&snapshot).unwrap(),
        None,
        &mut ActiveAsks::default(),
        |_| true,
    )
    .unwrap() else {
        panic!("expected a snapshot")
    };
    assert!(native.is_empty());
}

#[test]
fn a_request_held_for_the_parent_is_announced_when_the_hold_lifts() {
    let token = "0a".repeat(16);
    let scope = json!({"project": "/p", "route": {"runtime": "claude", "billing": "subscription"}});
    let mut asks = ActiveAsks::default();
    let frame = |seq: u64, asks: serde_json::Value| {
        serde_json::to_vec(&json!({
            "type": "delta",
            "cursor": {"epoch": "e", "seq": seq},
            "scope": scope.clone(),
            "changes": [{"kind": "asks", "asks": asks}],
        }))
        .unwrap()
    };
    // The host lists the request but holds its alert for the parent agent.
    let (Some(_), native) = notices_native(
        &frame(
            1,
            json!([{"thread": "t", "token": token, "questions": [], "held_for_parent": true}]),
        ),
        None,
        &mut asks,
        |_| true,
    )
    .unwrap() else {
        panic!("expected a delta")
    };
    assert!(native.is_empty(), "a held request is not an alert");

    // The grace ended and the host re-lists the request unheld.
    let (Some(_), native) = notices_native(
        &frame(
            2,
            json!([{
                "thread": "t", "token": token, "questions": [], "held_for_parent": false,
                "choices": ["Allow once", "Deny"], "lock_screen": {"allow_once": 0, "deny": 1}
            }]),
        ),
        None,
        &mut asks,
        |_| true,
    )
    .unwrap() else {
        panic!("expected a delta")
    };
    assert_eq!(native.len(), 1, "the lifted hold alerts once");
    assert_eq!(
        native[0].reference,
        crate::approval_ref::ask_ref(&token).unwrap()
    );
    assert_eq!(
        native[0].lock_screen,
        Some(LockScreenDecisions {
            allow_once: 0,
            deny: 1
        })
    );
    assert!(native[0].live());

    // A later listing of the same unheld token does not alert again.
    let (_, native) = notices_native(
        &frame(
            3,
            json!([{"thread": "t", "token": token, "questions": [], "held_for_parent": false}]),
        ),
        None,
        &mut asks,
        |_| true,
    )
    .unwrap();
    assert!(native.is_empty());
}

#[test]
fn a_request_held_for_the_parent_that_disappears_raises_no_alert() {
    let token = "0a".repeat(16);
    let scope = json!({"project": "/p", "route": {"runtime": "claude", "billing": "subscription"}});
    let mut asks = ActiveAsks::default();
    let frame = |seq: u64, asks: serde_json::Value| {
        serde_json::to_vec(&json!({
            "type": "delta",
            "cursor": {"epoch": "e", "seq": seq},
            "scope": scope.clone(),
            "changes": [{"kind": "asks", "asks": asks}],
        }))
        .unwrap()
    };
    let (_, native) = notices_native(
        &frame(
            1,
            json!([{"thread": "t", "token": token, "questions": [], "held_for_parent": true}]),
        ),
        None,
        &mut asks,
        |_| true,
    )
    .unwrap();
    assert!(native.is_empty());
    // The parent answered before the grace ended, so the listing is empty.
    let (_, native) = notices_native(&frame(2, json!([])), None, &mut asks, |_| true).unwrap();
    assert!(native.is_empty());
}

#[test]
fn an_unheld_request_alerts_when_listed() {
    let token = "0a".repeat(16);
    let frame = json!({
        "type": "delta",
        "cursor": {"epoch": "e", "seq": 1},
        "scope": {"project": "/p", "route": {"runtime": "claude", "billing": "subscription"}},
        "changes": [{"kind": "asks", "asks": [{
            "thread": "t", "token": token, "questions": [], "held_for_parent": false
        }]}]
    });
    let mut asks = ActiveAsks::default();
    let (_, native) = notices_native(
        &serde_json::to_vec(&frame).unwrap(),
        None,
        &mut asks,
        |_| true,
    )
    .unwrap();
    assert_eq!(native.len(), 1);
    assert!(native[0].live());
}

#[tokio::test]
async fn native_sender_queues_one_generic_alert_for_each_live_phone_only() {
    let dir = state_dir();
    let mut state = State::load(dir.path()).unwrap();
    state
        .set_iroh(Some(format!("iroh://{}", "c".repeat(64))))
        .unwrap();
    let phone = paired_phone(&mut state, "Phone");
    let installation = enroll_active(dir.path(), &phone, "routing-token-phone");
    // Enrolled and confirmed, but no longer a paired device.
    enroll_active(dir.path(), "removed-phone", "routing-token-removed");
    // Enrolled but the relay has not confirmed the generation.
    enroll_pending(dir.path(), "pending-phone", "routing-token-pending");

    let service = Arc::new(Service::new(dir.path().to_path_buf()));
    let app = app(dir.path(), state, service.clone());
    let queue = Arc::new(Queue::new());
    let (tx, rx) = mpsc::channel(8);
    let (keep, done) = watch::channel(());
    let task = tokio::spawn(native_notifications(
        app,
        service,
        queue.clone() as Arc<dyn QueueRelay>,
        rx,
        |_, _| std::future::ready(true),
    ));
    let reference = reference();
    tx.send(NativeAsk {
        scope: fixture_scope(),
        reference: reference.clone(),
        lock_screen: None,
        session: None,
        event: Event::Session(NotificationKind::Approval),
        goal: false,
        done: Some(done),
    })
    .await
    .unwrap();

    let calls = wait_for_calls(&queue, 1).await;
    // Give a wrong second send a chance to appear.
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(queue.calls().len(), 1);
    assert_eq!(calls[0].installation_id(), &installation);
    assert_eq!(calls[0].event_ref(), &EventRef::new(&reference).unwrap());
    assert_eq!(calls[0].registration_version(), Some(1));
    let now = epoch_ms();
    assert!(calls[0].expires_at() > now);
    assert!(calls[0].expires_at() <= now + NATIVE_TTL.as_millis() as i64);

    drop(keep);
    drop(tx);
    task.await.unwrap();
}

#[tokio::test]
async fn a_rotation_keeps_the_installation_id_and_moves_the_generation() {
    let dir = state_dir();
    let phone = "phone-1";
    let installation = enroll_active(dir.path(), phone, "routing-token-one");
    let service = Service::new(dir.path().to_path_buf());
    let candidates = service.active_deliveries().await;
    assert_eq!(candidates.len(), 1);
    assert_eq!(candidates[0].installation_id, installation);
    assert_eq!(candidates[0].generation, 1);

    let mut store = Store::open(dir.path()).unwrap();
    let device = DeviceId::new(phone).unwrap();
    store
        .enroll(
            &device,
            Provider::Apns,
            &RoutingToken::new("routing-token-two").unwrap(),
        )
        .unwrap();
    let pending = store.pending_registration(&device).unwrap();
    assert_eq!(pending.installation_id(), &installation);
    store
        .confirm_registration(&device, pending.installation_id(), pending.generation())
        .unwrap();

    // A fresh service reads the rotated file; the installation id is unchanged
    // and only the generation distinguishes the binding.
    let rotated = Service::new(dir.path().to_path_buf());
    let delivery = rotated.current_delivery(phone).await.unwrap();
    let (id, generation) = (delivery.installation_id(), delivery.generation());
    assert_eq!(id, &installation);
    assert_eq!(generation, 2);
    assert_ne!(generation, candidates[0].generation);
}

#[tokio::test]
async fn native_sender_rechecks_the_pairing_immediately_before_each_send() {
    let dir = state_dir();
    let mut state = State::load(dir.path()).unwrap();
    state
        .set_iroh(Some(format!("iroh://{}", "c".repeat(64))))
        .unwrap();
    let first = paired_phone(&mut state, "First");
    let second = paired_phone(&mut state, "Second");
    let first_installation = enroll_active(dir.path(), &first, "routing-token-first");
    enroll_active(dir.path(), &second, "routing-token-second");

    let service = Arc::new(Service::new(dir.path().to_path_buf()));
    let app = app(dir.path(), state, service.clone());
    let queue = Arc::new(Queue::new());
    {
        let app = app.clone();
        let first = first.clone();
        let second = second.clone();
        queue.on_call(move |notification| {
            // Revoke the other phone while the first send is in progress.
            let mut state = app.state.lock().unwrap();
            let other = if notification.installation_id() == &first_installation {
                second.clone()
            } else {
                first.clone()
            };
            if state.alive(&other) {
                state.revoke(&other).unwrap();
            }
        });
    }
    let (tx, rx) = mpsc::channel(8);
    let (keep, done) = watch::channel(());
    let task = tokio::spawn(native_notifications(
        app,
        service,
        queue.clone() as Arc<dyn QueueRelay>,
        rx,
        |_, _| std::future::ready(true),
    ));
    tx.send(NativeAsk {
        scope: fixture_scope(),
        reference: reference(),
        lock_screen: None,
        session: None,
        event: Event::Session(NotificationKind::Approval),
        goal: false,
        done: Some(done),
    })
    .await
    .unwrap();
    wait_for_calls(&queue, 1).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(queue.calls().len(), 1);
    drop(keep);
    drop(tx);
    task.await.unwrap();
}

#[tokio::test]
async fn cancelled_asks_are_not_sent_and_a_failed_enqueue_is_not_retried() {
    let dir = state_dir();
    let mut state = State::load(dir.path()).unwrap();
    state
        .set_iroh(Some(format!("iroh://{}", "c".repeat(64))))
        .unwrap();
    let phone = paired_phone(&mut state, "Phone");
    enroll_active(dir.path(), &phone, "routing-token-phone");
    let service = Arc::new(Service::new(dir.path().to_path_buf()));
    let app = app(dir.path(), state, service.clone());

    // A receiver whose sender is gone is already stale; nothing is queued.
    let queue = Arc::new(Queue::new());
    let (tx, rx) = mpsc::channel(8);
    let (gone, done) = watch::channel(());
    drop(gone);
    let task = tokio::spawn(native_notifications(
        app.clone(),
        service.clone(),
        queue.clone() as Arc<dyn QueueRelay>,
        rx,
        |_, _| std::future::ready(true),
    ));
    tx.send(NativeAsk {
        scope: fixture_scope(),
        reference: reference(),
        lock_screen: None,
        session: None,
        event: Event::Session(NotificationKind::Approval),
        goal: false,
        done: Some(done),
    })
    .await
    .unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(queue.calls().is_empty());
    drop(tx);
    task.await.unwrap();

    // A relay failure is final for this ask and phone: exactly one attempt.
    let queue = Arc::new(Queue::failing(push_relay::Error::Internal));
    let (tx, rx) = mpsc::channel(8);
    let (keep, done) = watch::channel(());
    let task = tokio::spawn(native_notifications(
        app,
        service,
        queue.clone() as Arc<dyn QueueRelay>,
        rx,
        |_, _| std::future::ready(true),
    ));
    tx.send(NativeAsk {
        scope: fixture_scope(),
        reference: reference(),
        lock_screen: None,
        session: None,
        event: Event::Session(NotificationKind::Approval),
        goal: false,
        done: Some(done),
    })
    .await
    .unwrap();
    wait_for_calls(&queue, 1).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(queue.calls().len(), 1);
    drop(keep);
    drop(tx);
    task.await.unwrap();
}

struct BlockingQueue {
    calls: AtomicUsize,
}

impl QueueRelay for BlockingQueue {
    fn lifetime(&self) -> Duration {
        Duration::from_secs(600)
    }

    fn queue<'a>(
        &'a self,
        _notification: &'a Notification,
    ) -> Pin<Box<dyn Future<Output = Result<QueueStatus, push_relay::Error>> + Send + 'a>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { std::future::pending::<Result<QueueStatus, push_relay::Error>>().await })
    }
}

#[tokio::test]
async fn an_answered_ask_cancels_an_in_flight_enqueue() {
    let dir = state_dir();
    let mut state = State::load(dir.path()).unwrap();
    state
        .set_iroh(Some(format!("iroh://{}", "c".repeat(64))))
        .unwrap();
    let phone = paired_phone(&mut state, "Phone");
    enroll_active(dir.path(), &phone, "routing-token-phone");
    let service = Arc::new(Service::new(dir.path().to_path_buf()));
    let app = app(dir.path(), state, service.clone());

    let queue = Arc::new(BlockingQueue {
        calls: AtomicUsize::new(0),
    });
    let (tx, rx) = mpsc::channel(8);
    let (keep, done) = watch::channel(());
    let task = tokio::spawn(native_notifications(
        app,
        service,
        queue.clone() as Arc<dyn QueueRelay>,
        rx,
        |_, _| std::future::ready(true),
    ));
    tx.send(NativeAsk {
        scope: fixture_scope(),
        reference: reference(),
        lock_screen: None,
        session: None,
        event: Event::Session(NotificationKind::Approval),
        goal: false,
        done: Some(done),
    })
    .await
    .unwrap();
    tokio::time::timeout(Duration::from_secs(2), async {
        while queue.calls.load(Ordering::SeqCst) == 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("expected the enqueue to start");
    // Answering the ask drops the in-flight enqueue instead of retrying it.
    drop(keep);
    drop(tx);
    tokio::time::timeout(Duration::from_secs(2), task)
        .await
        .expect("an answered ask must not leave the sender blocked")
        .unwrap();
    assert_eq!(queue.calls.load(Ordering::SeqCst), 1);
}

#[test]
fn an_alert_leaves_the_worker_a_margin_for_a_fast_host_clock() {
    // `MAX_LIFETIME_MS` in mobile-push-worker/src/worker.js.
    let worker_limit = Duration::from_secs(10 * 60);
    assert!(NATIVE_TTL + Duration::from_secs(60) <= worker_limit);
}

#[test]
fn native_expiry_is_short_and_inside_the_client_lifetime() {
    for (lifetime, expected) in [
        (Duration::from_secs(24 * 60 * 60), NATIVE_TTL),
        (Duration::from_secs(5), Duration::from_secs(5)),
    ] {
        let before = epoch_ms();
        let expiry = native_expiry(NATIVE_TTL, lifetime).unwrap();
        let after = epoch_ms();
        let ttl_ms = expected.as_millis() as i64;
        // The wall clock can advance before native_expiry reads it.
        assert!((before + ttl_ms..=after + ttl_ms).contains(&expiry));
    }
}

#[test]
fn a_finished_or_failed_session_is_a_native_event_that_nothing_answers() {
    let frame = |seq: u64, event: &str, goal: bool| {
        serde_json::to_vec(&json!({
            "type": "delta",
            "cursor": {"epoch": "e", "seq": seq},
            "scope": {"project": "/p", "route": {"runtime": "claude", "billing": "subscription"}},
            "changes": [
                {"kind": "notification", "thread": "t", "title": "Fix login", "event": event, "goal_reached": goal}
            ]
        }))
        .unwrap()
    };
    let mut asks = ActiveAsks::default();
    let mut native = Vec::new();
    for (seq, event, goal) in [
        (1, "finished", true),
        (2, "failed", true),
        (3, "finished", false),
    ] {
        let (Some(_), mut added) =
            notices_native(&frame(seq, event, goal), None, &mut asks, |_| true).unwrap()
        else {
            panic!("expected a delta")
        };
        assert_eq!(added.len(), 1);
        native.append(&mut added);
    }
    assert_eq!(native[0].event, Event::Session(NotificationKind::Finished));
    assert!(native[0].goal);
    assert_eq!(native[1].event, Event::Session(NotificationKind::Failed));
    // Only a finished session can have reached its goal.
    assert!(!native[1].goal);
    assert!(!native[2].goal);
    for event in &native {
        assert!(event.done.is_none());
        assert!(event.live());
        assert_eq!(event.session.as_deref(), Some("t"));
        assert!(EventRef::new(&event.reference).is_ok());
        // Validate the canonical opaque format. Short substrings of a title
        // can occur by chance in a random base64url reference.
        assert!(session_alert::reference_suffix(&event.reference).is_some());
    }
    // The same thread at another feed position is another event.
    assert_ne!(native[0].reference, native[2].reference);

    // An unreachable scope produces no native event.
    let (_, native) =
        notices_native(&frame(4, "finished", false), None, &mut asks, |_| false).unwrap();
    assert!(native.is_empty());
}

#[tokio::test]
async fn a_sent_session_alert_resolves_for_its_recipient_on_the_exact_live_route() {
    let dir = state_dir();
    let mut state = State::load(dir.path()).unwrap();
    state
        .set_iroh(Some(format!("iroh://{}", "c".repeat(64))))
        .unwrap();
    let phone = paired_phone(&mut state, "Phone");
    let other = paired_phone(&mut state, "Other phone");
    enroll_active(dir.path(), &phone, "routing-token-phone");
    let service = Arc::new(Service::new(dir.path().to_path_buf()));
    let app = app(dir.path(), state, service.clone());
    let listener = tokio::net::UnixListener::bind(&*app.host).unwrap();
    let scope = fixture_scope();
    let reply_scope = scope.clone();
    let host = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let (reader, mut writer) = stream.into_split();
        let mut reader = BufReader::new(reader);
        let hello = bridge::line(&mut reader, &mut Vec::new()).await.unwrap();
        assert!(matches!(
            serde_json::from_slice::<Client>(&hello).unwrap(),
            Client::Hello { .. }
        ));
        bridge::write(
            &mut writer,
            &Server::Hello {
                version: VERSION,
                capabilities: vec![],
                projects: vec![reply_scope.project],
                routes: vec![reply_scope.route],
                host: None,
            },
        )
        .await
        .unwrap();
    });
    let reference = session_alert::new_reference().unwrap();
    let suffix = session_alert::reference_suffix(&reference)
        .unwrap()
        .to_owned();
    let queue = Arc::new(Queue::stateless());
    queue.on_call({
        let service = service.clone();
        let phone = phone.clone();
        let suffix = suffix.clone();
        move |_| {
            assert!(
                service
                    .session_alerts
                    .lock()
                    .unwrap()
                    .get(&phone, &suffix, epoch_ms())
                    .is_some(),
                "an alert can be tapped before the relay responds"
            );
        }
    });
    let (tx, rx) = mpsc::channel(1);
    tx.send(NativeAsk {
        scope: scope.clone(),
        reference,
        lock_screen: None,
        session: Some("thread-with-exact-route".into()),
        event: Event::Session(NotificationKind::Finished),
        goal: false,
        done: None,
    })
    .await
    .unwrap();
    drop(tx);
    native_notifications(app.clone(), service.clone(), queue.clone(), rx, |_, _| {
        std::future::ready(true)
    })
    .await;
    assert_eq!(queue.calls().len(), 1);
    let delivery_deadline = queue.calls()[0].expires_at();
    assert!(
        service
            .session_alerts
            .lock()
            .unwrap()
            .get(&phone, &suffix, delivery_deadline + 60 * 60 * 1000)
            .is_some(),
        "the notification is still on the phone after its delivery deadline"
    );
    assert!(
        lookup_session_alert(&app, &other, &suffix)
            .await
            .unwrap()
            .is_none()
    );
    let target = lookup_session_alert(&app, &phone, &suffix)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(target.scope, scope);
    assert_eq!(target.thread, "thread-with-exact-route");
    host.await.unwrap();
}

async fn kinds_sent(
    edits: &[(Preference, bool)],
    queue: Queue,
    events: Vec<(Event, bool)>,
) -> Vec<Option<push_relay::Kind>> {
    let dir = state_dir();
    let mut state = State::load(dir.path()).unwrap();
    state
        .set_iroh(Some(format!("iroh://{}", "c".repeat(64))))
        .unwrap();
    let phone = paired_phone(&mut state, "Phone");
    for (event, value) in edits {
        state
            .push_preferences(
                &phone,
                Some(PreferenceEdit {
                    event: *event,
                    value: *value,
                }),
            )
            .unwrap();
    }
    enroll_active(dir.path(), &phone, "routing-token-phone");
    let service = Arc::new(Service::new(dir.path().to_path_buf()));
    let app = app(dir.path(), state, service.clone());
    let queue = Arc::new(queue);
    let (tx, rx) = mpsc::channel(8);
    let task = tokio::spawn(native_notifications(
        app,
        service,
        queue.clone() as Arc<dyn QueueRelay>,
        rx,
        |_, _| std::future::ready(true),
    ));
    let mut keep = Vec::new();
    for (index, (event, goal)) in events.into_iter().enumerate() {
        let ask = matches!(
            event,
            Event::Session(NotificationKind::Approval | NotificationKind::Question)
        );
        let done = ask.then(|| {
            let (tx, rx) = watch::channel(());
            keep.push(tx);
            rx
        });
        tx.send(NativeAsk {
            scope: fixture_scope(),
            reference: format!("session-event-reference-{index}"),
            lock_screen: None,
            session: None,
            event,
            goal,
            done,
        })
        .await
        .unwrap();
    }
    // Closing the queue ends the sender once it has handled every event.
    drop(tx);
    task.await.unwrap();
    queue.calls().iter().map(Notification::kind).collect()
}

#[tokio::test]
async fn native_alerts_follow_the_phones_notification_preferences() {
    use push_relay::Kind;
    let finished = Event::Session(NotificationKind::Finished);
    let failed = Event::Session(NotificationKind::Failed);
    let approval = Event::Session(NotificationKind::Approval);
    let question = Event::Session(NotificationKind::Question);
    let all = || {
        vec![
            (approval, false),
            (question, false),
            (finished, true),
            (finished, false),
            (failed, false),
        ]
    };

    // The defaults: everything but the goal alert, so a finished session that
    // reached its goal is a finished alert.
    assert_eq!(
        kinds_sent(&[], Queue::stateless(), all()).await,
        [
            Kind::Approval,
            Kind::Question,
            Kind::Finished,
            Kind::Finished,
            Kind::Failed
        ]
        .map(Some)
    );
    // A phone that asked for goal alerts gets that one in place of finished.
    assert_eq!(
        kinds_sent(
            &[(Preference::GoalReached, true)],
            Queue::stateless(),
            all()
        )
        .await,
        [
            Kind::Approval,
            Kind::Question,
            Kind::GoalReached,
            Kind::Finished,
            Kind::Failed
        ]
        .map(Some)
    );
    // Goal alerts alone: a finished session that did not reach it is silent.
    assert_eq!(
        kinds_sent(
            &[
                (Preference::GoalReached, true),
                (Preference::Finished, false)
            ],
            Queue::stateless(),
            all()
        )
        .await,
        [
            Kind::Approval,
            Kind::Question,
            Kind::GoalReached,
            Kind::Failed
        ]
        .map(Some)
    );
    // Each kind can be turned off, approvals included.
    assert_eq!(
        kinds_sent(
            &[(Preference::Approval, false), (Preference::Failed, false)],
            Queue::stateless(),
            all()
        )
        .await,
        [Kind::Question, Kind::Finished, Kind::Finished].map(Some)
    );
    // The master switch silences all of them.
    assert_eq!(
        kinds_sent(&[(Preference::Enabled, false)], Queue::stateless(), all()).await,
        []
    );
}

#[tokio::test]
async fn a_relay_with_a_credential_is_sent_asks_only() {
    use push_relay::Kind;
    let kinds = kinds_sent(
        &[(Preference::GoalReached, true)],
        Queue::new(),
        vec![
            (Event::Session(NotificationKind::Finished), true),
            (Event::Session(NotificationKind::Failed), false),
            (Event::Session(NotificationKind::Approval), false),
        ],
    )
    .await;
    assert_eq!(kinds, [Some(Kind::Approval)]);
}

#[tokio::test]
async fn durable_fcm_session_alerts_need_the_opt_in_and_send_exact_typed_routes() {
    use push_relay::{Kind, SessionKind};

    let dir = state_dir();
    let mut state = State::load(dir.path()).unwrap();
    state
        .set_iroh(Some(format!("iroh://{}", "c".repeat(64))))
        .unwrap();
    let first = paired_phone(&mut state, "First");
    let second = paired_phone(&mut state, "Second");
    let off = paired_phone(&mut state, "Off");
    let apple = paired_phone(&mut state, "Apple");
    let first_installation =
        enroll_active_provider(dir.path(), &first, "routing-token-first", Provider::Fcm);
    let second_installation =
        enroll_active_provider(dir.path(), &second, "routing-token-second", Provider::Fcm);
    let off_installation =
        enroll_active_provider(dir.path(), &off, "routing-token-off", Provider::Fcm);
    let apple_installation =
        enroll_active_provider(dir.path(), &apple, "routing-token-apple", Provider::Apns);
    // The new opt-in is explicit and per phone. The APNs phone sets it too, to
    // show that a durable APNs session path sends nothing.
    for device in [&first, &second, &apple] {
        state
            .push_preferences(
                device,
                Some(PreferenceEdit {
                    event: Preference::FcmSessionAlerts,
                    value: true,
                }),
            )
            .unwrap();
    }
    // Only the second phone asked for goal alerts.
    state
        .push_preferences(
            &second,
            Some(PreferenceEdit {
                event: Preference::GoalReached,
                value: true,
            }),
        )
        .unwrap();

    let service = Arc::new(Service::new(dir.path().to_path_buf()));
    let app = app(dir.path(), state, service.clone());
    // No credential session events: this fake is a durable relay.
    let queue = Arc::new(Queue::new());
    let (tx, rx) = mpsc::channel(8);
    let task = tokio::spawn(native_notifications(
        app,
        service,
        queue.clone() as Arc<dyn QueueRelay>,
        rx,
        |_, _| std::future::ready(true),
    ));

    let goal_reference = session_alert::new_reference().unwrap();
    let failed_reference = session_alert::new_reference().unwrap();
    let finished_reference = session_alert::new_reference().unwrap();
    tx.send(NativeAsk {
        scope: fixture_scope(),
        reference: goal_reference.clone(),
        lock_screen: None,
        session: Some("goal-thread".into()),
        event: Event::Session(NotificationKind::Finished),
        goal: true,
        done: None,
    })
    .await
    .unwrap();
    tx.send(NativeAsk {
        scope: fixture_scope(),
        reference: failed_reference.clone(),
        lock_screen: None,
        session: Some("failed-thread".into()),
        event: Event::Session(NotificationKind::Failed),
        goal: false,
        done: None,
    })
    .await
    .unwrap();
    tx.send(NativeAsk {
        scope: fixture_scope(),
        reference: finished_reference.clone(),
        lock_screen: None,
        session: Some("finished-thread".into()),
        event: Event::Session(NotificationKind::Finished),
        goal: false,
        done: None,
    })
    .await
    .unwrap();
    // An approval on the same feed keeps the ordinary wire.
    let approval_reference = reference();
    let (keep, done) = watch::channel(());
    tx.send(NativeAsk {
        scope: fixture_scope(),
        reference: approval_reference,
        lock_screen: None,
        session: None,
        event: Event::Session(NotificationKind::Approval),
        goal: false,
        done: Some(done),
    })
    .await
    .unwrap();
    drop(tx);
    task.await.unwrap();

    let sessions = queue.session_calls();
    assert_eq!(sessions.len(), 6, "two opted-in FCM phones, three events");
    let find = |installation: &InstallationId, reference: &str| {
        sessions
            .iter()
            .find(|session| {
                session.installation_id() == installation
                    && session.event_ref() == &SessionRef::new(reference).unwrap()
            })
            .unwrap()
    };
    assert_eq!(
        find(&first_installation, &goal_reference).kind(),
        SessionKind::Finished
    );
    assert_eq!(
        find(&second_installation, &goal_reference).kind(),
        SessionKind::GoalReached
    );
    assert_eq!(
        find(&first_installation, &failed_reference).kind(),
        SessionKind::Failed
    );
    assert_eq!(
        find(&second_installation, &failed_reference).kind(),
        SessionKind::Failed
    );
    assert_eq!(
        find(&first_installation, &finished_reference).kind(),
        SessionKind::Finished
    );
    assert_eq!(
        find(&second_installation, &finished_reference).kind(),
        SessionKind::Finished
    );
    for session in &sessions {
        assert_eq!(session.registration_version(), 1);
        assert!(session.expires_at() > epoch_ms());
        assert!(
            session.expires_at() <= epoch_ms() + NATIVE_TTL.as_millis() as i64,
            "a session alert stays inside its local lifetime"
        );
    }
    assert!(
        !sessions
            .iter()
            .any(|session| session.installation_id() == &off_installation),
        "a phone without the opt-in gets no durable session alert"
    );
    assert!(
        !sessions
            .iter()
            .any(|session| session.installation_id() == &apple_installation),
        "a durable APNs enrollment gets no session alert"
    );

    // The approval went out on the existing queue path to every active
    // enrollment, including the phone without the new opt-in.
    let approvals = queue.calls();
    assert_eq!(approvals.len(), 4);
    for installation in [
        &first_installation,
        &second_installation,
        &off_installation,
        &apple_installation,
    ] {
        assert!(
            approvals.iter().any(
                |notification| notification.installation_id() == installation
                    && notification.kind() == Some(Kind::Approval)
            ),
            "the approval keeps the ordinary wire for every active enrollment"
        );
    }
    drop(keep);
}

#[tokio::test]
async fn durable_fcm_session_alerts_send_nothing_when_off_or_unsupported() {
    let dir = state_dir();
    let mut state = State::load(dir.path()).unwrap();
    state
        .set_iroh(Some(format!("iroh://{}", "c".repeat(64))))
        .unwrap();
    let off = paired_phone(&mut state, "Off");
    let apple = paired_phone(&mut state, "Apple");
    enroll_active_provider(dir.path(), &off, "routing-token-off", Provider::Fcm);
    enroll_active_provider(dir.path(), &apple, "routing-token-apple", Provider::Apns);
    // Only the APNs phone opts in; the FCM phone keeps the default of false.
    state
        .push_preferences(
            &apple,
            Some(PreferenceEdit {
                event: Preference::FcmSessionAlerts,
                value: true,
            }),
        )
        .unwrap();

    let service = Arc::new(Service::new(dir.path().to_path_buf()));
    let feed_app = app(dir.path(), state, service.clone());
    let queue = Arc::new(Queue::new());
    let (tx, rx) = mpsc::channel(8);
    let task = tokio::spawn(native_notifications(
        feed_app,
        service,
        queue.clone() as Arc<dyn QueueRelay>,
        rx,
        |_, _| std::future::ready(true),
    ));
    tx.send(NativeAsk {
        scope: fixture_scope(),
        reference: session_alert::new_reference().unwrap(),
        lock_screen: None,
        session: Some("thread".into()),
        event: Event::Session(NotificationKind::Finished),
        goal: false,
        done: None,
    })
    .await
    .unwrap();
    drop(tx);
    task.await.unwrap();
    assert!(queue.session_calls().is_empty());
    assert!(
        queue.calls().is_empty(),
        "a session event never uses the approval wire"
    );

    // A relay that does not advertise session alerts refuses the typed send.
    // The host drops it instead of falling back to the approval body.
    let dir = state_dir();
    let mut state = State::load(dir.path()).unwrap();
    state
        .set_iroh(Some(format!("iroh://{}", "c".repeat(64))))
        .unwrap();
    let phone = paired_phone(&mut state, "Phone");
    enroll_active_provider(dir.path(), &phone, "routing-token-phone", Provider::Fcm);
    state
        .push_preferences(
            &phone,
            Some(PreferenceEdit {
                event: Preference::FcmSessionAlerts,
                value: true,
            }),
        )
        .unwrap();
    let service = Arc::new(Service::new(dir.path().to_path_buf()));
    let feed_app = app(dir.path(), state, service.clone());
    let queue = Arc::new(Queue::durable_without_session_alerts());
    let (tx, rx) = mpsc::channel(8);
    let task = tokio::spawn(native_notifications(
        feed_app,
        service,
        queue.clone() as Arc<dyn QueueRelay>,
        rx,
        |_, _| std::future::ready(true),
    ));
    tx.send(NativeAsk {
        scope: fixture_scope(),
        reference: session_alert::new_reference().unwrap(),
        lock_screen: None,
        session: Some("thread".into()),
        event: Event::Session(NotificationKind::Finished),
        goal: false,
        done: None,
    })
    .await
    .unwrap();
    drop(tx);
    task.await.unwrap();
    assert_eq!(queue.session_calls().len(), 1);
    assert!(
        queue.calls().is_empty(),
        "an unsupported relay is never sent the approval body"
    );
}

#[tokio::test]
async fn a_service_changed_while_the_feed_is_open_decides_the_next_session_event() {
    use push_relay::Kind;
    // The feed opened on a relay with a credential; the operator then chose
    // a stateless worker. The first finished session is already sent.
    let queue = Queue {
        sessions_after_refresh: true,
        ..Queue::new()
    };
    let kinds = kinds_sent(
        &[],
        queue,
        vec![(Event::Session(NotificationKind::Finished), false)],
    )
    .await;
    assert_eq!(kinds, [Some(Kind::Finished)]);
}

/// Run one native alert through the sender and report, per enqueue, whether
/// it asked the worker for the fixed lock-screen approval actions.
async fn approval_action_requests(
    lock_screen: Option<LockScreenDecisions>,
    event: Event,
    opt_in: bool,
    provider: Provider,
    queue: Queue,
) -> Vec<bool> {
    let dir = state_dir();
    let mut state = State::load(dir.path()).unwrap();
    state
        .set_iroh(Some(format!("iroh://{}", "c".repeat(64))))
        .unwrap();
    let phone = paired_phone(&mut state, "Phone");
    let apns_opt_in = provider == Provider::Apns && opt_in;
    assert_eq!(
        state.approval_actions(&phone, Some(apns_opt_in)).unwrap(),
        Some(apns_opt_in)
    );
    if provider == Provider::Fcm && opt_in {
        let mut store = Store::open(dir.path()).unwrap();
        let device = DeviceId::new(&phone).unwrap();
        let token = RoutingToken::new("routing-token-phone").unwrap();
        store
            .enroll_with_approval_actions(&device, provider, &token, true)
            .unwrap();
        let pending = store.pending_registration(&device).unwrap();
        store
            .confirm_registration(&device, pending.installation_id(), pending.generation())
            .unwrap();
    } else {
        enroll_active_provider(dir.path(), &phone, "routing-token-phone", provider);
    }
    let service = Arc::new(Service::new(dir.path().to_path_buf()));
    let app = app(dir.path(), state, service.clone());
    let queue = Arc::new(queue);
    let (tx, rx) = mpsc::channel(8);
    // Keeping the sender alive means nothing answers the ask.
    let (keep, done) = watch::channel(());
    let task = tokio::spawn(native_notifications(
        app,
        service,
        queue.clone() as Arc<dyn QueueRelay>,
        rx,
        |_, _| std::future::ready(true),
    ));
    tx.send(NativeAsk {
        scope: fixture_scope(),
        reference: reference(),
        lock_screen,
        session: None,
        event,
        goal: false,
        done: Some(done),
    })
    .await
    .unwrap();
    drop(tx);
    task.await.unwrap();
    drop(keep);
    queue
        .calls()
        .iter()
        .map(Notification::requests_approval_actions)
        .collect()
}

#[tokio::test]
async fn only_an_opted_in_approval_on_a_supported_relay_asks_for_lock_screen_actions() {
    let pair = LockScreenDecisions {
        allow_once: 0,
        deny: 1,
    };
    let approval = Event::Session(NotificationKind::Approval);
    let question = Event::Session(NotificationKind::Question);
    assert_eq!(
        approval_action_requests(
            Some(pair),
            approval,
            true,
            Provider::Apns,
            Queue::stateless()
        )
        .await,
        [true]
    );
    assert_eq!(
        approval_action_requests(Some(pair), approval, true, Provider::Fcm, Queue::new()).await,
        [true]
    );
    for (lock_screen, event, opt_in, provider, queue) in [
        (
            Some(pair),
            approval,
            false,
            Provider::Apns,
            Queue::stateless(),
        ),
        (None, approval, true, Provider::Apns, Queue::stateless()),
        (
            Some(pair),
            question,
            true,
            Provider::Apns,
            Queue::stateless(),
        ),
        (
            Some(pair),
            approval,
            true,
            Provider::Fcm,
            Queue::stateless(),
        ),
        (Some(pair), approval, true, Provider::Apns, Queue::new()),
        (Some(pair), approval, false, Provider::Fcm, Queue::new()),
        (None, approval, true, Provider::Fcm, Queue::new()),
        (Some(pair), question, true, Provider::Fcm, Queue::new()),
    ] {
        assert_eq!(
            approval_action_requests(lock_screen, event, opt_in, provider, queue).await,
            [false]
        );
    }
}

#[test]
fn only_the_frames_own_two_decision_questionless_pair_reaches_the_native_ask() {
    let token = "0a".repeat(16);
    let ask = |choices: serde_json::Value, questions: serde_json::Value, lock_screen| {
        let frame = json!({
            "type": "delta",
            "cursor": {"epoch": "e", "seq": 1},
            "scope": {"project": "/p", "route": {"runtime": "claude", "billing": "subscription"}},
            "changes": [{"kind": "asks", "asks": [{
                "thread": "t",
                "token": token,
                "choices": choices,
                "questions": questions,
                "lock_screen": lock_screen,
            }]}]
        });
        let (_, native) = notices_native(
            &serde_json::to_vec(&frame).unwrap(),
            None,
            &mut ActiveAsks::default(),
            |_| true,
        )
        .unwrap();
        native.into_iter().next().and_then(|ask| ask.lock_screen)
    };
    let pair = json!({"allow_once": 0, "deny": 1});
    let two = json!(["Allow once", "Deny"]);
    assert_eq!(
        ask(two.clone(), json!([]), pair.clone()),
        Some(LockScreenDecisions {
            allow_once: 0,
            deny: 1
        })
    );
    // A third choice, a question or a repeated decision cannot inherit it.
    assert_eq!(
        ask(
            json!(["Allow once", "Deny", "Cancel"]),
            json!([]),
            pair.clone()
        ),
        None
    );
    assert_eq!(
        ask(two.clone(), json!([{"question": "private"}]), pair.clone()),
        None
    );
    assert_eq!(
        ask(two, json!([]), json!({"allow_once": 0, "deny": 0})),
        None
    );
}

struct ActionableSender {
    app: App,
    phone: String,
    #[allow(dead_code)]
    dir: tempfile::TempDir,
}

/// A paired, opted-in phone with one active APNs enrollment.
async fn actionable_parts() -> ActionableSender {
    let dir = state_dir();
    let mut state = State::load(dir.path()).unwrap();
    state
        .set_iroh(Some(format!("iroh://{}", "c".repeat(64))))
        .unwrap();
    let phone = paired_phone(&mut state, "Phone");
    assert_eq!(
        state.approval_actions(&phone, Some(true)).unwrap(),
        Some(true)
    );
    enroll_active(dir.path(), &phone, "routing-token-phone");
    let service = Arc::new(Service::new(dir.path().to_path_buf()));
    let app = app(dir.path(), state, service);
    ActionableSender { app, phone, dir }
}

/// Send one live, lock-screen eligible approval and return the sender task.
fn start_actionable(
    app: App,
    queue: Arc<Queue>,
) -> (tokio::task::JoinHandle<()>, watch::Sender<()>) {
    let service = app.push_relay.clone().unwrap();
    let (tx, rx) = mpsc::channel(8);
    let (keep, done) = watch::channel(());
    let task = tokio::spawn(native_notifications(
        app,
        service,
        queue.clone() as Arc<dyn QueueRelay>,
        rx,
        |_, _| std::future::ready(true),
    ));
    tx.try_send(NativeAsk {
        scope: fixture_scope(),
        reference: reference(),
        lock_screen: Some(LockScreenDecisions {
            allow_once: 0,
            deny: 1,
        }),
        session: None,
        event: Event::Session(NotificationKind::Approval),
        goal: false,
        done: Some(done),
    })
    .unwrap();
    (task, keep)
}

#[tokio::test]
async fn an_explicit_invalid_request_falls_back_once_to_the_ordinary_alert() {
    let parts = actionable_parts().await;
    let queue = Queue::stateless();
    queue
        .results
        .lock()
        .unwrap()
        .push_back(Err(push_relay::Error::ApprovalActionsUnsupported));
    let queue = Arc::new(queue);
    let (task, keep) = start_actionable(parts.app.clone(), queue.clone());
    let calls = wait_for_calls(&queue, 2).await;
    task.await.unwrap();
    drop(keep);
    assert_eq!(calls.len(), 2);
    assert!(calls[0].requests_approval_actions());
    assert!(!calls[1].requests_approval_actions());
    // The same alert, reference and kind; only the opt-in field is gone.
    assert_eq!(calls[0].event_ref(), calls[1].event_ref());
    assert_eq!(calls[0].kind(), calls[1].kind());
}

#[tokio::test]
async fn a_legacy_worker_can_fall_back_after_two_rate_limits() {
    let parts = actionable_parts().await;
    let queue = Arc::new(Queue::stateless());
    queue.results.lock().unwrap().extend([
        Err(push_relay::Error::RateLimited {
            retry_after: Some(Duration::ZERO),
        }),
        Err(push_relay::Error::RateLimited {
            retry_after: Some(Duration::ZERO),
        }),
        Err(push_relay::Error::ApprovalActionsUnsupported),
    ]);
    let (task, keep) = start_actionable(parts.app.clone(), queue.clone());
    let calls = wait_for_calls(&queue, 4).await;
    task.await.unwrap();
    drop(keep);
    assert!(
        calls[..3]
            .iter()
            .all(Notification::requests_approval_actions)
    );
    assert!(!calls[3].requests_approval_actions());
    assert_eq!(calls[0].event_ref(), calls[3].event_ref());
}

#[tokio::test]
async fn an_ambiguous_or_hard_failure_never_retries_without_the_approval_actions() {
    for error in [
        push_relay::Error::Timeout,
        push_relay::Error::Transport,
        push_relay::Error::NotDelivered,
    ] {
        let parts = actionable_parts().await;
        let queue = Queue::stateless();
        queue.results.lock().unwrap().push_back(Err(error.clone()));
        let queue = Arc::new(queue);
        let (task, keep) = start_actionable(parts.app.clone(), queue.clone());
        let calls = wait_for_calls(&queue, 1).await;
        task.await.unwrap();
        drop(keep);
        assert_eq!(calls.len(), 1, "{error:?}");
        assert!(calls[0].requests_approval_actions(), "{error:?}");
    }
}

#[tokio::test]
async fn an_opt_in_turned_off_between_attempts_sends_the_ordinary_alert() {
    let parts = actionable_parts().await;
    // The first attempt fails in a way the sender retries; the phone turns its
    // own action opt-in off before the second attempt.
    let queue = Queue::stateless();
    queue
        .results
        .lock()
        .unwrap()
        .push_back(Err(push_relay::Error::StoreUnavailable));
    let queue = Arc::new(queue);
    queue.on_call({
        let app = parts.app.clone();
        let phone = parts.phone.clone();
        move |_| {
            app.state
                .lock()
                .unwrap()
                .approval_actions(&phone, Some(false))
                .unwrap();
        }
    });
    let (task, keep) = start_actionable(parts.app.clone(), queue.clone());
    let calls = wait_for_calls(&queue, 2).await;
    task.await.unwrap();
    drop(keep);
    assert_eq!(calls.len(), 2);
    assert!(calls[0].requests_approval_actions());
    assert!(!calls[1].requests_approval_actions());
}

#[test]
fn non_alert_streaming_delta_advances_cursor_via_fast_path_without_dropping_alerts() {
    let scope = Scope {
        project: PathBuf::from("/work/repo"),
        route: Route::CODEX_SUBSCRIPTION,
    };
    let streaming_delta = ox_desk_core::host_protocol::Server::Delta {
        cursor: Cursor {
            epoch: "e1".into(),
            seq: 42,
        },
        scope: scope.clone(),
        changes: vec![ox_desk_core::host_protocol::Change::Append {
            thread: "t1".into(),
            turn: "u1".into(),
            id: "i1".into(),
            text: "streaming token chunk".into(),
            revision: 1,
            target: ox_desk_core::host_protocol::AppendTarget::Reply,
        }],
    };
    let bytes = serde_json::to_vec(&streaming_delta).unwrap();
    assert_eq!(
        fast_non_alert_delta_cursor(&bytes),
        Some(Cursor {
            epoch: "e1".into(),
            seq: 42,
        })
    );
    let mut asks = ActiveAsks::default();
    let (advanced, alerts) = notices_native(&bytes, None, &mut asks, |_| true).unwrap();
    assert_eq!(
        advanced,
        Some(Cursor {
            epoch: "e1".into(),
            seq: 42,
        })
    );
    assert!(alerts.is_empty());

    // Duplicate/older cursor is still suppressed on the fast path.
    let (dup, dup_alerts) = notices_native(&bytes, advanced.as_ref(), &mut asks, |_| true).unwrap();
    assert!(dup.is_none());
    assert!(dup_alerts.is_empty());

    // A delta carrying a notification bypasses the fast path and emits the alert.
    let notification_delta = ox_desk_core::host_protocol::Server::Delta {
        cursor: Cursor {
            epoch: "e1".into(),
            seq: 43,
        },
        scope,
        changes: vec![ox_desk_core::host_protocol::Change::Notification {
            thread: "t1".into(),
            title: "Done".into(),
            event: NotificationKind::Finished,
            goal_reached: false,
            detail: String::new(),
            approval: None,
        }],
    };
    let notif_bytes = serde_json::to_vec(&notification_delta).unwrap();
    assert!(fast_non_alert_delta_cursor(&notif_bytes).is_none());
    let (advanced2, alerts2) =
        notices_native(&notif_bytes, advanced.as_ref(), &mut asks, |_| true).unwrap();
    assert_eq!(
        advanced2,
        Some(Cursor {
            epoch: "e1".into(),
            seq: 43,
        })
    );
    assert_eq!(alerts2.len(), 1);
}
