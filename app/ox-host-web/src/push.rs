pub(crate) mod terminal;

use crate::{
    admin::DeviceClass,
    bridge,
    push_relay::{
        self, EventRef, Notification, Provider, QueueStatus, SessionKind, SessionNotification,
        SessionRef, session_alert,
    },
    server::App,
};
use ox_desk_core::asks::LockScreenDecisions;
use ox_desk_core::host_protocol::{Client, Cursor, NotificationKind, Scope, Server, VERSION};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    future::Future,
    io,
    pin::Pin,
    sync::{Arc, Mutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::{
    io::BufReader,
    sync::{mpsc, watch},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Preferences {
    enabled: bool,
    approval: bool,
    question: bool,
    finished: bool,
    goal_reached: bool,
    failed: bool,
    /// An explicit per-phone opt-in for typed session alerts on a durable
    /// FCM relay. Off by default, and separate from the per-event switches.
    #[serde(default)]
    fcm_session_alerts: bool,
}
impl Default for Preferences {
    fn default() -> Self {
        Self {
            enabled: true,
            approval: true,
            question: true,
            finished: true,
            goal_reached: false,
            failed: true,
            fcm_session_alerts: false,
        }
    }
}
impl Preferences {
    pub(crate) fn alerts_enabled(&self) -> bool {
        self.enabled
            && (self.approval || self.question || self.finished || self.failed || self.goal_reached)
    }

    pub(crate) fn is_default(&self) -> bool {
        *self == Self::default()
    }

    pub(crate) fn set(&mut self, change: PreferenceEdit) {
        let value = match change.event {
            Preference::Enabled => &mut self.enabled,
            Preference::Approval => &mut self.approval,
            Preference::Question => &mut self.question,
            Preference::Finished => &mut self.finished,
            Preference::GoalReached => &mut self.goal_reached,
            Preference::Failed => &mut self.failed,
            Preference::FcmSessionAlerts => &mut self.fcm_session_alerts,
        };
        *value = change.value;
    }

    pub(crate) fn allows(&self, event: Event) -> bool {
        self.enabled
            && match event {
                Event::Session(NotificationKind::Approval) => self.approval,
                Event::Session(NotificationKind::Question) => self.question,
                Event::Session(NotificationKind::Finished) => self.finished,
                Event::Session(NotificationKind::Failed) => self.failed,
                Event::GoalReached => self.goal_reached,
            }
    }

    /// Whether this phone asked for typed session alerts through a durable
    /// FCM relay. The per-event choices still gate each kind.
    pub(crate) fn fcm_session_alerts(&self) -> bool {
        self.enabled && self.fcm_session_alerts
    }

    /// The stored per-phone opt-in itself, without the master switch. The
    /// dedicated setting reports what it saved, not whether the master switch
    /// currently silences it.
    pub(crate) fn stored_fcm_session_alerts(&self) -> bool {
        self.fcm_session_alerts
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Event {
    Session(NotificationKind),
    GoalReached,
}
impl Serialize for Event {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Session(kind) => kind.serialize(serializer),
            Self::GoalReached => serializer.serialize_str("goal_reached"),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Preference {
    Enabled,
    Approval,
    Question,
    Finished,
    GoalReached,
    Failed,
    FcmSessionAlerts,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PreferenceEdit {
    pub event: Preference,
    pub value: bool,
}

#[derive(Debug, Serialize)]
pub(crate) struct PreferenceState {
    pub preferences: Preferences,
    pub subscribed: bool,
}

/// Carry the exact scope for the local reachability check and an opaque relay reference.
struct NativeAsk {
    scope: Scope,
    reference: String,
    /// The exact allow-once/deny pair the host proved for this ask, when a
    /// lock-screen approval action may send it. Revalidated from the frame's
    /// own decisions and questions, so a third choice cannot inherit it.
    lock_screen: Option<LockScreenDecisions>,
    /// Only finished, failed and goal alerts open a session without an ask.
    session: Option<String>,
    /// What happened. A phone is sent it only if its preferences allow it.
    event: Event,
    /// A finished session that also reached its goal. A phone that asked for
    /// goal alerts gets that one in place of the finished alert.
    goal: bool,
    /// Closed when the ask is answered, replaced, or the feed reconnects.
    /// `None` for a session event, which nothing can answer.
    done: Option<watch::Receiver<()>>,
}

impl NativeAsk {
    fn live(&self) -> bool {
        self.done.as_ref().is_none_or(ask_is_live)
    }

    /// The event this phone is sent, if its preferences allow one.
    fn event_for(&self, app: &App, device: &str) -> Option<Event> {
        let state = app.state.lock().unwrap();
        if self.goal && state.allows_push(device, Event::GoalReached) {
            Some(Event::GoalReached)
        } else {
            state.allows_push(device, self.event).then_some(self.event)
        }
    }
}

fn native_kind(event: Event) -> push_relay::Kind {
    match event {
        Event::Session(NotificationKind::Approval) => push_relay::Kind::Approval,
        Event::Session(NotificationKind::Question) => push_relay::Kind::Question,
        Event::Session(NotificationKind::Finished) => push_relay::Kind::Finished,
        Event::Session(NotificationKind::Failed) => push_relay::Kind::Failed,
        Event::GoalReached => push_relay::Kind::GoalReached,
    }
}

/// The typed copy a durable FCM relay renders for a session event. An
/// approval or question is never a typed session.
fn durable_session_kind(event: Event) -> Option<SessionKind> {
    match event {
        Event::Session(NotificationKind::Finished) => Some(SessionKind::Finished),
        Event::Session(NotificationKind::Failed) => Some(SessionKind::Failed),
        Event::GoalReached => Some(SessionKind::GoalReached),
        _ => None,
    }
}

/// Whether any live phone could take this session as a typed durable FCM
/// alert. This is a local eligibility check, not the relay capability: the
/// client asks for that only when it actually sends.
fn has_fcm_session_target(
    app: &App,
    ask: &NativeAsk,
    candidates: &[crate::push_relay::service::ActiveDelivery],
) -> bool {
    candidates.iter().any(|target| {
        target.provider == Provider::Fcm
            && live_phone(app, &target.device)
            && ask.event_for(app, &target.device).is_some()
            && app
                .state
                .lock()
                .unwrap()
                .allows_fcm_session_alerts(&target.device)
    })
}

/// Resolves when the ask is answered. A session event is never answered.
async fn answered(done: Option<watch::Receiver<()>>) {
    match done {
        Some(mut done) => {
            let _ = done.changed().await;
        }
        None => std::future::pending().await,
    }
}

/// How long an alert may wait for a phone without a network. An approval is
/// blocking work, so it waits as long as the push worker allows; a tap on one
/// that was answered meanwhile is resolved by the signed lookup. The worker
/// refuses anything more than ten minutes ahead of its own clock, so this
/// leaves a minute for a host clock that runs fast. The relay client may
/// enforce a shorter bound; this is the cap.
const NATIVE_TTL: Duration = Duration::from_secs(9 * 60);
/// Bounded per-connection native queue. A full queue drops the alert.
const NATIVE_QUEUE: usize = 32;

enum RelayAlert {
    Ordinary(Notification),
    Session(SessionNotification),
}

/// The one relay operation this sender needs. The real implementation is
/// [`push_relay::Client`]; tests use a local fake with no network.
trait QueueRelay: Send + Sync {
    fn lifetime(&self) -> Duration;
    /// Whether the far end is a stateless worker: no registration at the far
    /// end and the route sent with each alert.
    fn stateless(&self) -> bool {
        self.session_events()
    }
    /// Whether the far end renders session events on the ordinary path.
    /// A durable relay carries sessions through its separately typed path.
    fn session_events(&self) -> bool {
        false
    }
    /// Follow a setting that changed since the last send, so the two answers
    /// above describe the service the next alert goes to.
    fn refresh<'a>(&'a self) -> Pin<Box<dyn Future<Output = ()> + Send + 'a>> {
        Box::pin(async {})
    }
    fn queue<'a>(
        &'a self,
        notification: &'a Notification,
    ) -> Pin<Box<dyn Future<Output = Result<QueueStatus, push_relay::Error>> + Send + 'a>>;
    /// A typed session enqueue at a durable relay. The real client asks the
    /// relay for its capability before every send and never falls back to the
    /// approval body. A relay that cannot carry the kind refuses here.
    fn queue_session<'a>(
        &'a self,
        notification: &'a SessionNotification,
    ) -> Pin<Box<dyn Future<Output = Result<QueueStatus, push_relay::Error>> + Send + 'a>> {
        let _ = notification;
        Box::pin(async { Err(push_relay::Error::SessionAlertsUnavailable) })
    }
}

struct ConfiguredQueueRelay {
    service: Arc<push_relay::service::Service>,
    /// The client for the setting last seen. The setting can change while
    /// the feed is open; each send follows the current one.
    client: Mutex<push_relay::Client>,
}

impl ConfiguredQueueRelay {
    /// The client for the current setting, or `None` while push is off.
    async fn current(&self) -> Option<push_relay::Client> {
        let client = self.client.lock().unwrap().clone();
        if self.service.still_configured_for(&client).await {
            return Some(client);
        }
        let client = self.service.relay().await?;
        *self.client.lock().unwrap() = client.clone();
        Some(client)
    }
}

impl QueueRelay for ConfiguredQueueRelay {
    fn lifetime(&self) -> Duration {
        self.client.lock().unwrap().max_notification_lifetime()
    }

    /// The credential is what decides this, not the session-event copy: a
    /// relay with a credential may also carry session events, but it holds
    /// the registration and is never sent the route.
    fn stateless(&self) -> bool {
        self.client.lock().unwrap().is_stateless()
    }

    fn session_events(&self) -> bool {
        self.client.lock().unwrap().is_stateless()
    }

    fn refresh<'a>(&'a self) -> Pin<Box<dyn Future<Output = ()> + Send + 'a>> {
        Box::pin(async move {
            self.current().await;
        })
    }

    fn queue<'a>(
        &'a self,
        notification: &'a Notification,
    ) -> Pin<Box<dyn Future<Output = Result<QueueStatus, push_relay::Error>> + Send + 'a>> {
        Box::pin(async move {
            let Some(client) = self.current().await else {
                return Err(push_relay::Error::Transport);
            };
            client.queue(notification).await
        })
    }

    fn queue_session<'a>(
        &'a self,
        notification: &'a SessionNotification,
    ) -> Pin<Box<dyn Future<Output = Result<QueueStatus, push_relay::Error>> + Send + 'a>> {
        Box::pin(async move {
            let Some(client) = self.current().await else {
                return Err(push_relay::Error::Transport);
            };
            client.queue_session(notification).await
        })
    }
}

