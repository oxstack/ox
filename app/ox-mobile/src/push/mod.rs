//! Private iOS push adapter.
//!
//! The Objective-C side (`PushBridge.m`) owns UIKit and UserNotifications, and
//! calls the small `#[no_mangle]` functions in this module with primitive
//! values. This module owns the typed events and the bounded queues between
//! the platform callbacks and the Rust caller.
//!
//! Installing the bridge sets a notification-center delegate. It intentionally
//! does not request authorization or register for remote notifications:
//! `request_authorization` and `register_for_remote_notifications` are the
//! only functions that start either operation, so importing the app has no
//! push side effects.
//!
//! A tap carries an opaque reference and a pairing hint for routed alerts. A
//! lock-screen AllowOnce or Deny response carries the same reference and hint
//! plus a typed intent; this module only captures and queues it.

use crate::approval_routing::TapHint;
use std::collections::VecDeque;
use std::fmt;

/// The relay mints approval references with `EVENT_REF_PATTERN`.
pub const APPROVAL_REF_MIN_LEN: usize = 16;
pub const APPROVAL_REF_MAX_LEN: usize = 128;

/// Keep at most this many events until the Rust caller drains them.
pub const MAX_PENDING_EVENTS: usize = 64;

/// A bounded, printable reference from the relay.
///
/// The pattern is the relay's `EVENT_REF_PATTERN`:
/// `^[A-Za-z0-9_-]{16,128}$`.
#[derive(Clone, PartialEq, Eq)]
pub struct AlertRef(String);

impl AlertRef {
    pub fn parse(value: &str) -> Option<Self> {
        if !(APPROVAL_REF_MIN_LEN..=APPROVAL_REF_MAX_LEN).contains(&value.len()) {
            return None;
        }
        let valid = value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_');
        valid.then(|| Self(value.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for AlertRef {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("AlertRef(<redacted>)")
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AlertKind {
    Approval,
    Session,
}

/// Which notification response produced a tap.
///
/// `Default` is the ordinary tap that opens the app. `AllowOnce` and `Deny`
/// are the fixed lock-screen action ids from `PushBridge.m`; they are carried
/// as typed values and never derived from a localized button title.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AlertIntent {
    Default,
    AllowOnce,
    Deny,
}

/// Bridge codes for [`AlertIntent`]. Keep these in step with
/// `OXPushAlertIntent` in `PushBridge.h`.
pub const ALERT_INTENT_DEFAULT: i32 = 0;
pub const ALERT_INTENT_ALLOW_ONCE: i32 = 1;
pub const ALERT_INTENT_DENY: i32 = 2;

impl AlertIntent {
    pub(crate) fn from_code(code: i32) -> Option<Self> {
        match code {
            ALERT_INTENT_DEFAULT => Some(Self::Default),
            ALERT_INTENT_ALLOW_ONCE => Some(Self::AllowOnce),
            ALERT_INTENT_DENY => Some(Self::Deny),
            _ => None,
        }
    }
}

/// One user tap on a notification.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AlertTap {
    pub(crate) kind: AlertKind,
    pub(crate) intent: AlertIntent,
    pub reference: AlertRef,
    pub(crate) pairing_hint: TapHint,
}

impl AlertTap {
    fn parse(
        kind: AlertKind,
        intent: AlertIntent,
        reference: &str,
        pairing_hint: TapHint,
    ) -> Option<Self> {
        match intent {
            AlertIntent::Default => {
                if kind == AlertKind::Session
                    && (!matches!(pairing_hint, TapHint::Routed(_))
                        || !ox_host_web::approval_ref::is_ref(reference))
                {
                    return None;
                }
            }
            // A lock-screen decision is only meaningful for an exact approval
            // alert: never a question or a session, and never without the
            // canonical reference and pairing hint that route the answer.
            AlertIntent::AllowOnce | AlertIntent::Deny => {
                if kind != AlertKind::Approval
                    || !ox_host_web::approval_ref::is_ref(reference)
                    || !matches!(pairing_hint, TapHint::Routed(_))
                {
                    return None;
                }
            }
        }
        Some(Self {
            kind,
            intent,
            reference: AlertRef::parse(reference)?,
            pairing_hint,
        })
    }
}

/// The device token APNs registered with the system.
///
/// Tokens are kept as lowercase hexadecimal because that is the form the relay
/// accepts for APNs routing tokens. The value is opaque to this adapter.
#[derive(Clone, PartialEq, Eq)]
pub struct DeviceToken(String);

impl DeviceToken {
    pub(crate) fn from_bytes(bytes: &[u8]) -> Option<Self> {
        // Four bytes become the eight-character minimum of the relay's
        // provider-token pattern; 2048 bytes stay within its 4096-character
        // maximum once encoded as hex.
        if bytes.len() < 4 || bytes.len() > 2048 {
            return None;
        }
        use std::fmt::Write as _;
        let mut token = String::with_capacity(bytes.len() * 2);
        for byte in bytes {
            let _ = write!(token, "{byte:02x}");
        }
        Some(Self(token))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for DeviceToken {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("DeviceToken(<redacted>)")
    }
}

/// The platform's answer to an authorization request or status read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AuthorizationStatus {
    NotDetermined,
    Denied,
    Authorized,
    Provisional,
    Ephemeral,
    Unknown,
}

impl AuthorizationStatus {
    pub(crate) fn from_code(code: i32) -> Self {
        match code {
            0 => Self::NotDetermined,
            1 => Self::Denied,
            2 => Self::Authorized,
            3 => Self::Provisional,
            4 => Self::Ephemeral,
            _ => Self::Unknown,
        }
    }

    /// Whether alerts may be delivered without treating the user as opted out.
    pub fn is_authorized(self) -> bool {
        matches!(self, Self::Authorized | Self::Provisional | Self::Ephemeral)
    }
}

/// Which call produced an authorization outcome.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AuthorizationSource {
    /// A prompt started by `request_authorization`.
    Requested,
    /// A status read started by `read_authorization_status`.
    Read,
}

impl AuthorizationSource {
    pub(crate) fn from_code(code: i32) -> Option<Self> {
        match code {
            0 => Some(Self::Requested),
            1 => Some(Self::Read),
            _ => None,
        }
    }
}

/// A platform error reduced to the stable OS error code.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PushError {
    pub code: i64,
}

/// A permission or authorization-status result.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AuthorizationOutcome {
    pub source: AuthorizationSource,
    pub status: AuthorizationStatus,
    /// The value `requestAuthorization` passed to its completion handler.
    /// For a status read it is derived from `status`.
    pub granted: bool,
    pub error: Option<PushError>,
}

