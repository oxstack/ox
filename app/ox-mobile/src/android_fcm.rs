//! Opt-in Android Firebase Cloud Messaging adapter.
//!
//! The Firebase SDK is packaged only by `build-android-fcm.sh`, and this
//! module is compiled only with the `android-fcm` feature that the pilot
//! build enables. The Java side owns every Firebase call. Rust receives typed
//! events through the same `#[no_mangle]` JNI callbacks that the QR camera
//! bridge uses, and exposes one bounded subscription to the GPUI caller.
//!
//! Nothing here starts registration, requests permission or reads an intent
//! at import time. `register`, `unregister`, `request_notification_permission`
//! and `capture_launch_intent` are the explicit entry points a settings screen
//! or launch path will call. The first three take a monotonic operation id
//! from [`next_operation`]; Java echoes it in the completion, so a late result
//! is attributed to the request that actually produced it.
//!
//! The hub keeps one bounded inbox as its only event store. Publishing
//! appends to it and signals a one-slot wake channel; a subscription reads
//! from the inbox itself when it receives, so a full wake slot cannot strand
//! an event. Subscribing again replaces the previous subscription.
//!
//! Firebase Messaging 26.0.2 calls `onRegistered(String)` with a Firebase
//! installation ID. That identifier is not the legacy FCM registration
//! token, and no legacy token API is used here. The explicit registration
//! path completes `FirebaseMessaging.register()` and then reads
//! `FirebaseInstallations.getId()` under the same operation. The untagged
//! service callback is only an [`Event::RegistrationHint`]: it has no
//! operation and can never mark this phone enrolled. The identifier is
//! opaque, bounded and redacted from `Debug`; it is never logged.

#![allow(dead_code)] // The settings UI that consumes this API is a follow-up.

use crate::approval_routing::TapHint;
use std::{
    collections::VecDeque,
    fmt,
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicU64, Ordering},
    },
};

/// One monotonic request id allocated before a permission, register or
/// unregister call crosses the Java boundary.
///
/// Java echoes the same number in the completion callback, so a late
/// completion from an earlier request can never be mistaken for the request
/// that is active now. Ids are process-wide, so replacing a settings screen
/// does not restart the sequence.
static NEXT_OPERATION: AtomicU64 = AtomicU64::new(0);

/// Allocate the next operation id. The first id is 1 and zero is never used.
pub fn next_operation() -> u64 {
    loop {
        // `fetch_add` returns the previous value; adding one makes the first
        // call return 1. A wrap to zero retries rather than reusing zero.
        let operation = NEXT_OPERATION
            .fetch_add(1, Ordering::Relaxed)
            .wrapping_add(1);
        if operation != 0 {
            return operation;
        }
    }
}

/// The canonical opaque approval reference length carried by a typed intent.
pub const APPROVAL_REF_LEN: usize = 43;
/// The marker Java puts in front of a session alert launch envelope.
const SESSION_MARKER: &str = "session";
/// Final base64url characters whose two spare bits are zero. A canonical
/// 32-byte SHA-256 reference re-encodes unchanged only when the last sextet
/// has these low bits clear, matching `ox_host_web::approval_ref::is_ref`.
const CANONICAL_REF_TAILS: &[u8] = b"AEIMQUYcgkosw048";
/// Keep only the most recent refs when deduplicating launch intents.
pub const MAX_RECENT_ALERTS: usize = 16;
/// Keep at most this many events until the Rust caller drains them.
pub const MAX_PENDING_EVENTS: usize = 64;
/// The relay's routing-token pattern bounds a Firebase installation ID.
pub const REGISTRATION_ID_MAX_LEN: usize = 512;

/// A Firebase installation ID from `FirebaseMessagingService.onRegistered`.
///
/// This is deliberately a different type from a legacy registration token.
#[derive(Clone, PartialEq, Eq)]
pub struct RegistrationId(String);

impl RegistrationId {
    fn parse(value: &str) -> Option<Self> {
        let len = value.len();
        if !(8..=REGISTRATION_ID_MAX_LEN).contains(&len) {
            return None;
        }
        value
            .bytes()
            .all(|byte| (0x21..=0x7e).contains(&byte))
            .then(|| Self(value.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for RegistrationId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("RegistrationId(<redacted>)")
    }
}

/// A canonical 43-character base64url approval reference from a notification.
#[derive(Clone, PartialEq, Eq)]
pub struct ApprovalRef(String, TapHint, Option<ApprovalDecision>);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ApprovalDecision {
    AllowOnce,
    Deny,
}

impl ApprovalRef {
    pub fn parse(value: &str) -> Option<Self> {
        let bytes = value.as_bytes();
        if bytes.len() != APPROVAL_REF_LEN {
            return None;
        }
        if !bytes
            .iter()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(*byte, b'-' | b'_'))
        {
            return None;
        }
        // 43 base64url characters carry 256 bits plus two spare bits. Only a
        // final character whose spare bits are zero is the canonical spelling
        // of the 32-byte digest; `a` repeated 43 times, for example, decodes to
        // 32 bytes but re-encodes differently.
        CANONICAL_REF_TAILS
            .contains(&bytes[APPROVAL_REF_LEN - 1])
            .then(|| Self(value.to_owned(), TapHint::Legacy, None))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub(crate) fn pairing_hint(&self) -> &TapHint {
        &self.1
    }

    pub(crate) fn decision(&self) -> Option<ApprovalDecision> {
        self.2
    }

    /// Only the non-exported, authenticated notification activity calls this.
    fn from_decision(reference: &str, hint: &str, code: i32) -> Option<Self> {
        let approval = Self::parse(reference)?;
        let hint = TapHint::present(Some(hint));
        if !matches!(hint, TapHint::Routed(_)) {
            return None;
        }
        let decision = match code {
            1 => ApprovalDecision::AllowOnce,
            2 => ApprovalDecision::Deny,
            _ => return None,
        };
        Some(Self(approval.0, hint, Some(decision)))
    }

    fn from_intent(values: &[String]) -> Option<Self> {
        match values {
            [reference] => Self::parse(reference),
            [reference, hint] => Self::parse(reference)
                .map(|reference| Self(reference.0, TapHint::present(Some(hint)), None)),
            _ => None,
        }
    }
}

impl fmt::Debug for ApprovalRef {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("ApprovalRef(<redacted>)")
    }
}

/// The session kind a future FCM session alert launch may carry.
///
/// Only kinds the relay can send for a session are accepted, so an approval
/// or question kind cannot ride a session reference.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SessionKind {
    Finished,
    Failed,
    GoalReached,
}

impl SessionKind {
    fn parse(value: &str) -> Option<Self> {
        match value {
            "finished" => Some(Self::Finished),
            "failed" => Some(Self::Failed),
            "goal_reached" => Some(Self::GoalReached),
            _ => None,
        }
    }
}

/// A canonical session reference with the exact per-pairing hint from a
/// launch intent.
///
/// A session alert is only ever opened through the signed follow-tap path,
/// which needs the pairing hint. An unpaired or malformed session envelope is
/// rejected instead of falling back to legacy approval routing.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct SessionAlertRef(ApprovalRef, TapHint, SessionKind);