/// `Ok(false)` is a live ask. A dropped sender means the ask was answered,
/// replaced by a newer ask token, or the feed reconnected.
fn ask_is_live(done: &watch::Receiver<()>) -> bool {
    matches!(done.has_changed(), Ok(false))
}

fn live_phone(app: &App, device: &str) -> bool {
    let state = app.state.lock().unwrap();
    state.alive(device) && state.device_class(device) == Some(DeviceClass::Phone)
}

/// Whether this phone currently allows notification decisions on its own
/// signed opt-in. Enrollment and the ordinary alert preferences are separate.
fn approval_actions_allowed(app: &App, device: &str) -> bool {
    app.state
        .lock()
        .unwrap()
        .approval_actions(device, None)
        .ok()
        .flatten()
        == Some(true)
}

/// Whether the host proved the fixed decision pair for this exact approval.
/// The relay also needs the canonical reference and pairing hint.
fn lock_screen_enqueue_eligible(
    event: Event,
    lock_screen: Option<LockScreenDecisions>,
    reference: &str,
    hint: &str,
) -> bool {
    event == Event::Session(NotificationKind::Approval)
        && lock_screen.is_some()
        && crate::approval_ref::is_ref(reference)
        && crate::approval_ref::is_ref(hint)
}

fn epoch_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis().min(i64::MAX as u128) as i64)
        .unwrap_or(0)
}