/// The result of the explicit remote-notification registration.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RegistrationOutcome {
    Registered(DeviceToken),
    Failed(PushError),
}

/// A changed token after a successful registration callback.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TokenRotation {
    pub previous: DeviceToken,
    pub current: DeviceToken,
}

/// Events handed from the platform adapter to the Rust caller.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PushEvent {
    /// The app can recheck notification settings when it returns to the foreground.
    Activated,
    Authorization(AuthorizationOutcome),
    Registration(RegistrationOutcome),
    TokenRotation(TokenRotation),
    Tap(AlertTap),
}

/// Requested alert capabilities for `request_authorization`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AuthorizationOptions(u32);

impl AuthorizationOptions {
    pub const NONE: Self = Self(0);
    pub const BADGE: Self = Self(1 << 0);
    pub const SOUND: Self = Self(1 << 1);
    pub const ALERT: Self = Self(1 << 2);
    pub const PROVISIONAL: Self = Self(1 << 3);

    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    pub const fn bits(self) -> u32 {
        self.0
    }
}

#[derive(Debug)]
pub(crate) struct Inbox {
    events: VecDeque<PushEvent>,
}

impl Inbox {
    pub(crate) const fn new() -> Self {
        Self {
            events: VecDeque::new(),
        }
    }

    /// Buffer an event, dropping the oldest event of the least useful kind
    /// when full. Taps survive a burst of authorization or registration
    /// events, and a non-tap is discarded rather than evicting a tap when the
    /// buffer holds taps only. Every buffer stays bounded.
    pub(crate) fn push(&mut self, event: PushEvent) {
        if self.events.len() >= MAX_PENDING_EVENTS {
            match self
                .events
                .iter()
                .position(|pending| !matches!(pending, PushEvent::Tap(_)))
            {
                Some(index) => {
                    self.events.remove(index);
                }
                None if matches!(event, PushEvent::Tap(_)) => {
                    self.events.pop_front();
                }
                None => return,
            }
        }
        self.events.push_back(event);
    }