impl SessionAlertRef {
    fn parse(reference: &str, hint: TapHint, kind: SessionKind) -> Option<Self> {
        if !matches!(hint, TapHint::Routed(_)) {
            return None;
        }
        ApprovalRef::parse(reference).map(|reference| Self(reference, hint, kind))
    }

    pub(crate) fn as_str(&self) -> &str {
        self.0.as_str()
    }

    pub(crate) fn pairing_hint(&self) -> &TapHint {
        &self.1
    }
}

impl fmt::Debug for SessionAlertRef {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("SessionAlertRef(<redacted>)")
    }
}

/// One typed notification launch the app may follow.
///
/// It names a reference without a prompt, token or command. The private
/// activity can also supply the user's notification decision.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum AlertTap {
    Approval(ApprovalRef),
    Session(SessionAlertRef),
}

impl AlertTap {
    fn same_delivery(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Approval(left), Self::Approval(right)) => {
                left.as_str() == right.as_str()
                    && left.pairing_hint() == right.pairing_hint()
                    && left.decision().is_some() == right.decision().is_some()
            }
            _ => self == other,
        }
    }

    fn from_intent(values: &[String]) -> Option<Self> {
        match values {
            [marker, kind, reference, hint] if marker == SESSION_MARKER => {
                let kind = SessionKind::parse(kind)?;
                SessionAlertRef::parse(reference, TapHint::present(Some(hint)), kind)
                    .map(Self::Session)
            }
            _ => ApprovalRef::from_intent(values).map(Self::Approval),
        }
    }
}

/// The Android 13+ notification permission as the settings UI will show it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NotificationPermission {
    NotRequired,
    NotRequested,
    Granted,
    Denied,
    Unknown,
}

impl NotificationPermission {
    pub(crate) fn from_code(code: i32) -> Self {
        match code {
            0 => Self::NotRequired,
            1 => Self::NotRequested,
            2 => Self::Granted,
            3 => Self::Denied,
            _ => Self::Unknown,
        }
    }

    pub fn allows_alerts(self) -> bool {
        matches!(self, Self::NotRequired | Self::Granted)
    }
}

/// A Firebase failure reduced to a stable category.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FcmError {
    pub code: i32,
}

/// Typed events handed from the Java adapter to the Rust caller.
///
/// Every completion that can change enrollment carries the monotonic
/// operation id of the explicit request that produced it. `RegistrationHint`
/// is the one exception: it comes from the SDK's untagged service callback
/// and is never an enrollment authority.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    Registered {
        operation: u64,
        id: RegistrationId,
    },
    Unregistered {
        operation: u64,
    },
    RegistrationFailed {
        operation: u64,
        error: FcmError,
    },
    NotificationPermission {
        operation: u64,
        permission: NotificationPermission,
    },
    /// An untagged `FirebaseMessagingService.onRegistered(String)` callback.
    ///
    /// The SDK delivers it without the operation that asked for it, so it is
    /// only a diagnostic or refresh hint. It carries no installation id and
    /// must never mark this phone enrolled.
    RegistrationHint,
    ApprovalRef(ApprovalRef),
    /// A completed, failed or goal-reached session alert launch.
    SessionAlert(SessionAlertRef),
}

impl Event {
    /// The launch tap this event carries, if it is one.
    fn as_tap(&self) -> Option<AlertTap> {
        match self {
            Self::ApprovalRef(reference) => Some(AlertTap::Approval(reference.clone())),
            Self::SessionAlert(alert) => Some(AlertTap::Session(alert.clone())),
            _ => None,
        }
    }
}

#[derive(Debug, Default)]
struct RecentRefs {
    refs: VecDeque<AlertTap>,
}

impl RecentRefs {
    /// Remember a ref and report whether it is new.
    fn insert(&mut self, value: AlertTap) -> bool {
        if self.refs.iter().any(|seen| seen.same_delivery(&value)) {
            return false;
        }
        self.refs.push_back(value);
        if self.refs.len() > MAX_RECENT_ALERTS {
            self.refs.pop_front();
        }
        true
    }
}

#[derive(Debug)]
pub(crate) struct Inbox {
    events: VecDeque<Event>,
    refs: RecentRefs,
}

impl Inbox {
    pub(crate) const fn new() -> Self {
        Self {
            events: VecDeque::new(),
            refs: RecentRefs {
                refs: VecDeque::new(),
            },
        }
    }

    /// Buffer an event and report whether it was accepted.
    ///
    /// Approval refs are deduplicated against the bounded recent set. When the
    /// queue is full, a non-ref event is dropped before any approval ref, and
    /// an incoming ref evicts the oldest ref only when the queue holds refs
    /// only. Every structure stays bounded.
    pub(crate) fn push(&mut self, event: Event) -> bool {
        if let Some(tap) = event.as_tap() {
            if self.events.iter().any(|pending| {
                pending
                    .as_tap()
                    .is_some_and(|value| value.same_delivery(&tap))
            }) {
                return false;
            }
            if !self.refs.insert(tap) {
                return false;
            }
        }
        if self.events.len() >= MAX_PENDING_EVENTS {
            match self
                .events
                .iter()
                .position(|pending| pending.as_tap().is_none())
            {
                Some(index) => {
                    self.events.remove(index);
                }
                None if event.as_tap().is_some() => {
                    self.events.pop_front();
                }
                None => return false,
            }
        }
        self.events.push_back(event);
        true
    }

    pub(crate) fn pop_front(&mut self) -> Option<Event> {
        self.events.pop_front()
    }

    pub(crate) fn drain(&mut self) -> Vec<Event> {
        self.events.drain(..).collect()
    }

    /// Remove registration, permission, failure and hint events, leaving
    /// approval refs queued for their own consumer.
    ///
    /// The settings screen must never consume a tap as a side effect of
    /// refreshing enrollment, so a tap stays pending until the tap path asks
    /// for it.
    pub(crate) fn drain_controls(&mut self) -> Vec<Event> {
        let mut controls = Vec::new();
        let mut refs = VecDeque::with_capacity(self.events.len());
        for event in self.events.drain(..) {
            if event.as_tap().is_some() {
                refs.push_back(event);
            } else {
                controls.push(event);
            }
        }
        self.events = refs;
        controls
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.events.len()
    }
}

/// Bounded hand-off from Java callbacks to the one active GPUI subscription.
///
/// The inbox is the source of truth. Publishing only appends to it and then
/// signals the one-slot wake channel, so a full wake slot never holds back an
/// event. Subscribing again replaces the previous subscription: the old
/// wrapper cannot take anything afterwards, and events still buffered belong
/// to the replacement.
#[derive(Debug)]
pub(crate) struct Hub {
    shared: Arc<Shared>,
}

#[derive(Debug)]
struct Shared {
    state: Mutex<State>,
}