/// How often an open or idle feed looks for a change it is not told about.
const NATIVE_RECHECK: Duration = Duration::from_secs(30);

/// A relay client when native delivery has something to do: push is on and
/// at least one phone has an enrollment record. Push is on by default, so
/// without the second condition every host would hold a feed open.
async fn native_relay(
    service: Option<&push_relay::service::Service>,
) -> Option<push_relay::Client> {
    let service = service?;
    if service.devices().await.is_empty() {
        return None;
    }
    service.relay().await
}

/// The absolute expiry for one alert, never further ahead than the relay
/// client accepts and never shorter than one second.
fn native_expiry(ttl: Duration, lifetime: Duration) -> Option<i64> {
    let ttl = ttl.min(lifetime).max(Duration::from_secs(1));
    let millis = i64::try_from(ttl.as_millis()).ok()?;
    epoch_ms().checked_add(millis).filter(|at| *at > 0)
}

/// Queue one generic approval or question alert per durable, active, still
/// paired phone.
///
/// The enqueue body carries only the relay installation id, the opaque ask
/// reference and a short expiry. Titles, prompts, paths, threads, bearer
/// credentials and provider routing tokens never reach it. A stateless worker
/// has no registration to look the phone up in, so its body carries the
/// provider, the routing token and the pairing hint in place of the
/// installation id, and the kind of event. Such a worker is also sent
/// finished and failed sessions. A durable relay is sent a typed finished,
/// failed or goal alert only for an active confirmed FCM enrollment whose
/// phone explicitly opted in with `fcm_session_alerts`; every alert follows
/// the phone's own notification preferences. Retries are bounded by the alert
/// lifetime and recheck enrollment, the opt-in and the active ask before
/// another send.
async fn native_notifications<F>(
    app: App,
    service: Arc<crate::push_relay::service::Service>,
    relay: Arc<dyn QueueRelay>,
    mut rx: mpsc::Receiver<NativeAsk>,
    reachable: impl Fn(App, Scope) -> F,
) where
    F: Future<Output = bool>,
{
    while let Some(ask) = rx.recv().await {
        relay.refresh().await;
        if !ask.live() {
            continue;
        }
        let Ok(event_ref) = EventRef::new(&ask.reference) else {
            continue;
        };
        // A durable relay has copy only for an FCM phone that opted in. A
        // stateless worker keeps the existing session path below.
        let durable_session = ask.done.is_none() && !relay.session_events();
        // One enrollment snapshot serves both the local precheck and the send
        // loop below. A durable typed alert takes it before the reachability
        // probe; the legacy paths keep their existing read after it.
        let session_candidates = if durable_session {
            let candidates = service.active_deliveries().await;
            // Skip the host reachability probe when no local target could
            // take this typed alert. The relay's own capability is checked
            // only when an alert is actually sent.
            if !has_fcm_session_target(&app, &ask, &candidates) {
                continue;
            }
            Some(candidates)
        } else {
            None
        };
        // A project can appear after the cursor feed connects. Check a fresh
        // host hello here so waiting on reachability does not stall that feed.
        let reachable = tokio::select! { biased;
            _ = answered(ask.done.clone()) => false,
            reachable = reachable(app.clone(), ask.scope.clone()) => reachable,
        };
        if !reachable {
            continue;
        }
        // A durable session reuses the snapshot its precheck just read; the
        // other paths keep their existing read after the reachability probe.
        let candidates = match session_candidates {
            Some(candidates) => candidates,
            None => service.active_deliveries().await,
        };
        for target in candidates {
            if !live_phone(&app, &target.device) {
                continue;
            }
            // Re-read the enrollment immediately before the send. A rotation
            // keeps the installation id but moves the durable generation, so
            // both have to match.
            let Some(delivery) = service.current_delivery(&target.device).await else {
                continue;
            };
            let (current, generation) = (delivery.installation_id().clone(), delivery.generation());
            if current != target.installation_id || generation != target.generation {
                continue;
            }
            // Recheck the pairing right before the network request, and drop
            // it if the ask was answered meanwhile.
            if !live_phone(&app, &target.device) || !ask.live() {
                continue;
            }
            // Apply the phone’s stored event preferences.
            let Some(event) = ask.event_for(&app, &target.device) else {
                continue;
            };
            let session_kind = if durable_session {
                durable_session_kind(event)
            } else {
                None
            };
            if durable_session && session_kind.is_none() {
                continue;
            }
            // A typed session alert needs the explicit per-phone opt-in and
            // an FCM registration. APNs and an ordinary enrollment never take
            // this path.
            if durable_session
                && (delivery.provider() != Provider::Fcm
                    || !app
                        .state
                        .lock()
                        .unwrap()
                        .allows_fcm_session_alerts(&target.device))
            {
                continue;
            }
            let Some(expires_at) = native_expiry(NATIVE_TTL, relay.lifetime()) else {
                continue;
            };
            let mut alert = match session_kind {
                Some(kind) => {
                    let Ok(reference) = SessionRef::new(&ask.reference) else {
                        continue;
                    };
                    let Ok(notification) =
                        SessionNotification::new(current, reference, expires_at, kind, generation)
                    else {
                        continue;
                    };
                    RelayAlert::Session(notification)
                }
                None => {
                    let hint = current.routing_hint_v1();
                    let Ok(notification) =
                        Notification::new(current, event_ref.clone(), expires_at).and_then(
                            |notification| notification.with_registration_version(generation),
                        )
                    else {
                        continue;
                    };
                    // Only a stateless worker is sent the route; a relay with
                    // a credential already holds it and the client leaves it out.
                    let action_enrollment = match delivery.provider() {
                        Provider::Apns => {
                            relay.stateless() && approval_actions_allowed(&app, &target.device)
                        }
                        Provider::Fcm => !relay.stateless() && delivery.approval_actions,
                    };
                    let actionable = action_enrollment
                        && lock_screen_enqueue_eligible(
                            event,
                            ask.lock_screen,
                            &ask.reference,
                            &hint,
                        );
                    let mut notification = notification.with_route(
                        delivery.provider(),
                        delivery.routing_token().clone(),
                        Some(hint),
                        native_kind(event),
                    );
                    if actionable {
                        notification = notification.with_approval_actions();
                    }
                    RelayAlert::Ordinary(notification)
                }
            };
            // Record the exact recipient before queueing: a fast tap can reach
            // the host before the relay returns.
            if let Some(thread) = &ask.session
                && let Some(reference) = session_alert::reference_suffix(&ask.reference)
            {
                let now = epoch_ms();
                service.session_alerts.lock().unwrap().remember(
                    target.device.clone(),
                    reference.to_owned(),
                    session_alert::Sent {
                        target: session_alert::Target {
                            scope: ask.scope.clone(),
                            thread: thread.clone(),
                        },
                        installation: target.installation_id.clone(),
                        lookup_until: now
                            .saturating_add(session_alert::LOOKUP_TTL.as_millis() as i64),
                    },
                    now,
                );
            }
            let mut attempt = 0;
            loop {
                let result = tokio::select! { biased;
                    _ = answered(ask.done.clone()) => break,
                    result = async {
                        match &alert {
                            RelayAlert::Session(notification) => relay.queue_session(notification).await,
                            RelayAlert::Ordinary(notification) => relay.queue(notification).await,
                        }
                    } => result,
                };
                let Err(error) = result else { break };
                // A worker that predates the field refuses the whole body
                // before it reaches APNs. Retry once without it so the
                // ordinary tap-through alert still arrives. Never do this for
                // a timeout, transport failure or any other status: those may
                // already have delivered the alert.
                let mut refused_actions = false;
                let delay = if error == push_relay::Error::ApprovalActionsUnsupported
                    && let RelayAlert::Ordinary(notification) = &mut alert
                    && notification.requests_approval_actions()
                {
                    *notification = notification.clone().without_approval_actions();
                    refused_actions = true;
                    Duration::ZERO
                } else {
                    match error {
                        push_relay::Error::RateLimited { retry_after } => {
                            retry_after.unwrap_or(Duration::from_secs(2))
                        }
                        push_relay::Error::StoreUnavailable | push_relay::Error::Internal => {
                            Duration::from_secs(1 << attempt)
                        }
                        // A credentialed relay deduplicates the reference. A stateless send
                        // whose response was lost might already have reached the phone.
                        push_relay::Error::Timeout | push_relay::Error::Transport
                            if !relay.stateless() =>
                        {
                            Duration::from_secs(1 << attempt)
                        }
                        // An unsupported typed session alert stays typed.
                        push_relay::Error::SessionAlertsUnavailable
                        | push_relay::Error::KindUnavailable
                            if durable_session =>
                        {
                            break;
                        }
                        _ => {
                            eprintln!("ox: native push delivery failed: {error}");
                            break;
                        }
                    }
                };
                // The worker rejected the request before dispatch, so the
                // one-time downgrade does not spend a delivery attempt.
                if !refused_actions {
                    attempt += 1;
                }
                if attempt == 3
                    || delay.as_millis() >= expires_at.saturating_sub(epoch_ms()).max(0) as u128
                {
                    eprintln!("ox: native push delivery exhausted retries: {error}");
                    break;
                }
                if !delay.is_zero() {
                    tokio::select! { biased;
                        _ = answered(ask.done.clone()) => break,
                        _ = tokio::time::sleep(delay) => {}
                    }
                }
                let still_opted_in = !durable_session
                    || app
                        .state
                        .lock()
                        .unwrap()
                        .allows_fcm_session_alerts(&target.device);
                let selected_event = ask.event_for(&app, &target.device);
                if !live_phone(&app, &target.device)
                    || selected_event.is_none()
                    || (durable_session && selected_event != Some(event))
                    || !still_opted_in
                    || !service
                        .current_delivery(&target.device)
                        .await
                        .is_some_and(|d| {
                            d.generation() == generation
                                && d.installation_id() == &target.installation_id
                        })
                {
                    break;
                }
                if let RelayAlert::Ordinary(notification) = &mut alert
                    && notification.requests_approval_actions()
                    && delivery.provider() == Provider::Apns
                    && !approval_actions_allowed(&app, &target.device)
                {
                    *notification = notification.clone().without_approval_actions();
                }
            }
        }
    }
}

