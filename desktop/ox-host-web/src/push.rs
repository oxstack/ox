use crate::{
    admin::DeviceClass,
    bridge,
    push_relay::{
        self, EventRef, Notification, Provider, QueueStatus, SessionKind, SessionNotification,
        SessionRef, session_alert,
    },
    server::App,
    state::now,
};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD as B64};
use ox_desk_core::asks::LockScreenDecisions;
use ox_desk_core::host_protocol::{Client, Cursor, NotificationKind, Scope, Server, VERSION};
use p256::{
    PublicKey, SecretKey,
    ecdsa::{Signature, SigningKey, signature::Signer},
    elliptic_curve::sec1::ToEncodedPoint,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashMap, VecDeque},
    future::Future,
    io,
    net::{IpAddr, SocketAddr},
    pin::Pin,
    sync::{Arc, Mutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::{
    io::BufReader,
    sync::{mpsc, watch},
    time::Instant,
};
use url::Url;
use web_push_native::{Auth, WebPushBuilder};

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

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Subscription {
    pub endpoint: String,
    pub keys: Keys,
}
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Keys {
    pub p256dh: String,
    pub auth: String,
}
impl Subscription {
    fn url(&self) -> Option<Url> {
        if self.endpoint.len() > 4096 {
            return None;
        }
        let u = Url::parse(&self.endpoint).ok()?;
        let path = u.path();
        let allowed = match u.host_str()? {
            "fcm.googleapis.com" => path
                .strip_prefix("/fcm/send/")
                .or_else(|| path.strip_prefix("/wp/")),
            "updates.push.services.mozilla.com" => path
                .strip_prefix("/wpush/v2/")
                .or_else(|| path.strip_prefix("/wpush/v1/")),
            "web.push.apple.com" => path.strip_prefix('/'),
            _ => None,
        }?;
        (u.scheme() == "https"
            && u.port().is_none()
            && u.username().is_empty()
            && u.password().is_none()
            && u.fragment().is_none()
            && u.query().is_none()
            && u.as_str() == self.endpoint
            && !allowed.is_empty()
            && allowed
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_:=".contains(&b)))
        .then_some(u)
    }
    fn keys(&self) -> Option<(PublicKey, [u8; 16])> {
        let key = B64.decode(&self.keys.p256dh).ok()?;
        if key.len() != 65 {
            return None;
        }
        Some((
            PublicKey::from_sec1_bytes(&key).ok()?,
            B64.decode(&self.keys.auth).ok()?.try_into().ok()?,
        ))
    }
    pub fn valid(&self) -> bool {
        self.url().is_some() && self.keys().is_some()
    }
}
#[derive(Serialize)]
struct Payload<'a> {
    thread: &'a str,
    title: &'a str,
    kind: Event,
}
fn public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(a) => {
            let [x, y, z, _] = a.octets();
            !(x == 0
                || x == 10
                || x == 127
                || x >= 224
                || x == 169 && y == 254
                || x == 172 && (16..32).contains(&y)
                || x == 192 && (y == 168 || y == 0 || y == 2 || y == 88 && z == 99)
                || x == 100 && (64..128).contains(&y)
                || x == 198 && (y == 18 || y == 19 || y == 51 && z == 100)
                || x == 203 && y == 0 && z == 113)
        }
        IpAddr::V6(a) => {
            let s = a.segments();
            s[0] & 0xe000 == 0x2000
                && !(s[0] == 0x2001 && (s[1] <= 0x1ff || s[1] == 0xdb8) || s[0] == 0x2002)
        }
    }
}
fn encrypt(
    sub: &Subscription,
    key: &SecretKey,
    data: &[u8],
    contact: &str,
    ttl: Duration,
) -> Option<(Url, reqwest::header::HeaderMap, Vec<u8>)> {
    let url = sub.url()?;
    let (public, auth) = sub.keys()?;
    let encrypted = WebPushBuilder::new(url.as_str().parse().ok()?, public, Auth::from(auth))
        .with_valid_duration(ttl)
        .build(data)
        .ok()?;
    let (parts, body) = encrypted.into_parts();
    let claims=B64.encode(serde_json::to_vec(&serde_json::json!({"aud":url.origin().ascii_serialization(),"exp":now()+3600,"sub":contact})).ok()?);
    let signing = format!(
        "{}.{}",
        B64.encode(br#"{"typ":"JWT","alg":"ES256"}"#),
        claims
    );
    let signature: Signature = SigningKey::from(key).sign(signing.as_bytes());
    let auth = format!(
        "vapid t={signing}.{}, k={}",
        B64.encode(signature.to_bytes()),
        B64.encode(key.public_key().to_encoded_point(false).as_bytes())
    );
    let mut headers = parts.headers;
    headers.insert("authorization", auth.parse().ok()?);
    Some((url, headers, body))
}
#[derive(Debug, PartialEq, Eq)]
enum DeliveryResult {
    Done,
    Gone,
    Retry(Duration),
}

fn response(status: u16, retry_after: Option<&str>, now: SystemTime) -> DeliveryResult {
    match status {
        404 | 410 => DeliveryResult::Gone,
        408 | 429 | 500..=599 => {
            let delay = retry_after
                .and_then(|value| {
                    value
                        .parse::<u64>()
                        .ok()
                        .map(Duration::from_secs)
                        .or_else(|| {
                            httpdate::parse_http_date(value)
                                .ok()
                                .map(|date| date.duration_since(now).unwrap_or_default())
                        })
                })
                .unwrap_or_default();
            DeliveryResult::Retry(delay)
        }
        _ => DeliveryResult::Done,
    }
}

async fn send(
    sub: &Subscription,
    key: &SecretKey,
    data: &[u8],
    contact: &str,
    ttl: Duration,
) -> DeliveryResult {
    let Some((url, headers, body)) = encrypt(sub, key, data, contact, ttl) else {
        return DeliveryResult::Done;
    };
    let host = url.host_str().expect("validated subscription host");
    let Ok(resolved) = tokio::net::lookup_host((host, 443)).await else {
        return DeliveryResult::Retry(Duration::ZERO);
    };
    let addrs: Vec<SocketAddr> = resolved.collect();
    if addrs.is_empty() {
        return DeliveryResult::Retry(Duration::ZERO);
    }
    if addrs.iter().any(|addr| !public_ip(addr.ip())) {
        return DeliveryResult::Done;
    }
    let Ok(client) = client_builder().resolve_to_addrs(host, &addrs).build() else {
        return DeliveryResult::Done;
    };
    post(client, url, headers, body).await
}
fn client_builder() -> reqwest::ClientBuilder {
    reqwest::Client::builder()
        .https_only(true)
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(5))
}
async fn post(
    client: reqwest::Client,
    url: Url,
    headers: reqwest::header::HeaderMap,
    body: Vec<u8>,
) -> DeliveryResult {
    let Ok(res) = client.post(url).headers(headers).body(body).send().await else {
        return DeliveryResult::Retry(Duration::ZERO);
    };
    response(
        res.status().as_u16(),
        res.headers()
            .get(reqwest::header::RETRY_AFTER)
            .and_then(|h| h.to_str().ok()),
        SystemTime::now(),
    )
}