#[derive(Debug)]
struct State {
    inbox: Inbox,
    generation: u64,
    wake: Option<flume::Sender<()>>,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

impl Hub {
    pub(crate) fn new() -> Self {
        Self {
            shared: Arc::new(Shared {
                state: Mutex::new(State {
                    inbox: Inbox::new(),
                    generation: 0,
                    wake: None,
                }),
            }),
        }
    }

    /// Buffer one event and wake the active subscription.
    pub(crate) fn publish(&mut self, event: Event) {
        let wake = {
            let mut state = self.shared.lock();
            if !state.inbox.push(event) {
                return;
            }
            state.wake.clone()
        };
        if let Some(wake) = wake {
            // A full slot means a wake is already pending; a disconnected
            // receiver has nobody to wake. Either way the inbox keeps the
            // event for the next subscription.
            let _ = wake.try_send(());
        }
    }

    /// Create the one active subscription and hand it everything buffered.
    ///
    /// Calling this again disconnects the previous subscription, which can
    /// never take an event again. Anything left in the inbox is delivered to
    /// this new subscription.
    pub(crate) fn subscribe(&mut self) -> Subscription {
        let (wake, receiver) = flume::bounded(1);
        let (generation, previous) = {
            let mut state = self.shared.lock();
            state.generation = state.generation.wrapping_add(1);
            let generation = state.generation;
            let previous = state.wake.replace(wake);
            (generation, previous)
        };
        // Dropping the old sender wakes a receiver waiting on it. Do it
        // outside the lock so no waker can re-enter the hub while it is held.
        drop(previous);
        Subscription {
            shared: Arc::clone(&self.shared),
            wake: receiver,
            generation,
        }
    }