pub(crate) async fn watch(app: App) {
    let mut wake = app.state.lock().unwrap().changed.subscribe();
    let mut cursor = None;
    let mut asks = ActiveAsks::default();
    loop {
        let service = app.push_relay.clone();
        let relay = native_relay(service.as_deref()).await;
        let (Some(service), Some(relay)) = (service, relay) else {
            cursor = None;
            asks.0.clear();
            // Enrollment and command-line setting changes may not signal state.
            tokio::select! {
                _ = wake.changed() => {}
                _ = tokio::time::sleep(NATIVE_RECHECK) => {}
            }
            continue;
        };
        let relay = ConfiguredQueueRelay {
            service: service.clone(),
            client: Mutex::new(relay),
        };
        let (native, rx) = mpsc::channel(NATIVE_QUEUE);
        tokio::spawn(native_notifications(
            app.clone(),
            service,
            Arc::new(relay),
            rx,
            native_scope_reachable,
        ));
        {
            let feed = notifications(&app, &mut cursor, &native, &mut asks);
            tokio::pin!(feed);
            loop {
                tokio::select! {
                    _ = &mut feed => break,
                    _ = wake.changed() => {}
                    _ = tokio::time::sleep(NATIVE_RECHECK) => {
                        if native_relay(app.push_relay.as_deref()).await.is_none() {
                            break;
                        }
                    }
                }
            }
        }
        // While disconnected we cannot know whether the user answered. Cancel
        // pending sends, retaining the known references to identify new asks on replay.
        for scope in asks.0.values_mut() {
            for ask in scope.values_mut() {
                ask.done = watch::channel(()).0;
            }
        }
        // The queued native alerts see the same cancellation and are skipped
        // rather than retried.
        drop(native);
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_secs(3)) => {},
            _ = wake.changed() => {},
        }
    }
}
async fn notifications(
    app: &App,
    cursor: &mut Option<Cursor>,
    native: &mpsc::Sender<NativeAsk>,
    asks: &mut ActiveAsks,
) -> io::Result<()> {
    let host = bridge::connect(&app.host).await?;
    let (r, mut w) = host.into_split();
    let mut r = BufReader::new(r);
    let mut buf = Vec::new();
    bridge::write(&mut w, &Client::Hello { version: VERSION }).await?;
    phone_access(&bridge::line(&mut r, &mut buf).await?)?;
    bridge::write(
        &mut w,
        &Client::Subscribe {
            scope: None,
            after: cursor.clone(),
            terminal: false,
        },
    )
    .await?;
    loop {
        let bytes = bridge::line(&mut r, &mut buf).await?;
        let (advanced, native_asks) = notices_native(&bytes, cursor.as_ref(), asks, |_| true)?;
        // A full queue drops the alert so the cursor can keep advancing.
        for ask in native_asks {
            let _ = native.try_send(ask);
        }
        if let Some(advanced) = advanced {
            *cursor = Some(advanced);
        }
    }
}
fn phone_access(bytes: &[u8]) -> io::Result<bridge::Access> {
    match serde_json::from_slice::<Server>(bytes)? {
        Server::Hello {
            version,
            projects,
            routes,
            ..
        } if ox_desk_core::host_protocol::supported(version) => Ok(bridge::Access::for_phone(
            projects.into_iter().collect(),
            routes.into_iter().collect(),
        )),
        _ => Err(io::Error::other("Host version mismatch")),
    }
}