    pub(crate) fn drain(&mut self) -> Vec<PushEvent> {
        self.events.drain(..).collect()
    }

    pub(crate) fn drain_taps(&mut self) -> Vec<AlertTap> {
        let mut taps = Vec::new();
        let mut kept = VecDeque::with_capacity(self.events.len());
        for event in self.events.drain(..) {
            match event {
                PushEvent::Tap(tap) => taps.push(tap),
                other => kept.push_back(other),
            }
        }
        self.events = kept;
        taps
    }

    pub(crate) fn drain_controls(&mut self) -> Vec<PushEvent> {
        let (controls, taps) = self
            .events
            .drain(..)
            .partition(|event| !matches!(event, PushEvent::Tap(_)));
        self.events = taps;
        controls.into()
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.events.len()
    }
}

#[derive(Debug)]
pub(crate) struct State {
    next_sequence: u64,
    pending_request: Option<u64>,
    pending_read: Option<u64>,
    request_floor: u64,
    last_token: Option<DeviceToken>,
    inbox: Inbox,
}

impl State {
    pub(crate) const fn new() -> Self {
        Self {
            next_sequence: 0,
            pending_request: None,
            pending_read: None,
            request_floor: 0,
            last_token: None,
            inbox: Inbox::new(),
        }
    }

    fn next_sequence(&mut self) -> u64 {
        self.next_sequence = self.next_sequence.wrapping_add(1);
        if self.next_sequence == 0 {
            self.next_sequence = 1;
        }
        self.next_sequence
    }

    pub(crate) fn begin_request(&mut self) -> u64 {
        let sequence = self.next_sequence();
        self.pending_request = Some(sequence);
        self.request_floor = sequence;
        sequence
    }

    pub(crate) fn begin_read(&mut self) -> u64 {
        let sequence = self.next_sequence();
        self.pending_read = Some(sequence);
        sequence
    }

    /// Accept only the newest operation of its kind.
    ///
    /// A late callback from an earlier prompt must not overwrite a newer
    /// grant with a stale denial: that would enable an opt-out the user did
    /// not choose. A status read can capture pre-prompt settings at any point
    /// before the prompt completes, so only later reads can update that result.
    pub(crate) fn accept_authorization(
        &mut self,
        sequence: u64,
        outcome: AuthorizationOutcome,
    ) -> bool {
        let accepted = match outcome.source {
            AuthorizationSource::Requested => {
                if self.pending_request == Some(sequence) {
                    self.pending_request = None;
                    self.request_floor = self.next_sequence;
                    self.pending_read = None;
                    true
                } else {
                    false
                }
            }
            AuthorizationSource::Read => {
                if self.pending_request.is_none()
                    && self.pending_read == Some(sequence)
                    && sequence > self.request_floor
                {
                    self.pending_read = None;
                    true
                } else {
                    false
                }
            }
        };
        if !accepted {
            return false;
        }
        self.inbox.push(PushEvent::Authorization(outcome));
        true
    }

    pub(crate) fn record_token(&mut self, token: DeviceToken) {
        let event = match self.last_token.as_ref() {
            None => {
                self.last_token = Some(token.clone());
                PushEvent::Registration(RegistrationOutcome::Registered(token))
            }
            Some(previous) if previous != &token => {
                let previous = previous.clone();
                self.last_token = Some(token.clone());
                PushEvent::TokenRotation(TokenRotation {
                    previous,
                    current: token,
                })
            }
            Some(_) => PushEvent::Registration(RegistrationOutcome::Registered(token)),
        };
        self.inbox.push(event);
    }

    pub(crate) fn record_registration_failure(&mut self, error: PushError) {
        self.inbox
            .push(PushEvent::Registration(RegistrationOutcome::Failed(error)));
    }

    pub(crate) fn record_tap(&mut self, tap: AlertTap) {
        self.inbox.push(PushEvent::Tap(tap));
    }