    fn discard_taps(&mut self) {
        self.shared
            .lock()
            .inbox
            .events
            .retain(|event| event.as_tap().is_none());
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Events {
    pub(crate) controls: Vec<Event>,
    pub(crate) tap: Option<AlertTap>,
}

/// The one active event subscription returned by [`Hub::subscribe`].
///
/// It reads directly from the hub's bounded inbox, so the wake slot can never
/// hold an event back. A wrapper whose subscription has been replaced reports
/// `Disconnected` and never consumes an event again.
#[derive(Debug)]
pub struct Subscription {
    shared: Arc<Shared>,
    wake: flume::Receiver<()>,
    generation: u64,
}

impl Subscription {
    /// Drain the single consumer's inbox. Keep every control in order and
    /// at most the most recent tap.
    pub async fn recv_events(&self) -> Result<Events, flume::RecvError> {
        loop {
            match self.take_events() {
                Ok(events) if !events.controls.is_empty() || events.tap.is_some() => {
                    return Ok(events);
                }
                Ok(_) => {}
                Err(_) => return Err(flume::RecvError::Disconnected),
            }
            self.wake.recv_async().await?;
        }
    }

    fn take_events(&self) -> Result<Events, flume::TryRecvError> {
        let mut state = self.shared.lock();
        if state.generation != self.generation {
            return Err(flume::TryRecvError::Disconnected);
        }
        let mut events = Events::default();
        while let Some(event) = state.inbox.pop_front() {
            if let Some(tap) = event.as_tap() {
                events.tap = Some(tap);
            } else {
                events.controls.push(event);
            }
        }
        Ok(events)
    }

    /// Take the oldest retained event, or report that none is waiting.
    pub fn try_recv(&self) -> Result<Event, flume::TryRecvError> {
        self.take()?.ok_or(flume::TryRecvError::Empty)
    }

    /// Wait for the oldest retained event.
    ///
    /// The inbox lock is released before awaiting the wake slot. A replaced
    /// subscription returns `Disconnected` instead of handing events to the
    /// old caller.
    pub async fn recv_async(&self) -> Result<Event, flume::RecvError> {
        loop {
            match self.take() {
                Ok(Some(event)) => return Ok(event),
                Ok(None) => {}
                Err(_) => return Err(flume::RecvError::Disconnected),
            }
            if self.wake.recv_async().await.is_err() {
                return Err(flume::RecvError::Disconnected);
            }
        }
    }

    fn take(&self) -> Result<Option<Event>, flume::TryRecvError> {
        let mut state = self.shared.lock();
        if state.generation != self.generation {
            return Err(flume::TryRecvError::Disconnected);
        }
        Ok(state.inbox.pop_front())
    }

    /// Take every pending non-tap event, leaving approval refs queued.
    ///
    /// The enrollment screen uses this so a settings refresh cannot consume a
    /// notification tap. A replaced subscription reports `Disconnected`.
    pub fn drain_controls(&self) -> Result<Vec<Event>, flume::TryRecvError> {
        let mut state = self.shared.lock();
        if state.generation != self.generation {
            return Err(flume::TryRecvError::Disconnected);
        }
        Ok(state.inbox.drain_controls())
    }

    /// Wait until at least one non-tap event is pending, then take them all.
    ///
    /// Taps stay in the inbox and are not returned. The wake slot is the only
    /// signal; a wake caused by a tap alone makes one empty pass and then
    /// waits again, so a pending tap cannot spin the caller.
    pub async fn recv_controls(&self) -> Result<Vec<Event>, flume::RecvError> {
        loop {
            match self.drain_controls() {
                Ok(events) if !events.is_empty() => return Ok(events),
                Ok(_) => {}
                Err(_) => return Err(flume::RecvError::Disconnected),
            }
            if self.wake.recv_async().await.is_err() {
                return Err(flume::RecvError::Disconnected);
            }
        }
    }
}

#[cfg(target_os = "android")]
mod android {
    use super::{
        AlertTap, ApprovalRef, Event, FcmError, Hub, NotificationPermission, RegistrationId,
        Subscription,
    };
    use jni::{
        EnvUnowned,
        errors::ThrowRuntimeExAndDefault,
        objects::{JClass, JObject, JObjectArray, JString, JValue},
    };
    use std::sync::{LazyLock, Mutex, MutexGuard};

    static HUB: LazyLock<Mutex<Hub>> = LazyLock::new(|| Mutex::new(Hub::new()));

    fn hub() -> MutexGuard<'static, Hub> {
        HUB.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Subscribe to typed registration, permission and approval-ref events.
    pub fn events() -> Subscription {
        hub().subscribe()
    }

    pub fn discard_pending_taps() {
        hub().discard_taps();
    }

    /// Ask Firebase to register under one explicit operation.
    ///
    /// Java completes the Firebase registration Task and then reads
    /// `FirebaseInstallations.getId()` under the same operation, so the
    /// installation id Rust receives belongs to this exact request.
    pub fn register(operation: u64) {
        if call_cloud_method("register", operation).is_err() {
            hub().publish(Event::RegistrationFailed {
                operation,
                error: FcmError { code: -1 },
            });
        }
    }

    /// Ask Firebase to unregister under one explicit operation.
    pub fn unregister(operation: u64) {
        if call_cloud_method("unregister", operation).is_err() {
            hub().publish(Event::RegistrationFailed {
                operation,
                error: FcmError { code: -1 },
            });
        }
    }

    /// Read the current notification permission without prompting.
    pub fn notification_permission() -> NotificationPermission {
        match notification_permission_code() {
            Ok(code) => NotificationPermission::from_code(code),
            Err(_) => NotificationPermission::Unknown,
        }
    }

    /// Ask Java to show the Android 13+ permission prompt once under one
    /// operation. Java keeps one ticket in flight, bounds the wait and reports
    /// the result (or `Unknown` on timeout or lifecycle cancellation) through
    /// `nativeOnResult`, so no worker thread waits on an OS prompt that may
    /// never answer.
    pub fn request_notification_permission(operation: u64) {
        if request_permission(operation).is_err() {
            hub().publish(Event::NotificationPermission {
                operation,
                permission: NotificationPermission::Unknown,
            });
        }
    }

    /// Capture the typed alert on activity creation or when Android delivers
    /// a new intent to the running activity. An FCM tap carries the relay's exact
    /// `android.notification.click_action` and either its
    /// `android.data.approval_ref` extra or a session envelope with
    /// `session_ref`, `kind` and the exact `pairing_hint`. The Java side
    /// validates the action, the extras' types, the canonical 43-character
    /// reference and the known session kind, then deduplicates a bounded
    /// store. A launch is an untrusted hint: nothing here approves, denies or
    /// routes anything.
    pub fn capture_launch_intent() {
        let Ok(values) = alert_fields_from_launch_intent() else {
            return;
        };
        match AlertTap::from_intent(&values) {
            Some(AlertTap::Approval(reference)) => hub().publish(Event::ApprovalRef(reference)),
            Some(AlertTap::Session(alert)) => hub().publish(Event::SessionAlert(alert)),
            None => {}
        }
    }

    #[unsafe(no_mangle)]
    pub extern "system" fn Java_dev_ox_mobile_OXAlertActivity_nativeCaptureAlert(
        _env: EnvUnowned<'_>,
        _class: JClass<'_>,
    ) {
        capture_launch_intent();
    }

    #[unsafe(no_mangle)]
    pub extern "system" fn Java_dev_ox_mobile_OXApprovalActionActivity_nativeCaptureDecision<
        'local,
    >(
        mut env: EnvUnowned<'local>,
        _class: JClass<'local>,
        reference: JString<'local>,
        hint: JString<'local>,
        decision: jni::sys::jint,
    ) -> jni::sys::jboolean {
        env.with_env(|env| -> jni::errors::Result<jni::sys::jboolean> {
            if let (Ok(reference), Ok(hint)) =
                (reference.try_to_string(env), hint.try_to_string(env))
                && let Some(approval) = ApprovalRef::from_decision(&reference, &hint, decision)
            {
                hub().publish(Event::ApprovalRef(approval));
                return Ok(true);
            }
            Ok(false)
        })
        .resolve::<ThrowRuntimeExAndDefault>()
    }

    pub fn show_approval_notice(message: &'static str) {
        use gpui_mobile::android::jni as bridge;

        let _ = bridge::with_env(|env| {
            let activity = bridge::activity(env)?;
            let class = bridge::find_app_class(env, "dev.ox.mobile.OXApprovalNotice")?;
            let message = env.new_string(message).map_err(|error| error.to_string())?;
            env.call_static_method(
                &class,
                jni::jni_str!("show"),
                jni::jni_sig!("(Landroid/app/Activity;Ljava/lang/String;)V"),
                &[JValue::Object(&activity), JValue::Object(message.as_ref())],
            )
            .map_err(|error| {
                env.exception_clear();
                error.to_string()
            })?;
            Ok(())
        });
    }

    fn call_cloud_method(method: &'static str, operation: u64) -> Result<(), String> {
        gpui_mobile::android::jni::with_env(|env| {
            let class =
                gpui_mobile::android::jni::find_app_class(env, "dev.ox.mobile.OXCloudMessaging")?;
            let argument = JValue::Long(operation as jni::sys::jlong);
            let result = match method {
                "register" => env.call_static_method(
                    &class,
                    jni::jni_str!("register"),
                    jni::jni_sig!("(J)V"),
                    &[argument],
                ),
                "unregister" => env.call_static_method(
                    &class,
                    jni::jni_str!("unregister"),
                    jni::jni_sig!("(J)V"),
                    &[argument],
                ),
                _ => return Err("unknown Cloud Messaging method".into()),
            };
            result.map(|_| ()).map_err(|error| {
                env.exception_clear();
                error.to_string()
            })
        })
    }

    fn notification_permission_code() -> Result<i32, String> {
        gpui_mobile::android::jni::with_env(|env| {
            let activity = gpui_mobile::android::jni::activity(env)?;
            let class = gpui_mobile::android::jni::find_app_class(
                env,
                "dev.ox.mobile.OXNotificationPermission",
            )?;
            env.call_static_method(
                &class,
                jni::jni_str!("status"),
                jni::jni_sig!("(Landroid/app/Activity;)I"),
                &[JValue::Object(&activity)],
            )
            .and_then(|value| value.i())
            .map_err(|error| {
                env.exception_clear();
                error.to_string()
            })
        })
    }

    fn request_permission(operation: u64) -> Result<(), String> {
        gpui_mobile::android::jni::with_env(|env| {
            let activity = gpui_mobile::android::jni::activity(env)?;
            let class = gpui_mobile::android::jni::find_app_class(
                env,
                "dev.ox.mobile.OXNotificationPermission",
            )?;
            env.call_static_method(
                &class,
                jni::jni_str!("request"),
                jni::jni_sig!("(Landroid/app/Activity;J)V"),
                &[
                    JValue::Object(&activity),
                    JValue::Long(operation as jni::sys::jlong),
                ],
            )
            .map(|_| ())
            .map_err(|error| {
                env.exception_clear();
                error.to_string()
            })
        })
    }

    fn alert_fields_from_launch_intent() -> Result<Vec<String>, String> {
        gpui_mobile::android::jni::with_env(|env| {
            let activity = gpui_mobile::android::jni::activity(env)?;
            let class =
                gpui_mobile::android::jni::find_app_class(env, "dev.ox.mobile.OXApprovalIntents")?;
            let value = env
                .call_static_method(
                    &class,
                    jni::jni_str!("capture"),
                    jni::jni_sig!("(Landroid/app/Activity;)[Ljava/lang/String;"),
                    &[JValue::Object(&activity)],
                )
                .and_then(|value| value.l())
                .map_err(|error| {
                    env.exception_clear();
                    error.to_string()
                })?;
            if value.is_null() {
                return Ok(Vec::new());
            }
            let array = unsafe { JObjectArray::<JObject>::from_raw(env, value.as_raw()) };
            let len = array.len(env).map_err(|error| error.to_string())?;
            if len > 4 {
                return Ok(Vec::new());
            }
            let mut fields = Vec::with_capacity(len);
            for index in 0..len {
                let item = array
                    .get_element(env, index)
                    .map_err(|error| error.to_string())?;
                let value = gpui_mobile::android::jni::get_string(env, &item);
                fields.push(value);
            }
            Ok(fields)
        })
    }

    #[unsafe(no_mangle)]
    pub extern "system" fn Java_dev_ox_mobile_OXCloudMessagingService_nativeOnRegistered<'local>(
        mut env: EnvUnowned<'local>,
        _class: JClass<'local>,
        operation: jni::sys::jlong,
        value: JString<'local>,
    ) {
        env.with_env(|env| -> jni::errors::Result<()> {
            if let Ok(value) = value.try_to_string(env)
                && let Some(registration_id) = RegistrationId::parse(&value)
            {
                hub().publish(Event::Registered {
                    operation: operation as u64,
                    id: registration_id,
                });
            }
            Ok(())
        })
        .resolve::<ThrowRuntimeExAndDefault>();
    }

    /// The SDK's untagged service callback. It carries no operation and is
    /// published only as a hint, never as an enrollment completion.
    #[unsafe(no_mangle)]
    pub extern "system" fn Java_dev_ox_mobile_OXCloudMessagingService_nativeOnRegistrationHint(
        _env: EnvUnowned<'_>,
        _class: JClass<'_>,
    ) {
        hub().publish(Event::RegistrationHint);
    }

    #[unsafe(no_mangle)]
    pub extern "system" fn Java_dev_ox_mobile_OXCloudMessagingService_nativeOnUnregistered(
        _env: EnvUnowned<'_>,
        _class: JClass<'_>,
        operation: jni::sys::jlong,
    ) {
        hub().publish(Event::Unregistered {
            operation: operation as u64,
        });
    }

    #[unsafe(no_mangle)]
    pub extern "system" fn Java_dev_ox_mobile_OXCloudMessagingService_nativeOnRegistrationFailed(
        _env: EnvUnowned<'_>,
        _class: JClass<'_>,
        operation: jni::sys::jlong,
        code: jni::sys::jint,
    ) {
        hub().publish(Event::RegistrationFailed {
            operation: operation as u64,
            error: FcmError { code },
        });
    }

    #[unsafe(no_mangle)]
    pub extern "system" fn Java_dev_ox_mobile_OXNotificationPermission_nativeOnResult(
        _env: EnvUnowned<'_>,
        _class: JClass<'_>,
        operation: jni::sys::jlong,
        code: jni::sys::jint,
    ) {
        hub().publish(Event::NotificationPermission {
            operation: operation as u64,
            permission: NotificationPermission::from_code(code),
        });
    }
}

#[cfg(target_os = "android")]
pub use android::{
    capture_launch_intent, discard_pending_taps, events, notification_permission, register,
    request_notification_permission, show_approval_notice, unregister,
};

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        sync::{Arc, Condvar, Mutex},
        task::{Context, Poll, Wake, Waker},
        time::{Duration, Instant},
    };