async fn native_scope_reachable(app: App, scope: Scope) -> bool {
    check_native_scope(&app, &scope).await.unwrap_or(false)
}

async fn check_native_scope(app: &App, scope: &Scope) -> io::Result<bool> {
    tokio::time::timeout(Duration::from_secs(2), async {
        let host = bridge::connect(&app.host).await?;
        let (reader, mut writer) = host.into_split();
        let mut reader = BufReader::new(reader);
        bridge::write(&mut writer, &Client::Hello { version: VERSION }).await?;
        let hello = bridge::line(&mut reader, &mut Vec::new()).await?;
        Ok(phone_access(&hello)?.reachable(app, scope))
    })
    .await
    .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "Host scope check timed out"))?
}

pub(crate) async fn lookup_session_alert(
    app: &App,
    device: &str,
    reference: &str,
) -> io::Result<Option<session_alert::Target>> {
    let Some(service) = &app.push_relay else {
        return Ok(None);
    };
    let Some(scope) = service
        .session_alerts
        .lock()
        .unwrap()
        .get(device, reference, epoch_ms())
        .map(|sent| sent.target.scope.clone())
    else {
        return Ok(None);
    };
    if !check_native_scope(app, &scope).await? {
        return Ok(None);
    }
    let Some(delivery) = service.current_delivery(device).await else {
        return Ok(None);
    };
    Ok(service
        .session_alerts
        .lock()
        .unwrap()
        .get(device, reference, epoch_ms())
        .filter(|sent| sent.installation == *delivery.installation_id())
        .map(|sent| sent.target.clone()))
}