struct Notice {
    bytes: Vec<u8>,
    goal_bytes: Option<Vec<u8>>,
    expires: Instant,
    event: Event,
    // Closing the sender cancels every device's queued or in-flight copy.
    ask: Option<watch::Receiver<()>>,
}

struct Delivery {
    device: String,
    subscription: Subscription,
    notice: Arc<Notice>,
    event: Event,
    attempts: u32,
}

impl Delivery {
    async fn attempt(
        &self,
        app: &App,
        transport: &impl AsyncFn(&Subscription, &SecretKey, &[u8], &str, Duration) -> DeliveryResult,
    ) -> DeliveryResult {
        let mut changed = app.state.lock().unwrap().changed.subscribe();
        let mut ask = self.notice.ask.clone();
        let (key, config) = {
            let mut state = app.state.lock().unwrap();
            (state.vapid(), state.configuration())
        };
        let (Ok(key), Some((contact, _))) = (key, config) else {
            return DeliveryResult::Done;
        };
        let ttl = self
            .notice
            .expires
            .saturating_duration_since(Instant::now());
        if ttl.is_zero() {
            return DeliveryResult::Done;
        }
        let payload = if self.event == Event::GoalReached {
            self.notice
                .goal_bytes
                .as_ref()
                .expect("selected goal payload")
        } else {
            &self.notice.bytes
        };
        let post = tokio::time::timeout(
            Duration::from_secs(7).min(ttl),
            transport(&self.subscription, &key, payload, &contact, ttl),
        );
        tokio::pin!(post);
        loop {
            {
                let state = app.state.lock().unwrap();
                if !state.is_subscribed(&self.device, &self.subscription)
                    || !state.allows_push(&self.device, self.event)
                {
                    return DeliveryResult::Done;
                }
            }
            tokio::select! {biased;
                _ = async {
                    if let Some(rx) = &mut ask { let _ = rx.changed().await; }
                }, if self.notice.ask.is_some() => return DeliveryResult::Done,
                _ = changed.changed() => continue,
                result = &mut post => return result.unwrap_or(DeliveryResult::Retry(Duration::ZERO)),
            }
        }
    }

    fn retry_at(&self, minimum: Duration) -> Option<Instant> {
        if self.attempts >= 4 {
            return None;
        }
        let backoff = Duration::from_secs(2u64.pow(self.attempts));
        Instant::now().checked_add(minimum.max(backoff))
    }
}