    const B64URL: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

    /// Encode a reference fixture exactly as the host's SHA-256 ref is encoded.
    fn base64url(bytes: &[u8]) -> String {
        let mut encoded = String::with_capacity(bytes.len().div_ceil(3) * 4);
        for chunk in bytes.chunks(3) {
            let first = chunk[0] as u32;
            let second = chunk.get(1).copied().unwrap_or(0) as u32;
            let third = chunk.get(2).copied().unwrap_or(0) as u32;
            let value = (first << 16) | (second << 8) | third;
            encoded.push(B64URL[((value >> 18) & 0x3f) as usize] as char);
            encoded.push(B64URL[((value >> 12) & 0x3f) as usize] as char);
            if chunk.len() > 1 {
                encoded.push(B64URL[((value >> 6) & 0x3f) as usize] as char);
            }
            if chunk.len() > 2 {
                encoded.push(B64URL[(value & 0x3f) as usize] as char);
            }
        }
        encoded
    }

    fn canonical_ref(seed: u8) -> String {
        base64url(&[seed; 32])
    }

    fn reference(seed: u8) -> ApprovalRef {
        ApprovalRef::parse(&canonical_ref(seed)).expect("valid fixture ref")
    }

    #[test]
    fn notification_decisions_require_routing_and_only_accept_the_first_choice() {
        let reference = canonical_ref(3);
        let hint = canonical_ref(4);
        assert!(ApprovalRef::from_decision(&reference, "", 1).is_none());
        assert!(ApprovalRef::from_decision(&reference, &hint, 0).is_none());
        assert!(ApprovalRef::from_decision("bad", &hint, 2).is_none());
        let review = ApprovalRef::from_intent(&[reference.clone(), hint.clone()]).unwrap();
        assert_eq!(review.decision(), None);
        let allow = ApprovalRef::from_decision(&reference, &hint, 1).unwrap();
        let deny = ApprovalRef::from_decision(&reference, &hint, 2).unwrap();
        assert_eq!(allow.decision(), Some(ApprovalDecision::AllowOnce));
        assert_eq!(deny.decision(), Some(ApprovalDecision::Deny));
        let mut inbox = Inbox::new();
        assert!(inbox.push(Event::ApprovalRef(review.clone())));
        assert!(inbox.push(Event::ApprovalRef(allow.clone())));
        assert!(!inbox.push(Event::ApprovalRef(deny.clone())));
        assert_eq!(inbox.pop_front(), Some(Event::ApprovalRef(review)));
        assert_eq!(inbox.pop_front(), Some(Event::ApprovalRef(allow)));
        assert!(!inbox.push(Event::ApprovalRef(deny)));
    }

    #[test]
    fn typed_intent_keeps_a_malformed_hint_distinct_from_a_legacy_tap() {
        let reference = canonical_ref(0);
        let hint = canonical_ref(1);
        let legacy = ApprovalRef::from_intent(std::slice::from_ref(&reference)).unwrap();
        let invalid = ApprovalRef::from_intent(&[reference.clone(), String::new()]).unwrap();
        let routed = ApprovalRef::from_intent(&[reference, hint.clone()]).unwrap();
        assert_eq!(legacy.pairing_hint(), &TapHint::Legacy);
        assert_eq!(invalid.pairing_hint(), &TapHint::Malformed);
        assert_eq!(routed.pairing_hint(), &TapHint::present(Some(&hint)));
        assert_ne!(legacy, routed);
        assert!(!format!("{routed:?}").contains(&hint));
    }

    /// The exact `String[]` the Java pilot returns for a session launch.
    fn session_envelope(kind: &str, reference: &str, hint: &str) -> Vec<String> {
        vec![
            SESSION_MARKER.to_owned(),
            kind.to_owned(),
            reference.to_owned(),
            hint.to_owned(),
        ]
    }

    /// The beta relay envelope the Java pilot reads before deduplication.
    const BETA_SESSION_ENVELOPE: &str =
        include_str!("../tests/fixtures/fcm-session-alert-beta.json");