// Store the opaque reference for each live ask. Replacing an ask drops the
// old sender and cancels its pending delivery.
#[derive(Default)]
struct ActiveAsks(HashMap<Scope, HashMap<String, TrackedAsk>>);

/// One ask the feed knows is live. A held ask is tracked so its token is known
/// and its queued alert can be cancelled, but it is not announced until the
/// host lifts `held_for_parent`.
struct TrackedAsk {
    done: watch::Sender<()>,
    held: bool,
}

struct NewAsk {
    kind: NotificationKind,
    lock_screen: Option<LockScreenDecisions>,
    reference: String,
    done: watch::Receiver<()>,
}

impl ActiveAsks {
    fn replace(&mut self, scope: &Scope, asks: Vec<NoticeAsk>) -> Vec<NewAsk> {
        let mut previous = self.0.remove(scope).unwrap_or_default();
        let mut current = HashMap::new();
        let mut added = Vec::new();
        for ask in asks {
            if ask.thread.is_none()
                && !ask
                    .id
                    .as_ref()
                    .and_then(serde_json::Value::as_str)
                    .is_some_and(|id| id.starts_with("ox-yolo-"))
            {
                continue;
            }
            let Some(reference) = crate::approval_ref::ask_ref(&ask.token) else {
                continue;
            };
            // The projected pair stands only when the frame itself still
            // offers exactly its two decisions and no questions.
            let lock_screen = ask
                .lock_screen
                .and_then(|pair| pair.validate(ask.choices.len(), ask.questions.len()));
            let kind = if ask.questions.is_empty() {
                NotificationKind::Approval
            } else {
                NotificationKind::Question
            };
            let mut tracked = previous.remove(&reference).unwrap_or_else(|| TrackedAsk {
                done: watch::channel(()).0,
                held: true,
            });
            if tracked.held && !ask.held_for_parent {
                added.push(NewAsk {
                    kind,
                    lock_screen,
                    reference: reference.clone(),
                    done: tracked.done.subscribe(),
                });
            }
            tracked.held = ask.held_for_parent;
            current.insert(reference, tracked);
        }
        if !current.is_empty() {
            self.0.insert(scope.clone(), current);
        }
        added
    }
}
/// Derive native alerts only from new deltas. A snapshot records live asks
/// without sending alerts, and replacing a live ask cancels its pending send.
fn notices_native<F>(
    bytes: &[u8],
    cursor: Option<&Cursor>,
    asks: &mut ActiveAsks,
    mut reachable: F,
) -> io::Result<(Option<Cursor>, Vec<NativeAsk>)>
where
    F: FnMut(&Scope) -> bool,
{
    // Fast path for the ~99% of global subscription deltas that carry only
    // streaming transcript/item/state updates (no `asks` or `notification`
    // changes): advance the replay cursor from the frame header without
    // deserializing potentially multi-MB `changes` arrays or allocating `Scope`.
    if let Some(c) = fast_non_alert_delta_cursor(bytes) {
        if cursor.is_some_and(|old| old.epoch == c.epoch && old.seq >= c.seq) {
            return Ok((None, Vec::new()));
        }
        return Ok((Some(c), Vec::new()));
    }
    let frame: NoticeFrame = serde_json::from_slice(bytes)?;
    let Some(c) = frame.cursor else {
        if frame.kind == "error" {
            return Err(io::Error::other("Host subscription closed"));
        }
        return Ok((None, Vec::new()));
    };
    if frame.kind == "snapshot" {
        asks.0.clear();
        for state in frame.scopes {
            asks.replace(&state.scope, state.asks);
        }
        return Ok((Some(c), Vec::new()));
    }
    if frame.kind != "delta" || cursor.is_some_and(|old| old.epoch == c.epoch && old.seq >= c.seq) {
        return Ok((None, Vec::new()));
    }
    let Some(scope) = frame.scope else {
        return Ok((None, Vec::new()));
    };
    let reachable_scope = reachable(&scope);
    let mut changes = frame.changes;
    let new_asks = changes
        .iter_mut()
        .rev()
        .find(|change| change.kind == "asks")
        .map(|change| asks.replace(&scope, std::mem::take(&mut change.asks)))
        .unwrap_or_default();
    let mut native = Vec::new();
    if reachable_scope {
        native.extend(new_asks.into_iter().map(|ask| NativeAsk {
            scope: scope.clone(),
            reference: ask.reference,
            lock_screen: ask.lock_screen,
            session: None,
            event: Event::Session(ask.kind),
            goal: false,
            done: Some(ask.done),
        }));
        // A finished or failed session can be opened by its own opaque reference.
        for change in &changes {
            let (Some(thread), Some(kind)) = (&change.thread, change.event) else {
                continue;
            };
            if change.kind != "notification"
                || !matches!(kind, NotificationKind::Finished | NotificationKind::Failed)
            {
                continue;
            }
            let Some(reference) = session_alert::new_reference() else {
                continue;
            };
            native.push(NativeAsk {
                scope: scope.clone(),
                reference,
                lock_screen: None,
                session: Some(thread.clone()),
                event: Event::Session(kind),
                goal: change.goal_reached && kind == NotificationKind::Finished,
                done: None,
            });
        }
    }
    Ok((Some(c), native))
}