// Keep delayed retries separate so a push service asking us to wait never
// sleeps the sender for the next phone or session. All payloads stay in memory.
async fn deliveries(
    app: App,
    mut rx: mpsc::Receiver<Notice>,
    transport: impl AsyncFn(&Subscription, &SecretKey, &[u8], &str, Duration) -> DeliveryResult,
) {
    const MAX_RETRIES_QUEUED: usize = 256;
    let mut fresh = VecDeque::new();
    let mut retries = BTreeMap::<(Instant, u64), Delivery>::new();
    let mut cooldowns = HashMap::<String, (Instant, Duration)>::new();
    let mut sequence = 0u64;
    loop {
        let next = retries.first_key_value().map(|((at, _), _)| *at);
        let mut job = if let Some(job) = fresh.pop_front() {
            job
        } else if next.is_some_and(|at| at <= Instant::now()) {
            retries.pop_first().unwrap().1
        } else {
            tokio::select! {
                notice = rx.recv() => {
                    let Some(notice) = notice else { return };
                    let notice = Arc::new(notice);
                    let state = app.state.lock().unwrap();
                    let subscribers = state.subscriptions();
                    cooldowns.retain(|endpoint, (since, delay)| since.elapsed() < *delay
                        && subscribers.iter().any(|(_, sub)| sub.endpoint == *endpoint));
                    for (device, subscription) in subscribers {
                        let event = if notice.goal_bytes.is_some() && state.allows_push(&device, Event::GoalReached) {
                            Event::GoalReached
                        } else if state.allows_push(&device, notice.event) {
                            notice.event
                        } else {
                            continue;
                        };
                        fresh.push_back(Delivery { device, subscription, notice: notice.clone(), event, attempts: 0 });
                    }
                }
                _ = async { tokio::time::sleep_until(next.unwrap()).await }, if next.is_some() => {}
            }
            continue;
        };
        let cooldown = cooldowns
            .get(&job.subscription.endpoint)
            .map(|(since, delay)| delay.saturating_sub(since.elapsed()))
            .unwrap_or_default();
        let next_attempt = if cooldown.is_zero() {
            job.attempts += 1;
            match job.attempt(&app, &transport).await {
                DeliveryResult::Gone => {
                    let mut state = app.state.lock().unwrap();
                    if state.is_subscribed(&job.device, &job.subscription) {
                        let _ = state.set_push(&job.device, None);
                    }
                    None
                }
                DeliveryResult::Retry(delay) => {
                    if !delay.is_zero() {
                        cooldowns
                            .insert(job.subscription.endpoint.clone(), (Instant::now(), delay));
                    }
                    job.retry_at(delay)
                }
                DeliveryResult::Done => None,
            }
        } else {
            Instant::now().checked_add(cooldown)
        };
        if let Some(at) = next_attempt
            && at < job.notice.expires
            && retries.len() < MAX_RETRIES_QUEUED
        {
            sequence = sequence.wrapping_add(1);
            retries.insert((at, sequence), job);
        }
    }
}

/// A candidate carries its scope for a local reachability check. Only the
/// opaque reference is sent to the relay.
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

/// A short lifetime keeps a queued alert from outliving the approval it points
/// at. The relay client may enforce a shorter bound; this is the cap.
const NATIVE_TTL: Duration = Duration::from_secs(120);
/// A finished or failed session stays worth knowing about for longer.
const NATIVE_SESSION_TTL: Duration = Duration::from_secs(600);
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
    /// end and the route sent with each alert. Only such a worker can be
    /// asked for the fixed lock-screen approval actions.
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