    #[test]
    fn the_beta_session_envelope_is_accepted_with_its_exact_hint() {
        let envelope: serde_json::Value = serde_json::from_str(BETA_SESSION_ENVELOPE).unwrap();
        assert_eq!(envelope["click_action"], "dev.ox.mobile.action.APPROVAL");
        let fields = session_envelope(
            envelope["kind"].as_str().unwrap(),
            envelope["session_ref"].as_str().unwrap(),
            envelope["pairing_hint"].as_str().unwrap(),
        );
        let Some(AlertTap::Session(alert)) = AlertTap::from_intent(&fields) else {
            panic!("the beta session envelope must not open an approval");
        };
        assert_eq!(alert.as_str(), envelope["session_ref"].as_str().unwrap());
        assert_eq!(
            alert.pairing_hint(),
            &TapHint::present(envelope["pairing_hint"].as_str())
        );
    }

    #[test]
    fn a_session_launch_accepts_only_known_kinds_a_canonical_ref_and_an_exact_hint() {
        let reference = canonical_ref(2);
        let hint = canonical_ref(3);
        for kind in ["finished", "failed", "goal_reached"] {
            let tap = AlertTap::from_intent(&session_envelope(kind, &reference, &hint))
                .expect("valid session envelope");
            let AlertTap::Session(alert) = tap else {
                panic!("a session envelope must not become an approval");
            };
            assert_eq!(alert.as_str(), reference);
            assert_eq!(alert.pairing_hint(), &TapHint::present(Some(&hint)));
            assert!(!format!("{alert:?}").contains(&hint));
            assert!(!format!("{alert:?}").contains(&reference));
        }

        // A wrong marker is not an approval and not a session.
        assert!(
            AlertTap::from_intent(&[
                String::from("approval"),
                "finished".into(),
                reference.clone(),
                hint.clone()
            ])
            .is_none()
        );
        // An approval or question kind cannot ride a session reference.
        for kind in ["approval", "question", ""] {
            assert!(
                AlertTap::from_intent(&session_envelope(kind, &reference, &hint)).is_none(),
                "accepted kind {kind:?}"
            );
        }
        // No legacy unpaired session routing: the hint is required and exact.
        assert!(
            AlertTap::from_intent(&session_envelope("finished", &reference, "")).is_none(),
            "a session launch must not fall back to the legacy unpaired path"
        );
        assert!(
            AlertTap::from_intent(&session_envelope("finished", &reference, "short")).is_none()
        );
        // The reference keeps the canonical 43-character validation.
        assert!(
            AlertTap::from_intent(&session_envelope("finished", &"a".repeat(43), &hint)).is_none()
        );
        assert!(AlertTap::from_intent(&session_envelope("finished", "short", &hint)).is_none());
    }

    #[test]
    fn session_taps_share_the_bounded_queue_dedupe_and_newest_tap_rule() {
        let hint = canonical_ref(4);
        let first = session_envelope("finished", &canonical_ref(5), &hint);
        let second = session_envelope("goal_reached", &canonical_ref(6), &hint);
        let parse = |fields: &[String]| match AlertTap::from_intent(fields) {
            Some(tap) => tap,
            None => panic!("valid session envelope"),
        };

        let mut hub = Hub::new();
        let receiver = hub.subscribe();
        hub.publish(match parse(&first) {
            AlertTap::Session(alert) => Event::SessionAlert(alert),
            AlertTap::Approval(_) => unreachable!(),
        });
        hub.publish(match parse(&first) {
            AlertTap::Session(alert) => Event::SessionAlert(alert),
            AlertTap::Approval(_) => unreachable!(),
        });
        hub.publish(match parse(&second) {
            AlertTap::Session(alert) => Event::SessionAlert(alert),
            AlertTap::Approval(_) => unreachable!(),
        });
        hub.publish(Event::Unregistered { operation: 1 });

        assert_eq!(
            receiver.take_events(),
            Ok(Events {
                controls: vec![Event::Unregistered { operation: 1 }],
                tap: Some(parse(&second)),
            }),
            "a repeated session launch is deduplicated and only the newest tap survives"
        );

        let mut hub = Hub::new();
        let receiver = hub.subscribe();
        for code in 0..MAX_PENDING_EVENTS as i32 {
            hub.publish(Event::RegistrationFailed {
                operation: code as u64,
                error: FcmError { code },
            });
        }
        let tap = parse(&first);
        hub.publish(match &tap {
            AlertTap::Session(alert) => Event::SessionAlert(alert.clone()),
            AlertTap::Approval(_) => unreachable!(),
        });
        let received: Vec<_> = std::iter::from_fn(|| receiver.try_recv().ok()).collect();
        assert_eq!(received.len(), MAX_PENDING_EVENTS);
        assert_eq!(
            received.last(),
            Some(&Event::SessionAlert(match &tap {
                AlertTap::Session(alert) => alert.clone(),
                AlertTap::Approval(_) => unreachable!(),
            })),
            "a session tap is kept when the bounded queue overflows"
        );
    }

    #[test]
    fn approval_refs_accept_only_canonical_43_character_base64url() {
        let zero = canonical_ref(0);
        assert_eq!(zero.len(), APPROVAL_REF_LEN);
        assert!(ApprovalRef::parse(&zero).is_some());
        assert!(ApprovalRef::parse(&canonical_ref(0xff)).is_some());
        assert!(ApprovalRef::parse(&format!("{}A", "A".repeat(42))).is_some());
        let with_url_chars = format!("{}-_A", "A".repeat(40));
        assert!(ApprovalRef::parse(&with_url_chars).is_some());

        // Every canonical tail has its two spare bits clear.
        for tail in CANONICAL_REF_TAILS {
            let value = format!("{}{}", "A".repeat(42), *tail as char);
            assert!(ApprovalRef::parse(&value).is_some(), "{value:?}");
        }
        for tail in B64URL {
            if CANONICAL_REF_TAILS.contains(tail) {
                continue;
            }
            let value = format!("{}{}", "A".repeat(42), *tail as char);
            assert!(
                ApprovalRef::parse(&value).is_none(),
                "accepted noncanonical tail in {value:?}"
            );
        }

        // Same length, alphabet and decoded bytes, but nonzero padding bits.
        assert!(ApprovalRef::parse(&"a".repeat(43)).is_none());
        assert!(ApprovalRef::parse(&"a".repeat(42)).is_none());
        assert!(ApprovalRef::parse(&"a".repeat(44)).is_none());
        assert!(ApprovalRef::parse("").is_none());
        for value in [
            format!("{} ", "a".repeat(42)),
            format!("{}.", "a".repeat(42)),
            format!("{}/", "a".repeat(42)),
            format!("{}+", "a".repeat(42)),
            format!("{}é", "a".repeat(42)),
            format!("{}\n", "a".repeat(42)),
        ] {
            assert!(ApprovalRef::parse(&value).is_none(), "{value:?}");
        }
    }

    #[test]
    fn registration_ids_are_bounded_and_debug_redacts_them() {
        let id = RegistrationId::parse("fixture-fid-123456").unwrap();
        assert_eq!(id.as_str(), "fixture-fid-123456");
        assert!(RegistrationId::parse("short").is_none());
        assert!(RegistrationId::parse(&"a".repeat(REGISTRATION_ID_MAX_LEN + 1)).is_none());
        assert!(RegistrationId::parse("has space").is_none());
        let formatted = format!("{id:?}");
        assert!(!formatted.contains(id.as_str()));
        assert!(formatted.contains("<redacted>"));

        let event = Event::Registered { operation: 1, id };
        let formatted = format!("{event:?}");
        assert!(!formatted.contains("fixture-fid-123456"));
        assert!(formatted.contains("<redacted>"));
    }