// Push never materializes transcript bodies or tool output from a global subscription.
#[derive(Deserialize)]
struct NoticeFrame {
    #[serde(rename = "type")]
    kind: String,
    cursor: Option<Cursor>,
    scope: Option<Scope>,
    #[serde(default)]
    changes: Vec<NoticeChange>,
    #[serde(default)]
    scopes: Vec<NoticeScope>,
}
#[derive(Deserialize)]
struct NoticeScope {
    scope: Scope,
    #[serde(default)]
    asks: Vec<NoticeAsk>,
}
#[derive(Deserialize)]
struct NoticeAsk {
    id: Option<serde_json::Value>,
    thread: Option<String>,
    token: String,
    #[serde(default)]
    questions: Vec<serde::de::IgnoredAny>,
    /// The host is giving the parent agent time to answer; list but do not
    /// alert until a later listing lifts it. Absent on older hosts.
    #[serde(default)]
    held_for_parent: bool,
    /// The number of decisions the ask offered. A lock-screen pair is only
    /// usable when it is exactly the two it names.
    #[serde(default)]
    choices: Vec<serde::de::IgnoredAny>,
    /// The exact allow-once/deny pair the host proved, if any.
    #[serde(default)]
    lock_screen: Option<LockScreenDecisions>,
}
#[derive(Deserialize)]
struct NoticeChange {
    kind: String,
    thread: Option<String>,
    event: Option<NotificationKind>,
    #[serde(default)]
    goal_reached: bool,
    #[serde(default)]
    asks: Vec<NoticeAsk>,
}