/// Whether this alert may ask a stateless APNs worker for the fixed
/// lock-screen approval actions. It needs an exact approval whose lock-screen
/// pair the host proved, and the canonical opaque reference and pairing hint
/// the worker accepts. The recipient's own opt-in is checked separately, so
/// it can be reconfirmed before a retry. Anything else keeps the ordinary
/// tap-through alert.
fn lock_screen_enqueue_eligible(
    event: Event,
    provider: push_relay::Provider,
    relay: &dyn QueueRelay,
    lock_screen: Option<LockScreenDecisions>,
    reference: &str,
    hint: &str,
) -> bool {
    relay.stateless()
        && provider == push_relay::Provider::Apns
        && event == Event::Session(NotificationKind::Approval)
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

/// Whether the notification feed has anything to do: a browser subscription
/// delivers Web Push, and a configured relay delivers native alerts even when
/// there is no browser subscription at all.
fn watch_needed(browser: bool, native: bool) -> bool {
    browser || native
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
            // The same per-device choices as Web Push.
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
            let ttl = if ask.done.is_some() {
                NATIVE_TTL
            } else {
                NATIVE_SESSION_TTL
            };
            let Some(expires_at) = native_expiry(ttl, relay.lifetime()) else {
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
                    let actionable = lock_screen_enqueue_eligible(
                        event,
                        delivery.provider(),
                        relay.as_ref(),
                        ask.lock_screen,
                        &ask.reference,
                        &hint,
                    ) && approval_actions_allowed(&app, &target.device);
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
                service.session_alerts.lock().unwrap().remember(
                    target.device.clone(),
                    reference.to_owned(),
                    session_alert::Sent {
                        target: session_alert::Target {
                            scope: ask.scope.clone(),
                            thread: thread.clone(),
                        },
                        installation: target.installation_id.clone(),
                        expires_at,
                    },
                    epoch_ms(),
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
    let (tx, rx) = mpsc::channel(32);
    tokio::spawn(deliveries(app.clone(), rx, send));
    let mut cursor = None;
    let mut asks = ActiveAsks::default();
    loop {
        // Bind a relay client to the feed. The sender checks that its
        // configuration is still current before using that client.
        // Hosts with neither kind of push keep their idle behaviour.
        let service = app.push_relay.clone();
        let relay = native_relay(service.as_deref()).await;
        let subscribed = !app.state.lock().unwrap().subscriptions().is_empty();
        if !watch_needed(subscribed, relay.is_some()) {
            cursor = None;
            asks.0.clear();
            // A phone enrolling, or the setting changing from the command
            // line, moves no state this task is told about.
            tokio::select! {
                _ = wake.changed() => {}
                _ = tokio::time::sleep(NATIVE_RECHECK) => {}
            }
            continue;
        }
        let has_native = relay.is_some();
        let (native_tx, native_rx) = mpsc::channel(NATIVE_QUEUE);
        let mut native = None;
        if let (Some(relay), Some(service)) = (relay, service) {
            let relay = ConfiguredQueueRelay {
                service: service.clone(),
                client: Mutex::new(relay),
            };
            tokio::spawn(native_notifications(
                app.clone(),
                service,
                Arc::new(relay),
                native_rx,
                native_scope_reachable,
            ));
            native = Some(native_tx);
        }
        {
            let feed = notifications(&app, &mut cursor, &tx, native.as_ref(), &mut asks);
            tokio::pin!(feed);
            loop {
                tokio::select! {
                    _ = &mut feed => break,
                    _ = wake.changed() => {
                        if app.state.lock().unwrap().subscriptions().is_empty() && !has_native {
                            break;
                        }
                    }
                    // Reopen the feed when native delivery starts or stops
                    // being wanted: the first phone enrolled, the last one
                    // left, or push was turned on or off.
                    _ = tokio::time::sleep(NATIVE_RECHECK) => {
                        if native_relay(app.push_relay.as_deref()).await.is_some() != has_native {
                            break;
                        }
                    }
                }
            }
        }
        // While disconnected we cannot know whether the user answered. Cancel
        // pending sends, retaining the known tokens to identify new asks on replay.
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
    tx: &mpsc::Sender<Notice>,
    native: Option<&mpsc::Sender<NativeAsk>>,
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
        let (frame, native_asks) = notices_native(&bytes, cursor.as_ref(), asks, |scope| {
            native.is_some() && scope.route.runtime != ox_desk_core::runtime::Runtime::OpenCode
        })?;
        if let Some(native) = native {
            // A bounded queue: a full channel drops this alert rather than
            // stalling the cursor. Nothing is retried.
            for ask in native_asks {
                let _ = native.try_send(ask);
            }
        }
        match frame {
            Notices::Skip => {}
            Notices::Snapshot(c) => *cursor = Some(c),
            Notices::Delta(c, payloads) => {
                for data in payloads {
                    if tx.send(data).await.is_err() {
                        return Ok(());
                    }
                }
                *cursor = Some(c);
            }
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

enum Notices {
    Skip,
    Snapshot(Cursor),
    Delta(Cursor, Vec<Notice>),
}
// The host gives each live ask a unique token and includes the updated asks in
// the notification frame. Keep only a digest of that token. A new ask on the
// same thread must never make a retry for its predecessor valid again.
#[derive(Default)]
struct ActiveAsks(HashMap<Scope, HashMap<[u8; 32], TrackedAsk>>);

/// One ask the feed knows is live. A held ask is tracked so its token is known
/// and its queued alert can be cancelled, but it is not announced until the
/// host lifts `held_for_parent`.
struct TrackedAsk {
    done: watch::Sender<()>,
    held: bool,
}

struct NewAsk {
    thread: String,
    kind: NotificationKind,
    digest: [u8; 32],
    /// The lock-screen pair this ask may use, revalidated against the frame's
    /// own decisions and questions.
    lock_screen: Option<LockScreenDecisions>,
    /// The opaque alert reference, derived only from the exact live ask token.
    /// `None` for a token outside the host's native approval reference format.
    reference: Option<String>,
    done: watch::Receiver<()>,
}

impl ActiveAsks {
    fn replace(&mut self, scope: &Scope, asks: Vec<NoticeAsk>) -> Vec<NewAsk> {
        let mut previous = self.0.remove(scope).unwrap_or_default();
        let mut current = HashMap::new();
        let mut added = Vec::new();
        for ask in asks {
            let Some(thread) = ask.thread.or_else(|| {
                let id = ask.id.as_ref()?.as_str()?;
                id.starts_with("ox-yolo-").then(|| format!("ask:{id}"))
            }) else {
                continue;
            };
            let token: [u8; 32] = ring::digest::digest(&ring::digest::SHA256, ask.token.as_bytes())
                .as_ref()
                .try_into()
                .unwrap();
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
            match previous.remove(&token) {
                Some(mut tracked) => {
                    // The alert waited while a parent agent could answer. Now
                    // that the host lifted the hold, announce it once.
                    if tracked.held && !ask.held_for_parent {
                        tracked.held = false;
                        added.push(NewAsk {
                            thread,
                            kind,
                            digest: token,
                            lock_screen,
                            reference: crate::approval_ref::ask_ref(&ask.token),
                            done: tracked.done.subscribe(),
                        });
                    } else {
                        tracked.held = ask.held_for_parent;
                    }
                    current.insert(token, tracked);
                }
                None => {
                    let (tx, rx) = watch::channel(());
                    if !ask.held_for_parent {
                        added.push(NewAsk {
                            thread,
                            kind,
                            digest: token,
                            lock_screen,
                            reference: crate::approval_ref::ask_ref(&ask.token),
                            done: rx,
                        });
                    }
                    current.insert(
                        token,
                        TrackedAsk {
                            done: tx,
                            held: ask.held_for_parent,
                        },
                    );
                }
            }
        }
        if !current.is_empty() {
            self.0.insert(scope.clone(), current);
        }
        added
    }
}
/// Turn one host frame into Web Push payloads. Each payload holds only the scoped
/// thread identifier, the session title and the event kind.
#[cfg(test)]
fn notices(bytes: &[u8], cursor: Option<&Cursor>, asks: &mut ActiveAsks) -> io::Result<Notices> {
    notices_native(bytes, cursor, asks, |_| true).map(|(notices, _)| notices)
}

/// The same frame processing, plus the native alerts a delta introduced.
///
/// Native alerts are derived from newly added asks only: a snapshot describes
/// current state rather than a new event, and after a cursor interruption a
/// stale ask is cancelled through [`ActiveAsks`] instead of retried.
fn notices_native<F>(
    bytes: &[u8],
    cursor: Option<&Cursor>,
    asks: &mut ActiveAsks,
    mut reachable: F,
) -> io::Result<(Notices, Vec<NativeAsk>)>
where
    F: FnMut(&Scope) -> bool,
{
    let frame: NoticeFrame = serde_json::from_slice(bytes)?;
    let Some(c) = frame.cursor else {
        if frame.kind == "error" {
            return Err(io::Error::other("Host subscription closed"));
        }
        return Ok((Notices::Skip, Vec::new()));
    };
    if frame.kind == "snapshot" {
        asks.0.clear();
        for state in frame.scopes {
            asks.replace(&state.scope, state.asks);
        }
        return Ok((Notices::Snapshot(c), Vec::new()));
    }
    if frame.kind != "delta" || cursor.is_some_and(|old| old.epoch == c.epoch && old.seq >= c.seq) {
        return Ok((Notices::Skip, Vec::new()));
    }
    let Some(scope) = frame.scope else {
        return Ok((Notices::Skip, Vec::new()));
    };
    let reachable_scope = reachable(&scope);
    let mut changes = frame.changes;
    let mut new_asks = changes
        .iter_mut()
        .rev()
        .find(|change| change.kind == "asks")
        .map(|change| asks.replace(&scope, std::mem::take(&mut change.asks)))
        .unwrap_or_default();
    let native = if reachable_scope {
        new_asks
            .iter()
            .filter(|ask| {
                matches!(
                    ask.kind,
                    NotificationKind::Approval | NotificationKind::Question
                )
            })
            .filter_map(|ask| {
                Some(NativeAsk {
                    scope: scope.clone(),
                    reference: ask.reference.clone()?,
                    lock_screen: ask.lock_screen,
                    session: None,
                    event: Event::Session(ask.kind),
                    goal: false,
                    done: Some(ask.done.clone()),
                })
            })
            .collect()
    } else {
        Vec::new()
    };
    let mut native: Vec<NativeAsk> = native;
    if reachable_scope {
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
    let mut notifications: Vec<_> = changes
        .into_iter()
        .filter(|change| change.kind == "notification")
        .filter_map(|c| Some((c.thread?, c.title?, c.event?, c.goal_reached)))
        .collect();
    // A draft has no native thread yet. Address its live ask so a stale tap
    // cannot select a later draft on the same project and route.
    notifications.extend(
        new_asks
            .iter()
            .filter(|ask| ask.thread.starts_with("ask:ox-yolo-"))
            .map(|ask| (ask.thread.clone(), "New OX session".into(), ask.kind, false)),
    );
    let mut payloads = Vec::new();
    for (thread, title, kind, goal_reached) in notifications {
        let ask = if matches!(
            kind,
            NotificationKind::Approval | NotificationKind::Question
        ) {
            let Some(index) = new_asks
                .iter()
                .position(|ask| ask.thread == thread && ask.kind == kind)
            else {
                continue;
            };
            Some(new_asks.remove(index))
        } else {
            None
        };
        let ttl = Duration::from_secs(if ask.is_some() { 300 } else { 3600 });
        let title = title
            .chars()
            .filter(|c| !c.is_control())
            .take(80)
            .collect::<String>();
        let mut thread = crate::phone_link::session_target(&scope, &thread)?;
        if let Some(ask) = &ask {
            thread.push_str("~ask=");
            thread.push_str(&B64.encode(ask.digest));
        }
        let event = Event::Session(kind);
        let payload = |kind| {
            serde_json::to_vec(&Payload {
                thread: &thread,
                title: &title,
                kind,
            })
        };
        payloads.push(Notice {
            ask: ask.map(|ask| ask.done),
            expires: Instant::now() + ttl,
            event,
            bytes: payload(event)?,
            goal_bytes: (goal_reached && kind == NotificationKind::Finished)
                .then(|| payload(Event::GoalReached))
                .transpose()?,
        });
    }
    Ok((Notices::Delta(c, payloads), native))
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
    title: Option<String>,
    event: Option<NotificationKind>,
    #[serde(default)]
    goal_reached: bool,
    #[serde(default)]
    asks: Vec<NoticeAsk>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use p256::ecdsa::{VerifyingKey, signature::Verifier};
    use p256::elliptic_curve::rand_core::OsRng;
    use serde_json::json;
    pub(super) fn fixture() -> (Subscription, SecretKey) {
        let phone = SecretKey::random(&mut OsRng);
        (
            Subscription {
                endpoint: "https://updates.push.services.mozilla.com/wpush/v2/fixture".into(),
                keys: Keys {
                    p256dh: B64.encode(phone.public_key().to_encoded_point(false).as_bytes()),
                    auth: B64.encode([7; 16]),
                },
            },
            phone,
        )
    }
    #[test]
    fn encrypted_push_has_only_metadata_and_origin_scoped_vapid_signature() {
        let (sub, phone) = fixture();
        let vapid = SecretKey::random(&mut OsRng);
        let payload = br#"{"thread":"one","title":"OX session","kind":"approval"}"#;
        let (_, headers, body) = encrypt(
            &sub,
            &vapid,
            payload,
            "https://test.tail.ts.net",
            Duration::from_secs(300),
        )
        .unwrap();
        assert!(!body.windows(7).any(|p| p == b"session"));
        let clear = web_push_native::decrypt(body, &phone, &Auth::from([7; 16])).unwrap();
        assert_eq!(clear, payload);
        let (token, key) = headers["authorization"]
            .to_str()
            .unwrap()
            .strip_prefix("vapid t=")
            .unwrap()
            .split_once(", k=")
            .unwrap();
        let (signed, sig) = token.rsplit_once('.').unwrap();
        let signature = Signature::from_slice(&B64.decode(sig).unwrap()).unwrap();
        VerifyingKey::from_sec1_bytes(&B64.decode(key).unwrap())
            .unwrap()
            .verify(signed.as_bytes(), &signature)
            .unwrap();
        let claims: serde_json::Value =
            serde_json::from_slice(&B64.decode(signed.split_once('.').unwrap().1).unwrap())
                .unwrap();
        assert_eq!(claims["aud"], "https://updates.push.services.mozilla.com");
        assert!(claims["exp"].as_i64().unwrap() > now());
    }
    #[tokio::test]
    async fn push_delivers_an_encrypted_post_to_a_tls_service() {
        use std::io::{BufRead, BufReader};
        use std::process::{Command, Stdio};
        let dir = tempfile::tempdir().unwrap();
        let mut server = Command::new("python3")
            .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/push_tls.py"))
            .arg(dir.path())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut port = String::new();
        BufReader::new(server.stdout.take().unwrap())
            .read_line(&mut port)
            .unwrap();
        let address = format!("127.0.0.1:{}", port.trim()).parse().unwrap();
        let (mut sub, phone) = fixture();
        sub.endpoint = "https://web.push.apple.com/synthetic".into();
        let (url, headers, body) = encrypt(
            &sub,
            &SecretKey::random(&mut OsRng),
            b"fixture",
            "https://host.fixture.ts.net",
            Duration::from_secs(300),
        )
        .unwrap();
        let cert =
            reqwest::Certificate::from_pem(&std::fs::read(dir.path().join("ca.pem")).unwrap())
                .unwrap();
        let client = client_builder()
            .add_root_certificate(cert)
            .resolve("web.push.apple.com", address)
            .build()
            .unwrap();
        assert_eq!(post(client, url, headers, body).await, DeliveryResult::Done);
        assert!(server.wait().unwrap().success());
        let ciphertext = std::fs::read(dir.path().join("encrypted")).unwrap();
        assert_eq!(
            web_push_native::decrypt(ciphertext, &phone, &Auth::from([7; 16])).unwrap(),
            b"fixture"
        );
    }
    #[test]
    fn push_payloads_carry_only_scoped_thread_title_and_kind() {
        use ox_desk_core::{
            asks::{CommandApproval, Question},
            host_protocol::{AskView, Change, SessionView, Timeline, TimelineItem},
            runtime::{Billing, RequestId, Route, Runtime},
        };
        const SECRET: &str = "SECRET-7f3a";
        let leak = |what: &str| format!("{SECRET}-{what}");
        // Every kind must be listed here; adding one fails this match until it is covered.
        let all = [
            NotificationKind::Finished,
            NotificationKind::Failed,
            NotificationKind::Approval,
            NotificationKind::Question,
        ];
        for kind in all {
            match kind {
                NotificationKind::Finished
                | NotificationKind::Failed
                | NotificationKind::Approval
                | NotificationKind::Question => {}
            }
        }
        for (n, kind) in all.into_iter().enumerate() {
            let scope = Scope {
                project: format!("/home/me/{}", leak("project")).into(),
                route: Route {
                    runtime: Runtime::Claude,
                    billing: Billing::Api(leak("alias")),
                },
            };
            let question = Question {
                id: "q".into(),
                question: leak("question"),
                header: leak("header"),
                is_other: false,
                is_secret: true,
                multi_select: false,
                options: None,
            };
            let ask = AskView {
                command: Some(CommandApproval {
                    command: format!("curl -H 'Authorization: {}' https://x", leak("command")),
                    cwd: Some(format!("/srv/{}", leak("cwd")).into()),
                    decline: 1,
                }),
                id: RequestId::Text(leak("request")),
                token: leak("token"),
                thread: Some("thread-1".into()),
                turn: Some("turn".into()),
                item: Some("item".into()),
                choice_details: vec![Some(leak("choice-detail"))],
                title: format!("Run {}?", leak("ask-title")),
                detail: format!("--- a/x\n+++ b/x\n+{}", leak("diff")),
                choices: vec![leak("choice")],
                questions: if kind == NotificationKind::Question {
                    vec![question]
                } else {
                    vec![]
                },
                held_for_parent: false,
                lock_screen: None,
            };
            let item = TimelineItem {
                turn: "turn".into(),
                id: "item".into(),
                role: "tool".into(),
                text: leak("message-body"),
                revision: 1,
                detail: json!({"arguments": {"path": leak("tool-argument")}, "diff": leak("diff")}),
            };
            let frame = Server::Delta {
                cursor: Cursor {
                    epoch: "e".into(),
                    seq: 1 + n as u64,
                },
                scope: scope.clone(),
                changes: vec![
                    Change::Asks { asks: vec![ask] },
                    Change::Session {
                        session: SessionView {
                            id: "thread-1".into(),
                            title: "Fix login".into(),
                            parent: None,
                            status: "running".into(),
                            updated_at: 0,
                            capabilities: vec![],
                            detail: json!({"last_error": leak("error")}),
                        },
                    },
                    Change::Transcript {
                        thread: "thread-1".into(),
                        timeline: Timeline {
                            items: vec![item.clone()],
                            detail: json!({"pending": leak("timeline")}),
                            ..Default::default()
                        },
                    },
                    Change::Items {
                        thread: "thread-1".into(),
                        items: vec![item],
                    },
                    Change::Append {
                        thread: "thread-1".into(),
                        turn: "turn".into(),
                        id: "item".into(),
                        text: leak("append"),
                        revision: 2,
                        target: Default::default(),
                    },
                    Change::TimelineState {
                        thread: "thread-1".into(),
                        detail: json!({"command": leak("state")}),
                    },
                    Change::Notification {
                        thread: "thread-1".into(),
                        title: "Fix login\u{7}".into(),
                        event: kind,
                        goal_reached: false,
                        detail: String::new(),
                        approval: None,
                    },
                ],
            };
            let bytes = serde_json::to_vec(&frame).unwrap();
            assert!(String::from_utf8_lossy(&bytes).contains(SECRET));
            let Notices::Delta(_, payloads) =
                notices(&bytes, None, &mut ActiveAsks::default()).unwrap()
            else {
                panic!("delta frame was not processed");
            };
            assert_eq!(payloads.len(), 1, "{kind:?}");
            let text = String::from_utf8(payloads[0].bytes.clone()).unwrap();
            assert!(!text.contains(SECRET), "{kind:?} payload leaked: {text}");
            let v: serde_json::Value = serde_json::from_str(&text).unwrap();
            let mut keys: Vec<_> = v.as_object().unwrap().keys().cloned().collect();
            keys.sort();
            assert_eq!(keys, ["kind", "thread", "title"]);
            assert_eq!(v["kind"], serde_json::to_value(kind).unwrap());
            assert_eq!(v["title"], "Fix login");
            let thread = v["thread"].as_str().unwrap();
            let target = crate::phone_link::session_target(&scope, "thread-1").unwrap();
            if matches!(
                kind,
                NotificationKind::Approval | NotificationKind::Question
            ) {
                let digest = ring::digest::digest(&ring::digest::SHA256, leak("token").as_bytes());
                assert_eq!(thread, format!("{target}~ask={}", B64.encode(digest)));
            } else {
                assert_eq!(thread, target);
            }
        }
    }
    #[test]
    fn push_payloads_never_carry_the_alert_detail() {
        use ox_desk_core::{
            asks::LockScreenDecisions,
            host_protocol::{ApprovalRef, AskView, Change},
            runtime::{RequestId, Route},
        };
        // The detail is what an alert says in the desktop; a phone payload never carries it.
        const DETAIL: &str = "DETAIL-SECRET-5b2e";
        let kinds = [
            NotificationKind::Finished,
            NotificationKind::Failed,
            NotificationKind::Approval,
        ];
        for (n, kind) in kinds.into_iter().enumerate() {
            let scope = Scope {
                project: "/home/me/project".into(),
                route: Route::CODEX_SUBSCRIPTION,
            };
            let ask = AskView {
                command: None,
                id: RequestId::Number(7),
                token: "TOKEN-SECRET-91fd".into(),
                thread: Some("thread-1".into()),
                turn: None,
                item: None,
                choice_details: vec![],
                title: "Run cargo test?".into(),
                detail: format!("cargo test {DETAIL}"),
                choices: vec!["Allow once".into(), "Deny".into()],
                questions: vec![],
                held_for_parent: false,
                lock_screen: Some(LockScreenDecisions {
                    allow_once: 0,
                    deny: 1,
                }),
            };
            let frame = Server::Delta {
                cursor: Cursor {
                    epoch: "e".into(),
                    seq: 1 + n as u64,
                },
                scope,
                changes: vec![
                    Change::Asks { asks: vec![ask] },
                    Change::Notification {
                        thread: "thread-1".into(),
                        title: "Fix login".into(),
                        event: kind,
                        goal_reached: false,
                        detail: DETAIL.into(),
                        approval: Some(ApprovalRef {
                            id: RequestId::Number(7),
                            decisions: LockScreenDecisions {
                                allow_once: 0,
                                deny: 1,
                            },
                            reference: crate::approval_ref::ask_ref(&"7a".repeat(16)).unwrap(),
                        }),
                    },
                ],
            };
            let bytes = serde_json::to_vec(&frame).unwrap();
            assert!(String::from_utf8_lossy(&bytes).contains(DETAIL));
            let Notices::Delta(_, payloads) =
                notices(&bytes, None, &mut ActiveAsks::default()).unwrap()
            else {
                panic!("delta frame was not processed");
            };
            assert_eq!(payloads.len(), 1, "{kind:?}");
            let text = String::from_utf8(payloads[0].bytes.clone()).unwrap();
            assert!(!text.contains(DETAIL), "{kind:?} payload leaked: {text}");
            assert!(!text.contains("TOKEN-SECRET"), "{kind:?} payload: {text}");
            let (_, native) =
                notices_native(&bytes, None, &mut ActiveAsks::default(), |_| true).unwrap();
            for alert in &native {
                let fields = format!("{} {:?}", alert.reference, alert.session);
                assert!(!fields.contains(DETAIL), "{kind:?} native alert: {fields}");
            }
        }
    }

    #[test]
    fn push_endpoint_and_destination_are_constrained() {
        let (mut sub, _) = fixture();
        assert!(sub.valid());
        for endpoint in [
            "http://127.0.0.1/push",
            "https://user:pw@web.push.apple.com/abc",
            "https://updates.push.services.mozilla.com.evil.test/wpush/v2/x",
            "https://fcm.googleapis.com/v1/projects/me/messages:send",
            "https://web.push.apple.com:8443/path",
            "https://web.push.apple.com//evil",
            "https://web.push.apple.com/?injected=true",
        ] {
            sub.endpoint = endpoint.into();
            assert!(!sub.valid());
        }
        for ip in [
            "127.0.0.1",
            "100.85.2.3",
            "192.168.1.1",
            "10.0.0.1",
            "::1",
            "fe80::1",
            "::ffff:127.0.0.1",
            "fd7a:115c:a1e0::1",
            "2002:7f00:1::",
        ] {
            assert!(!public_ip(ip.parse().unwrap()));
        }
    }
}

#[cfg(test)]
mod retry_tests;

#[cfg(test)]
mod native_tests;