    #[test]
    fn operation_ids_are_monotonic_and_never_zero() {
        let first = next_operation();
        let second = next_operation();
        assert!(first > 0, "zero is never an operation id");
        assert!(second > first, "operation ids must advance");
    }

    #[test]
    fn an_untagged_registration_hint_carries_no_operation_or_id() {
        let mut inbox = Inbox::new();
        assert!(inbox.push(Event::RegistrationHint));
        assert_eq!(inbox.drain_controls(), vec![Event::RegistrationHint]);
        assert_eq!(
            inbox.len(),
            0,
            "a hint is a settings control event, not a pending tap"
        );
    }

    #[test]
    fn approval_refs_are_deduplicated_within_a_bounded_window() {
        let first = AlertTap::Approval(reference(b'a'));
        let second = AlertTap::Approval(reference(b'b'));
        let mut seen = RecentRefs::default();
        assert!(seen.insert(first.clone()));
        assert!(!seen.insert(first.clone()));
        assert!(seen.insert(second.clone()));
        assert_eq!(seen.refs.len(), 2);

        for index in 0..MAX_RECENT_ALERTS {
            seen.insert(AlertTap::Approval(reference(index as u8)));
        }
        assert_eq!(seen.refs.len(), MAX_RECENT_ALERTS);
        assert!(
            seen.insert(first),
            "the oldest ref aged out, so it may be captured again"
        );
        assert_eq!(seen.refs.len(), MAX_RECENT_ALERTS);
    }

    #[test]
    fn inbox_stays_bounded_and_keeps_approval_refs() {
        let mut inbox = Inbox::new();
        for _ in 0..MAX_PENDING_EVENTS {
            assert!(inbox.push(Event::RegistrationFailed {
                operation: 1,
                error: FcmError { code: 1 },
            }));
        }
        let tap = reference(b'c');
        assert!(inbox.push(Event::ApprovalRef(tap.clone())));
        assert_eq!(inbox.len(), MAX_PENDING_EVENTS);
        let drained = inbox.drain();
        assert!(matches!(
            drained.last(),
            Some(Event::ApprovalRef(value)) if value == &tap
        ));

        let mut inbox = Inbox::new();
        for index in 0..MAX_PENDING_EVENTS {
            inbox.push(Event::ApprovalRef(reference(index as u8)));
        }
        assert!(
            !inbox.push(Event::RegistrationFailed {
                operation: 2,
                error: FcmError { code: 2 },
            }),
            "a non-ref event is discarded rather than evicting a ref"
        );
        assert_eq!(inbox.len(), MAX_PENDING_EVENTS);
    }

    #[test]
    fn a_duplicate_launch_ref_does_not_enter_the_inbox() {
        let mut inbox = Inbox::new();
        let value = reference(b'd');
        assert!(inbox.push(Event::ApprovalRef(value.clone())));
        assert!(!inbox.push(Event::ApprovalRef(value)));
        assert_eq!(inbox.len(), 1);
    }

    #[test]
    fn a_ref_still_queued_is_not_readded_after_the_recent_window_moves() {
        let mut inbox = Inbox::new();
        let old = reference(b'e');
        assert!(inbox.push(Event::ApprovalRef(old.clone())));
        for index in 0..MAX_RECENT_ALERTS {
            assert!(inbox.push(Event::ApprovalRef(reference(index as u8))));
        }
        assert!(!inbox.push(Event::ApprovalRef(old)));
        assert_eq!(inbox.len(), MAX_RECENT_ALERTS + 1);
    }

    #[test]
    fn a_subscriber_receives_events_buffered_before_it_subscribed() {
        let mut hub = Hub::new();
        let id = RegistrationId::parse("fixture-fid-123456").unwrap();
        hub.publish(Event::Registered {
            operation: 7,
            id: id.clone(),
        });
        let receiver = hub.subscribe();
        assert_eq!(
            receiver.try_recv(),
            Ok(Event::Registered { operation: 7, id })
        );
        assert!(receiver.try_recv().is_err());
    }

    #[test]
    fn a_full_wake_slot_cannot_strand_the_latest_event() {
        let mut hub = Hub::new();
        let receiver = hub.subscribe();
        for code in 0..=MAX_PENDING_EVENTS as i32 {
            hub.publish(Event::RegistrationFailed {
                operation: code as u64,
                error: FcmError { code },
            });
        }

        let mut received = Vec::new();
        while let Ok(event) = receiver.try_recv() {
            received.push(event);
        }
        assert_eq!(received.len(), MAX_PENDING_EVENTS);
        assert_eq!(
            received.first(),
            Some(&Event::RegistrationFailed {
                operation: 1,
                error: FcmError { code: 1 },
            }),
            "the oldest retained event is delivered first"
        );
        assert_eq!(
            received.last(),
            Some(&Event::RegistrationFailed {
                operation: MAX_PENDING_EVENTS as u64,
                error: FcmError {
                    code: MAX_PENDING_EVENTS as i32
                },
            }),
            "the newest event is delivered without a later publish"
        );
    }

    #[test]
    fn overflow_keeps_an_approval_ref_for_the_subscriber() {
        let mut hub = Hub::new();
        let receiver = hub.subscribe();
        for code in 0..MAX_PENDING_EVENTS as i32 {
            hub.publish(Event::RegistrationFailed {
                operation: code as u64,
                error: FcmError { code },
            });
        }
        let tap = reference(b'g');
        hub.publish(Event::ApprovalRef(tap.clone()));

        let received: Vec<_> = std::iter::from_fn(|| receiver.try_recv().ok()).collect();
        assert_eq!(received.len(), MAX_PENDING_EVENTS);
        assert_eq!(received.last(), Some(&Event::ApprovalRef(tap)));
    }

    #[test]
    fn a_cold_start_drains_the_newest_tap_and_every_control_in_order() {
        let mut hub = Hub::new();
        let newest = reference(b'e');
        let first_control = Event::Unregistered { operation: 1 };
        let second_control = Event::RegistrationFailed {
            operation: 2,
            error: FcmError { code: 9 },
        };
        hub.publish(Event::ApprovalRef(reference(b'd')));
        hub.publish(first_control.clone());
        hub.publish(Event::ApprovalRef(newest.clone()));
        hub.publish(second_control.clone());

        let superseded = hub.subscribe();
        let receiver = hub.subscribe();
        assert_eq!(
            superseded.take_events(),
            Err(flume::TryRecvError::Disconnected)
        );
        assert_eq!(
            receiver.take_events(),
            Ok(Events {
                controls: vec![first_control, second_control],
                tap: Some(AlertTap::Approval(newest))
            })
        );
        assert_eq!(receiver.take_events(), Ok(Events::default()));
    }