    pub(crate) fn drain(&mut self) -> Vec<PushEvent> {
        self.inbox.drain()
    }

    pub(crate) fn drain_taps(&mut self) -> Vec<AlertTap> {
        self.inbox.drain_taps()
    }
}

#[cfg(target_os = "ios")]
mod ios {
    use super::{
        AlertIntent, AlertKind, AlertTap, AuthorizationOptions, AuthorizationOutcome,
        AuthorizationSource, AuthorizationStatus, DeviceToken, PushError, PushEvent, State,
    };
    use crate::approval_routing::{PairingHint, TapHint};
    use std::slice;
    use std::sync::{Mutex, MutexGuard, OnceLock};

    static STATE: Mutex<State> = Mutex::new(State::new());
    static WAKE: OnceLock<(flume::Sender<()>, flume::Receiver<()>)> = OnceLock::new();

    fn wake_channel() -> &'static (flume::Sender<()>, flume::Receiver<()>) {
        WAKE.get_or_init(|| flume::bounded(1))
    }

    fn wake() {
        let _ = wake_channel().0.try_send(());
    }

    fn state() -> MutexGuard<'static, State> {
        STATE
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    unsafe extern "C" {
        fn ox_ios_push_request_authorization(sequence: u64, options: u32);
        fn ox_ios_push_read_authorization(sequence: u64);
        fn ox_ios_push_register_for_remote_notifications();
        fn ox_ios_push_open_settings();
        fn ox_ios_set_approval_notice(text: *const u8, length: usize);
        fn ox_ios_push_set_visible_requests(lines: *const u8, length: usize);
        fn ox_ios_push_remove_request(reference: *const u8, length: usize);
        fn ox_ios_push_remove_requests_from(hint: *const u8, length: usize);
    }

    /// Ask UserNotifications to prompt, but only because a Rust caller asked.
    ///
    /// Returns the sequence number of this operation. A later authorization
    /// call supersedes it, and its callback is then ignored.
    pub fn request_authorization(options: AuthorizationOptions) -> u64 {
        let sequence = state().begin_request();
        unsafe { ox_ios_push_request_authorization(sequence, options.bits()) };
        sequence
    }

    /// Ask for the current authorization status without prompting.
    pub fn read_authorization_status() -> u64 {
        let sequence = state().begin_read();
        unsafe { ox_ios_push_read_authorization(sequence) };
        sequence
    }

    /// Start APNs registration. This never runs at app startup.
    pub fn register_for_remote_notifications() {
        unsafe { ox_ios_push_register_for_remote_notifications() };
    }

    /// Drain every buffered event. Safe to call before any subscription.
    pub fn drain_events() -> Vec<PushEvent> {
        state().drain()
    }

    /// The settings UI owns enrollment, while cold launch taps wait for the
    /// conversation navigator to be ready.
    pub(crate) fn drain_controls() -> Vec<PushEvent> {
        state().inbox.drain_controls()
    }

    pub(crate) fn open_settings() {
        unsafe { ox_ios_push_open_settings() };
    }

    pub(crate) fn show_approval_notice(text: &'static str) {
        // SAFETY: UIKit copies this valid UTF-8 slice synchronously.
        unsafe { ox_ios_set_approval_notice(text.as_ptr(), text.len()) };
    }

    pub(crate) fn clear_approval_notice() {
        // SAFETY: The bridge accepts NULL to clear a notice awaiting activation.
        unsafe { ox_ios_set_approval_notice(std::ptr::null(), 0) };
    }

    /// The requests on screen, which need no banner of their own.
    pub(crate) fn set_visible_requests(references: &[String]) {
        let lines = references.join("\n");
        // SAFETY: The bridge copies this valid UTF-8 slice synchronously.
        unsafe { ox_ios_push_set_visible_requests(lines.as_ptr(), lines.len()) };
    }

    /// Take a request's alert off the lock screen and Notification Center.
    pub(crate) fn remove_delivered_request(reference: &str) {
        // SAFETY: The bridge copies this valid UTF-8 slice synchronously.
        unsafe { ox_ios_push_remove_request(reference.as_ptr(), reference.len()) };
    }

    /// The same for every request alert that one paired host sent.
    pub(crate) fn remove_delivered_requests_from(hint: &PairingHint) {
        let hint = hint.as_str();
        // SAFETY: The bridge copies this valid UTF-8 slice synchronously.
        unsafe { ox_ios_push_remove_requests_from(hint.as_ptr(), hint.len()) };
    }

    /// A coalesced wakeup for the app's single push event consumer. The queue
    /// holds the events, including ones delivered before the app subscribed.
    pub fn event_wakeups() -> flume::Receiver<()> {
        wake_channel().1.clone()
    }

    /// Drain buffered notification taps, leaving other events queued.
    pub fn drain_taps() -> Vec<AlertTap> {
        state().drain_taps()
    }

    #[unsafe(no_mangle)]
    pub extern "C" fn ox_ios_push_bridge_authorization(
        sequence: u64,
        source: i32,
        status: i32,
        granted: i32,
        has_error: i32,
        error_code: i64,
    ) {
        let Some(source) = AuthorizationSource::from_code(source) else {
            return;
        };
        let outcome = AuthorizationOutcome {
            source,
            status: AuthorizationStatus::from_code(status),
            granted: granted != 0,
            error: (has_error != 0).then_some(PushError { code: error_code }),
        };
        if state().accept_authorization(sequence, outcome) {
            wake();
        }
    }

    #[unsafe(no_mangle)]
    pub extern "C" fn ox_ios_push_bridge_registration_token(bytes: *const u8, length: usize) {
        if bytes.is_null() || length < 4 || length > 2048 {
            return;
        }
        // SAFETY: the bridge passes a pointer valid for `length` bytes for the
        // duration of this call, and the bytes are copied before returning.
        let bytes = unsafe { slice::from_raw_parts(bytes, length) };
        if let Some(token) = DeviceToken::from_bytes(bytes) {
            state().record_token(token);
            wake();
        }
    }

    #[unsafe(no_mangle)]
    pub extern "C" fn ox_ios_push_bridge_registration_failed(error_code: i64) {
        state().record_registration_failure(PushError { code: error_code });
        wake();
    }

    #[unsafe(no_mangle)]
    pub extern "C" fn ox_ios_push_bridge_tap(
        intent: i32,
        session: i32,
        bytes: *const u8,
        length: usize,
        has_hint: i32,
        hint_bytes: *const u8,
        hint_length: usize,
    ) {
        let Some(intent) = AlertIntent::from_code(intent) else {
            return;
        };
        if bytes.is_null() || length == 0 || length > 4096 {
            return;
        }
        // SAFETY: the bridge passes a pointer valid for `length` bytes for the
        // duration of this call, and the reference is copied before returning.
        let bytes = unsafe { slice::from_raw_parts(bytes, length) };
        let Ok(value) = std::str::from_utf8(bytes) else {
            return;
        };
        let pairing_hint = if has_hint == 0 {
            TapHint::Legacy
        } else if !hint_bytes.is_null() && hint_length == 43 {
            // SAFETY: the Objective-C callback keeps the NSData alive for this call.
            let hint = unsafe { slice::from_raw_parts(hint_bytes, hint_length) };
            TapHint::present(std::str::from_utf8(hint).ok())
        } else {
            TapHint::Malformed
        };
        let kind = if session == 0 {
            AlertKind::Approval
        } else {
            AlertKind::Session
        };
        if let Some(tap) = AlertTap::parse(kind, intent, value, pairing_hint) {
            state().record_tap(tap);
            wake();
        }
    }

    #[unsafe(no_mangle)]
    pub extern "C" fn ox_ios_push_bridge_activated() {
        state().inbox.push(PushEvent::Activated);
        wake();
    }
}

#[cfg(target_os = "ios")]
pub(crate) use ios::{
    clear_approval_notice, drain_controls, open_settings, remove_delivered_request,
    remove_delivered_requests_from, set_visible_requests, show_approval_notice,
};
#[cfg(target_os = "ios")]
pub use ios::{
    drain_events, drain_taps, event_wakeups, read_authorization_status,
    register_for_remote_notifications, request_authorization,
};

#[cfg(test)]
mod tests;

#[cfg(target_os = "ios")]
pub(crate) mod settings;
