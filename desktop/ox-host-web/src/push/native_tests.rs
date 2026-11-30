use super::*;
use crate::{
    push_relay::{
        self, InstallationId, Provider, RoutingToken,
        enrollment::{DeviceId, Store},
        service::Service,
    },
    state::State,
};
use ox_desk_core::runtime::{Billing, Route, Runtime};
use p256::ecdsa::{SigningKey, signature::Signer};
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
    let key = SigningKey::random(&mut OsRng);
    let public = B64.encode(key.verifying_key().to_encoded_point(false).as_bytes());
    let invite = state.invite(Some("me".into()), false).unwrap();
    let code = invite.url.split_once("#pair=").unwrap().1;
    let signature: Signature = key.sign(code.as_bytes());
    let cookie = state
        .pair(
            "me",
            code,
            &public,
            &B64.encode(signature.to_bytes()),
            label,
            DeviceClass::Phone,
        )
        .unwrap();
    state.identity("me", &cookie).unwrap()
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
        push_relay: Some(service),
    }
}

fn enroll_active(dir: &Path, device: &str, token: &str) -> InstallationId {
    let mut store = Store::open(dir).unwrap();
    let device = DeviceId::new(device).unwrap();
    store
        .enroll(&device, Provider::Apns, &RoutingToken::new(token).unwrap())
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
    results: Mutex<VecDeque<Result<QueueStatus, push_relay::Error>>>,
    on_call: Mutex<Option<Callback>>,
    lifetime: Duration,
}

impl Queue {
    fn new() -> Self {
        Self {
            calls: Mutex::new(Vec::new()),
            results: Mutex::new(VecDeque::new()),
            on_call: Mutex::new(None),
            lifetime: Duration::from_secs(600),
        }
    }

    fn failing(result: push_relay::Error) -> Self {
        let queue = Self::new();
        queue.results.lock().unwrap().push_back(Err(result));
        queue
    }

    fn on_call(&self, callback: impl Fn(&Notification) + Send + 'static) {
        *self.on_call.lock().unwrap() = Some(Box::new(callback));
    }

    fn calls(&self) -> Vec<Notification> {
        self.calls.lock().unwrap().clone()
    }
}

impl QueueRelay for Queue {
    fn lifetime(&self) -> Duration {
        self.lifetime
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
    let opencode = Route {
        runtime: Runtime::OpenCode,
        billing: Billing::Subscription,
    };
    let access = bridge::Access::for_phone(
        [PathBuf::from("/p")].into_iter().collect(),
        [claude.clone(), opencode.clone()].into_iter().collect(),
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
        let (Notices::Delta(_, _), native) = notices_native(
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
    // OpenCode is desktop-only even when it is advertised.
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
    let (browser, _browser_rx) = mpsc::channel(1);
    let (native, mut native_rx) = mpsc::channel(1);
    let feed_app = app.clone();
    let feed = tokio::spawn(async move {
        notifications(
            &feed_app,
            &mut None,
            &browser,
            Some(&native),
            &mut ActiveAsks::default(),
        )
        .await
    });
    let ask = tokio::time::timeout(Duration::from_secs(2), native_rx.recv())
        .await
        .expect("the old Hello must not drop a fresh approval")
        .unwrap();
    assert_eq!(ask.scope, added);
    assert!(ask_is_live(&ask.done));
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
    let (Notices::Delta(_, payloads), native) = notices_native(
        &serde_json::to_vec(&frame).unwrap(),
        None,
        &mut asks,
        |_| true,
    )
    .unwrap() else {
        panic!("expected a delta")
    };
    assert_eq!(payloads.len(), 1);
    assert_eq!(native.len(), 1);
    assert_eq!(
        native[0].reference,
        crate::approval_ref::ask_ref(&token).unwrap()
    );
    assert!(ask_is_live(&native[0].done));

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

    // The old browser path can still carry a token outside the native format.
    let legacy = json!({
        "type": "delta",
        "cursor": {"epoch": "e", "seq": 1},
        "scope": {"project": "/p", "route": {"runtime": "codex", "billing": "subscription"}},
        "changes": [
            {"kind": "notification", "thread": "t", "title": "Fix login", "event": "approval"},
            {"kind": "asks", "asks": [{"thread": "t", "token": "private-token", "questions": []}]}
        ]
    });
    let (Notices::Delta(_, payloads), native) = notices_native(
        &serde_json::to_vec(&legacy).unwrap(),
        None,
        &mut ActiveAsks::default(),
        |_| true,
    )
    .unwrap() else {
        panic!("expected a delta")
    };
    assert_eq!(payloads.len(), 1);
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
    let (Notices::Snapshot(_), native) = notices_native(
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

#[tokio::test]
async fn native_sender_queues_one_generic_alert_for_each_live_phone_only() {
    let dir = state_dir();
    let mut state = State::load(dir.path()).unwrap();
    state
        .set_origin(Some("https://test.tail.ts.net".into()), 0)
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
        done,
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
        .set_origin(Some("https://test.tail.ts.net".into()), 0)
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
        done,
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
        .set_origin(Some("https://test.tail.ts.net".into()), 0)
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
        done,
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
        done,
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
        .set_origin(Some("https://test.tail.ts.net".into()), 0)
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
        done,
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
fn native_watch_is_enabled_by_either_a_browser_or_a_relay() {
    assert!(!watch_needed(false, false));
    assert!(watch_needed(true, false));
    assert!(watch_needed(false, true));
    assert!(watch_needed(true, true));
}

#[test]
fn native_expiry_is_short_and_inside_the_client_lifetime() {
    for (lifetime, expected) in [
        (Duration::from_secs(600), NATIVE_TTL),
        (Duration::from_secs(5), Duration::from_secs(5)),
    ] {
        let before = epoch_ms();
        let expiry = native_expiry(lifetime).unwrap();
        let after = epoch_ms();
        let ttl_ms = expected.as_millis() as i64;
        // The wall clock can advance before native_expiry reads it.
        assert!((before + ttl_ms..=after + ttl_ms).contains(&expiry));
    }
}