    #[test]
    fn clearing_buffered_taps_keeps_notification_enrollment_controls() {
        let mut hub = Hub::new();
        let control = Event::Unregistered { operation: 1 };
        hub.publish(Event::ApprovalRef(reference(b'd')));
        hub.publish(control.clone());
        hub.discard_taps();

        assert_eq!(
            hub.subscribe().take_events(),
            Ok(Events {
                controls: vec![control],
                tap: None
            })
        );
    }

    #[test]
    fn drain_controls_leaves_approval_refs_pending_for_their_own_consumer() {
        let mut hub = Hub::new();
        let receiver = hub.subscribe();
        let tap = reference(b'c');
        let id = RegistrationId::parse("fixture-fid-123456").unwrap();
        hub.publish(Event::ApprovalRef(tap.clone()));
        hub.publish(Event::Registered {
            operation: 11,
            id: id.clone(),
        });

        assert_eq!(
            receiver.drain_controls(),
            Ok(vec![Event::Registered { operation: 11, id }])
        );
        assert_eq!(
            receiver.try_recv(),
            Ok(Event::ApprovalRef(tap)),
            "a settings refresh must not consume the pending tap"
        );
        assert!(receiver.try_recv().is_err());
    }

    #[test]
    fn drain_controls_keeps_only_the_newest_refs_when_only_refs_are_pending() {
        let mut hub = Hub::new();
        let receiver = hub.subscribe();
        let first = reference(b'd');
        let second = reference(b'e');
        hub.publish(Event::ApprovalRef(first.clone()));
        hub.publish(Event::ApprovalRef(second.clone()));

        assert_eq!(receiver.drain_controls(), Ok(Vec::new()));
        assert_eq!(receiver.try_recv(), Ok(Event::ApprovalRef(first)));
        assert_eq!(receiver.try_recv(), Ok(Event::ApprovalRef(second)));
    }

    #[test]
    fn a_replaced_subscription_cannot_drain_controls() {
        let mut hub = Hub::new();
        let superseded = hub.subscribe();
        let _replacement = hub.subscribe();
        hub.publish(Event::Unregistered { operation: 1 });
        assert_eq!(
            superseded.drain_controls(),
            Err(flume::TryRecvError::Disconnected)
        );
    }

    #[test]
    fn replacing_a_subscription_hands_its_buffered_events_to_the_replacement() {
        let mut hub = Hub::new();
        hub.publish(Event::Unregistered { operation: 1 });
        let superseded = hub.subscribe();
        let id = RegistrationId::parse("fixture-fid-123456").unwrap();
        hub.publish(Event::Registered {
            operation: 2,
            id: id.clone(),
        });

        let replacement = hub.subscribe();
        assert_eq!(
            superseded.try_recv(),
            Err(flume::TryRecvError::Disconnected),
            "a replaced subscription must not consume buffered events"
        );
        assert_eq!(
            superseded.try_recv(),
            Err(flume::TryRecvError::Disconnected)
        );
        assert_eq!(
            replacement.try_recv(),
            Ok(Event::Unregistered { operation: 1 })
        );
        assert_eq!(
            replacement.try_recv(),
            Ok(Event::Registered { operation: 2, id })
        );

        hub.publish(Event::RegistrationFailed {
            operation: 3,
            error: FcmError { code: 9 },
        });
        assert_eq!(
            superseded.try_recv(),
            Err(flume::TryRecvError::Disconnected),
            "a replaced subscription must never consume new events"
        );
        assert_eq!(
            replacement.try_recv(),
            Ok(Event::RegistrationFailed {
                operation: 3,
                error: FcmError { code: 9 }
            })
        );
        assert_eq!(replacement.try_recv(), Err(flume::TryRecvError::Empty));
    }

    #[derive(Default)]
    struct Woken {
        flag: Mutex<bool>,
        ready: Condvar,
    }

    impl Woken {
        fn wait(&self) -> bool {
            let deadline = Instant::now() + Duration::from_secs(5);
            let mut flag = self.flag.lock().unwrap();
            while !*flag {
                let now = Instant::now();
                if now >= deadline {
                    return false;
                }
                let (guard, timeout) = self.ready.wait_timeout(flag, deadline - now).unwrap();
                flag = guard;
                if timeout.timed_out() && !*flag {
                    return false;
                }
            }
            true
        }
    }

    impl Wake for Woken {
        fn wake(self: Arc<Self>) {
            self.wake_by_ref();
        }

        fn wake_by_ref(self: &Arc<Self>) {
            *self.flag.lock().unwrap() = true;
            self.ready.notify_all();
        }
    }

    #[test]
    fn recv_async_awaits_a_wake_and_reads_the_inbox() {
        let mut hub = Hub::new();
        let receiver = hub.subscribe();
        let woken = Arc::new(Woken::default());
        let waker = Waker::from(Arc::clone(&woken));
        let mut context = Context::from_waker(&waker);
        let mut pending = Box::pin(receiver.recv_async());
        assert!(pending.as_mut().poll(&mut context).is_pending());

        hub.publish(Event::Unregistered { operation: 1 });
        assert!(woken.wait(), "publishing did not wake the pending receive");
        assert_eq!(
            pending.as_mut().poll(&mut context),
            Poll::Ready(Ok(Event::Unregistered { operation: 1 }))
        );
    }

    #[test]
    fn replacing_a_subscription_disconnects_a_pending_receive() {
        let mut hub = Hub::new();
        let superseded = hub.subscribe();
        let woken = Arc::new(Woken::default());
        let waker = Waker::from(Arc::clone(&woken));
        let mut context = Context::from_waker(&waker);
        let mut pending = Box::pin(superseded.recv_async());
        assert!(pending.as_mut().poll(&mut context).is_pending());

        hub.publish(Event::Unregistered { operation: 1 });
        let replacement = hub.subscribe();
        assert!(
            woken.wait(),
            "replacing the subscription did not wake the old receive"
        );
        assert_eq!(
            pending.as_mut().poll(&mut context),
            Poll::Ready(Err(flume::RecvError::Disconnected))
        );
        drop(pending);
        assert_eq!(
            replacement.try_recv(),
            Ok(Event::Unregistered { operation: 1 })
        );
    }

    #[test]
    fn permission_codes_map_to_a_typed_status() {
        assert_eq!(
            NotificationPermission::from_code(0),
            NotificationPermission::NotRequired
        );
        assert_eq!(
            NotificationPermission::from_code(1),
            NotificationPermission::NotRequested
        );
        assert_eq!(
            NotificationPermission::from_code(2),
            NotificationPermission::Granted
        );
        assert_eq!(
            NotificationPermission::from_code(3),
            NotificationPermission::Denied
        );
        assert_eq!(
            NotificationPermission::from_code(99),
            NotificationPermission::Unknown
        );
        assert!(NotificationPermission::Granted.allows_alerts());
        assert!(NotificationPermission::NotRequired.allows_alerts());
        assert!(!NotificationPermission::Denied.allows_alerts());
        assert!(!NotificationPermission::NotRequested.allows_alerts());
    }
}