/// Extract `cursor` from a standard host `Server::Delta` frame when the raw
/// payload cannot contain any `asks` or `notification` change.
///
/// Any frame that mentions `"asks"` or `"notification"` (even inside user text)
/// or uses a non-canonical field order falls back to full `NoticeFrame` parsing
/// so there are zero false negatives.
fn fast_non_alert_delta_cursor(bytes: &[u8]) -> Option<Cursor> {
    const PREFIX: &[u8] = br#"{"type":"delta","cursor":{"#;
    if !bytes.starts_with(PREFIX) || bytes.last() != Some(&b'}') {
        return None;
    }
    let cursor_start = PREFIX.len() - 1;
    let search_end = bytes.len().min(cursor_start + 256);
    let cursor_rel_end = bytes[cursor_start..search_end]
        .iter()
        .position(|&b| b == b'}')?;
    let cursor_end = cursor_start + cursor_rel_end;
    let rest = &bytes[cursor_end + 1..];
    if !rest.starts_with(br#","scope":{"#) {
        return None;
    }
    if contains_bytes(rest, b"asks") || contains_bytes(rest, b"notification") {
        return None;
    }
    serde_json::from_slice::<Cursor>(&bytes[cursor_start..=cursor_end]).ok()
}

fn contains_bytes(haystack: &[u8], needle: &[u8]) -> bool {
    let Some((&first, tail)) = needle.split_first() else {
        return true;
    };
    let mut rest = haystack;
    while let Some(pos) = rest.iter().position(|&b| b == first) {
        let after = &rest[pos + 1..];
        if after.starts_with(tail) {
            return true;
        }
        rest = after;
    }
    false
}

#[cfg(test)]
mod native_tests;
