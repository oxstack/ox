//! Outbound wire client for the self-hosted approval relay's host API.
//!
//! The relay handler is documented in `mobile-push-relay/README.md`. This
//! module is the OX host's only caller: it registers a paired installation,
//! revokes it and enqueues an approval or a typed session notification. It
//! talks to the relay's host paths over HTTPS, with one bearer credential that
//! the trusted host configuration supplies separately from the origin.
//!
//! Deliberate limits of this slice:
//!
//! - No retries. The caller owns scheduling; a returned [`Error`] is final.
//! - No logs. Nothing here writes an identifier, credential, provider token or
//!   request/response body, and the [`Debug`] implementations redact the
//!   values that would carry them.
//! - No provider traffic. Only relay endpoints are contacted; APNs and FCM
//!   belong to the relay worker.
//! - Requests and responses are bounded, redirects are not followed and the
//!   notification expiry is checked against the local clock before sending.
//!
//! A configuration without a credential names the stateless push worker
//! (`mobile-push-worker/README.md`) instead. That worker keeps no
//! registration, so registering and revoking are local and each alert carries
//! the phone's routing token to `POST /v2/push`.
//!
//! This slice is only the wire client: app enrollment, the settings/config
//! file and the approval host integration are separate.

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use reqwest::{
    Method, Response,
    header::{ACCEPT, AUTHORIZATION, CONTENT_TYPE, HeaderMap, HeaderValue, RETRY_AFTER},
};
use serde::{Deserialize, Serialize};
#[cfg(feature = "server")]
use sha2::{Digest, Sha256};
use std::{
    fmt,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use url::Url;

/// Largest request this client builds. It matches the relay's default body
/// bound; a provider token is capped below it to keep the body inside.
const MAX_REQUEST_BYTES: usize = 8 * 1024;
/// The relay's fixed statuses are under 128 bytes. Anything larger is not the
/// contract, so it is refused instead of buffered.
const MAX_RESPONSE_BYTES: usize = 1024;
const DEFAULT_MAX_NOTIFICATION_LIFETIME: Duration = Duration::from_secs(10 * 60);
const MAX_NOTIFICATION_LIFETIME: Duration = Duration::from_secs(24 * 60 * 60);
const MAX_RETRY_AFTER: Duration = Duration::from_secs(24 * 60 * 60);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const MUTATION_LIFETIME_MS: i64 = 120_000;
/// `expiresAt` crosses a JSON boundary whose safe range ends here.
const MAX_SAFE_INTEGER: i64 = 9_007_199_254_740_991;

const REGISTRATIONS: &str = "/v1/registrations";
const NOTIFICATIONS: &str = "/v1/notifications";
const CAPABILITIES: &str = "/v1/capabilities";
const PUSH: &str = "/v2/push";
#[cfg(feature = "server")]
const LIVE_ACTIVITY_END: &str = "/v2/activity-end";
#[cfg(feature = "server")]
const LIVE_ACTIVITY_UPDATE: &str = "/v2/activity-update";
const SESSION_REF_PREFIX: &str = "s1_";

/// Trusted host configuration: one canonical HTTPS origin and, for a
/// self-operated relay, one bearer credential, supplied explicitly by the
/// caller. Without a credential the origin is a stateless push worker.
#[derive(Clone)]
pub struct Config {
    origin: String,
    credential: Option<Credential>,
    max_notification_lifetime: Duration,
}

impl Config {
    #[cfg(feature = "server")]
    fn supports(&self, provider: Provider) -> bool {
        !crate::push_service::is_built_in_origin(&self.origin) || provider == Provider::Apns
    }

    /// `origin` must be a canonical HTTPS origin: no userinfo, path, query or
    /// fragment, and no trailing slash. `credential` is a separately supplied
    /// 32-byte base64url value (43 characters).
    pub fn new(origin: &str, credential: &str) -> Result<Self, ConfigError> {
        Ok(Self {
            origin: canonical_origin(origin).ok_or(ConfigError::Origin)?,
            credential: Some(Credential::parse(credential).ok_or(ConfigError::Credential)?),
            max_notification_lifetime: DEFAULT_MAX_NOTIFICATION_LIFETIME,
        })
    }

    /// A stateless push worker at `origin`, which takes no host credential.
    pub fn stateless(origin: &str) -> Result<Self, ConfigError> {
        Ok(Self {
            origin: canonical_origin(origin).ok_or(ConfigError::Origin)?,
            credential: None,
            max_notification_lifetime: DEFAULT_MAX_NOTIFICATION_LIFETIME,
        })
    }

    /// Bound how far ahead an approval notification may expire. The relay's
    /// own default is ten minutes; this client refuses anything outside one
    /// second to one day so a queued alert cannot outlive its approval.
    pub fn with_max_notification_lifetime(
        mut self,
        lifetime: Duration,
    ) -> Result<Self, ConfigError> {
        if lifetime < Duration::from_secs(1) || lifetime > MAX_NOTIFICATION_LIFETIME {
            return Err(ConfigError::NotificationLifetime);
        }
        self.max_notification_lifetime = lifetime;
        Ok(self)
    }
}

impl fmt::Debug for Config {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Config")
            .field("origin", &self.origin)
            .field("credential", &self.credential)
            .field("max_notification_lifetime", &self.max_notification_lifetime)
            .finish()
    }
}

/// A configuration value the relay could not accept.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConfigError {
    /// Not a canonical HTTPS origin.
    Origin,
    /// Not a 32-byte base64url credential.
    Credential,
    /// Outside the supported notification lifetime.
    NotificationLifetime,
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Origin => "the approval relay origin is not a canonical HTTPS origin",
            Self::Credential => "the approval relay credential is not 32 base64url bytes",
            Self::NotificationLifetime => "the approval notification lifetime is out of range",
        })
    }
}

impl std::error::Error for ConfigError {}

/// A value the caller asked to send that the relay would refuse.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Invalid {
    InstallationId,
    RoutingToken,
    EventRef,
    SessionInstallationId,
    SessionRef,
    ExpiresAt,
    RegistrationVersion,
}

impl fmt::Display for Invalid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::InstallationId => "the installation identifier is out of range",
            Self::RoutingToken => "the provider routing token is out of range",
            Self::EventRef => "the event reference is out of range",
            Self::SessionInstallationId => {
                "the session installation identifier is not the canonical 32-byte value"
            }
            Self::SessionRef => "the session reference is not canonical s1_ plus 32 bytes",
            Self::ExpiresAt => "the expiry is not a positive safe integer",
            Self::RegistrationVersion => "the registration version is not a positive safe integer",
        })
    }
}

impl std::error::Error for Invalid {}

/// Why a relay request did not produce its documented success status.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    /// The request was refused here because the serialized body exceeded the
    /// bound. A provider token at its byte ceiling whose characters need JSON
    /// escaping reaches this; the relay's own body bound would refuse it too.
    RequestTooLarge,
    /// The response body exceeded the bound or its declared length did.
    ResponseTooLarge,
    /// The credential was missing, malformed or unknown to the relay.
    Unauthorized,
    /// An unknown path or a query string, which this client never sends.
    NotFound,
    /// This host has no such installation.
    NotRegistered,
    /// The installation was revoked.
    Revoked,
    /// The relay already saw a newer or conflicting registration operation.
    StaleOperation,
    /// `expiresAt` had passed, locally or on the relay clock.
    Expired,
    /// `expiresAt` was further ahead than the accepted lifetime.
    ExpiryTooFar,
    /// Malformed body, field or value.
    BadRequest,
    /// The endpoint does not accept this method, which this client never asks.
    MethodNotAllowed,
    /// The request body was over the relay's bound.
    PayloadTooLarge,
    /// The relay refused a non-JSON content type, which this client never sends.
    UnsupportedMediaType,
    /// This relay has no adapter for the requested push provider.
    ProviderUnavailable,
    /// The relay does not advertise the typed session alert capability.
    SessionAlertsUnavailable,
    /// The registration cannot receive a typed session alert.
    KindUnavailable,
    /// The host enqueue window is full. `retry_after` is the relay's whole
    /// seconds when present and within the bound; this client does not retry.
    RateLimited { retry_after: Option<Duration> },
    /// The push provider no longer knows the routing token. Only the
    /// stateless worker reports this.
    InvalidToken,
    /// The stateless worker could not hand the alert to the push provider.
    NotDelivered,
    /// A stateless worker that predates the `approvalActions` field refused
    /// the whole body. The worker validates before it sends, so nothing was
    /// delivered and the caller may retry once without the field.
    ApprovalActionsUnsupported,
    /// Unexpected handler failure at the relay.
    Internal,
    /// The relay store failed or is closed.
    StoreUnavailable,
    /// A status this client does not expect on this endpoint.
    UnexpectedStatus(u16),
    /// A known status whose body was not its fixed shape.
    UnexpectedResponse,
    /// The relay does not advertise support for versioned FCM approval actions.
    ApprovalActionsUnavailable,
    /// The request ran past the client's deadline.
    Timeout,
    /// DNS, TLS or connection failure. The URL is deliberately not carried.
    Transport,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::RequestTooLarge => "the approval relay request is too large",
            Self::ResponseTooLarge => "the approval relay response is too large",
            Self::Unauthorized => "the approval relay refused the host credential",
            Self::NotFound => "the approval relay endpoint was not found",
            Self::NotRegistered => "the installation is not registered with the approval relay",
            Self::Revoked => "the installation was revoked by the approval relay",
            Self::StaleOperation => "the approval relay refused an outdated registration operation",
            Self::Expired => "the approval notification expired",
            Self::ExpiryTooFar => "the approval notification expiry is too far ahead",
            Self::BadRequest => "the approval relay rejected the request",
            Self::MethodNotAllowed => "the approval relay does not accept this method",
            Self::PayloadTooLarge => "the approval relay rejected the request size",
            Self::UnsupportedMediaType => "the approval relay rejected the content type",
            Self::ProviderUnavailable => "the approval relay does not support this push provider",
            Self::SessionAlertsUnavailable => {
                "the approval relay does not advertise session alerts"
            }
            Self::KindUnavailable => "the approval relay cannot deliver this session alert",
            Self::RateLimited { .. } => "the approval relay is rate limiting this host",
            Self::InvalidToken => "the push provider no longer knows this phone",
            Self::NotDelivered => "the approval relay could not deliver the alert",
            Self::ApprovalActionsUnsupported => {
                "the push worker does not accept approval notification actions"
            }
            Self::Internal => "the approval relay failed the request",
            Self::StoreUnavailable => "the approval relay store is unavailable",
            Self::UnexpectedStatus(_) => "the approval relay returned an unexpected status",
            Self::UnexpectedResponse => "the approval relay returned an unexpected body",
            Self::ApprovalActionsUnavailable => {
                "the approval relay does not support FCM approval actions"
            }
            Self::Timeout => "the approval relay request timed out",
            Self::Transport => "the approval relay could not be reached",
        })
    }
}

impl std::error::Error for Error {}

/// The push provider for an installation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Provider {
    Apns,
    Fcm,
}

/// The relay's opaque identifier for one paired installation.
#[derive(Clone, PartialEq, Eq)]
pub struct InstallationId(String);

impl InstallationId {
    /// Printable, non-space ASCII, 1 to 128 bytes.
    pub fn new(value: &str) -> Result<Self, Invalid> {
        let bytes = value.as_bytes();
        (matches!(bytes.len(), 1..=128) && bytes.iter().all(|b| (b'!'..=b'~').contains(b)))
            .then(|| Self(value.to_owned()))
            .ok_or(Invalid::InstallationId)
    }

    /// Base64url without padding of SHA-256 over the domain and the wire ID's ASCII bytes.
    #[cfg(feature = "server")]
    pub(crate) fn routing_hint_v1(&self) -> String {
        let mut digest = Sha256::new();
        digest.update(b"ox.push_pairing_hint.v1\0");
        digest.update(self.0.as_bytes());
        URL_SAFE_NO_PAD.encode(digest.finalize())
    }
}

impl fmt::Debug for InstallationId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("InstallationId(<redacted>)")
    }
}

/// Active states accepted by the OX worker for an already-started activity.
#[cfg(feature = "server")]
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum LiveActivityPhase {
    Running,
    NeedsApproval,
}

/// The APNs or FCM routing token a phone gave its host.
#[derive(Clone, PartialEq, Eq)]
pub struct RoutingToken(String);

impl RoutingToken {
    /// Printable, non-space ASCII, 8 to 4096 bytes.
    pub fn new(value: &str) -> Result<Self, Invalid> {
        let bytes = value.as_bytes();
        (matches!(bytes.len(), 8..=4096) && bytes.iter().all(|b| (b'!'..=b'~').contains(b)))
            .then(|| Self(value.to_owned()))
            .ok_or(Invalid::RoutingToken)
    }
}

impl fmt::Debug for RoutingToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("RoutingToken(<redacted>)")
    }
}

/// The relay-facing reference for one approval event.
#[derive(Clone, PartialEq, Eq)]
pub struct EventRef(String);

impl EventRef {
    /// Base64url characters, 16 to 128 bytes.
    pub fn new(value: &str) -> Result<Self, Invalid> {
        let bytes = value.as_bytes();
        (matches!(bytes.len(), 16..=128)
            && bytes
                .iter()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_')))
        .then(|| Self(value.to_owned()))
        .ok_or(Invalid::EventRef)
    }
}

impl fmt::Debug for EventRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("EventRef(<redacted>)")
    }
}

/// The canonical reference for one typed session alert: `s1_` followed by the
/// unpadded base64url encoding of exactly 32 bytes.
#[derive(Clone, PartialEq, Eq)]
pub struct SessionRef(String);

impl SessionRef {
    pub fn new(value: &str) -> Result<Self, Invalid> {
        value
            .strip_prefix(SESSION_REF_PREFIX)
            .is_some_and(crate::approval_ref::is_ref)
            .then(|| Self(value.to_owned()))
            .ok_or(Invalid::SessionRef)
    }

    fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for SessionRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SessionRef(<redacted>)")
    }
}

/// A registration request for one paired installation.
#[derive(Clone)]
pub struct Installation {
    installation_id: InstallationId,
    provider: Provider,
    routing_token: RoutingToken,
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "camelCase")]
struct MutationOrder {
    version: u64,
    operation_expires_at: i64,
}

impl MutationOrder {
    fn new(version: u64) -> Result<Self, Error> {
        if !(1..=MAX_SAFE_INTEGER as u64).contains(&version) {
            return Err(Error::BadRequest);
        }
        Ok(Self {
            version,
            operation_expires_at: unix_ms().saturating_add(MUTATION_LIFETIME_MS),
        })
    }
}

impl Installation {
    pub fn new(
        installation_id: InstallationId,
        provider: Provider,
        routing_token: RoutingToken,
    ) -> Self {
        Self {
            installation_id,
            provider,
            routing_token,
        }
    }
}

impl fmt::Debug for Installation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Installation")
            .field("installation_id", &self.installation_id)
            .field("provider", &self.provider)
            .field("routing_token", &self.routing_token)
            .finish()
    }
}

/// One approval alert for an already registered installation.
#[derive(Clone)]
pub struct Notification {
    installation_id: InstallationId,
    event_ref: EventRef,
    expires_at: i64,
    registration_version: Option<u64>,
    route: Option<Route>,
    /// Ask a stateless worker for the fixed lock-screen approval actions.
    approval_actions: bool,
}

/// Where a stateless worker sends the alert. A relay with a credential holds
/// this itself and never receives it with an alert.
#[derive(Clone)]
struct Route {
    provider: Provider,
    routing_token: RoutingToken,
    pairing_hint: Option<String>,
    kind: Kind,
}

/// Which fixed alert a stateless worker shows. The worker owns the words.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Approval,
    Question,
    Finished,
    GoalReached,
    Failed,
}

/// The only session alert kinds the durable FCM relay renders.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionKind {
    Finished,
    Failed,
    GoalReached,
}

impl Notification {
    /// `expires_at` is epoch milliseconds on the relay clock. The future and
    /// lifetime checks happen in [`Client::queue`] against the local clock.
    pub fn new(
        installation_id: InstallationId,
        event_ref: EventRef,
        expires_at: i64,
    ) -> Result<Self, Invalid> {
        (1..=MAX_SAFE_INTEGER)
            .contains(&expires_at)
            .then_some(Self {
                installation_id,
                event_ref,
                expires_at,
                registration_version: None,
                route: None,
                approval_actions: false,
            })
            .ok_or(Invalid::ExpiresAt)
    }

    /// Carry the confirmed host generation with the enqueue so a relay that
    /// understands it can reject an alert for a rotated or revoked binding.
    /// A relay without the optional field ignores it.
    pub fn with_registration_version(mut self, version: u64) -> Result<Self, Invalid> {
        if !(1..=MAX_SAFE_INTEGER as u64).contains(&version) {
            return Err(Invalid::RegistrationVersion);
        }
        self.registration_version = Some(version);
        Ok(self)
    }

    /// Carry the phone's provider and routing token, and the optional pairing
    /// hint, for a stateless worker. A relay with a credential is never sent
    /// them.
    pub fn with_route(
        mut self,
        provider: Provider,
        routing_token: RoutingToken,
        pairing_hint: Option<String>,
        kind: Kind,
    ) -> Self {
        self.route = Some(Route {
            provider,
            routing_token,
            pairing_hint,
            kind,
        });
        self
    }

    /// The installation this alert is addressed to. It is the opaque relay
    /// identifier, never a provider routing token.
    pub fn installation_id(&self) -> &InstallationId {
        &self.installation_id
    }

    /// The opaque reference the phone uses to look up the live approval.
    pub fn event_ref(&self) -> &EventRef {
        &self.event_ref
    }

    /// The relay-clock epoch milliseconds after which this alert is stale.
    pub fn expires_at(&self) -> i64 {
        self.expires_at
    }

    /// The kind of alert a stateless worker is asked to show.
    pub fn kind(&self) -> Option<Kind> {
        self.route.as_ref().map(|route| route.kind)
    }

    /// Ask a stateless worker to attach its one fixed approval action
    /// category. The caller must have proved a live exact approval with a
    /// canonical reference and pairing hint; [`Client::queue`] refuses the
    /// request before the network otherwise.
    pub fn with_approval_actions(mut self) -> Self {
        self.approval_actions = true;
        self
    }

    /// The same alert as a worker without the field sends. The sender uses
    /// this once when a worker predating the field refuses it, so the
    /// ordinary tap-through alert still arrives.
    pub fn without_approval_actions(mut self) -> Self {
        self.approval_actions = false;
        self
    }

    /// Whether this alert asks for the lock-screen approval actions.
    pub fn requests_approval_actions(&self) -> bool {
        self.approval_actions
    }

    /// The confirmed host generation, when the caller supplied one.
    pub fn registration_version(&self) -> Option<u64> {
        self.registration_version
    }
}

impl fmt::Debug for Notification {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Notification")
            .field("installation_id", &self.installation_id)
            .field("event_ref", &self.event_ref)
            .field("expires_at", &self.expires_at)
            .field("registration_version", &self.registration_version)
            .field("route", &self.route.as_ref().map(|_| "<redacted>"))
            .field("approval_actions", &self.approval_actions)
            .finish()
    }
}

/// One explicit typed session alert for a durable FCM installation.
#[derive(Clone)]
pub struct SessionNotification {
    installation_id: InstallationId,
    event_ref: SessionRef,
    expires_at: i64,
    kind: SessionKind,
    registration_version: u64,
}

impl SessionNotification {
    /// Build a typed notification that a relay can render as finished, failed
    /// or goal reached copy. The installation id and reference must be the
    /// canonical values the durable FCM path hashes and resolves, and the
    /// confirmed registration version is required rather than optional.
    pub fn new(
        installation_id: InstallationId,
        event_ref: SessionRef,
        expires_at: i64,
        kind: SessionKind,
        registration_version: u64,
    ) -> Result<Self, Invalid> {
        if !crate::approval_ref::is_ref(&installation_id.0) {
            return Err(Invalid::SessionInstallationId);
        }
        if !(1..=MAX_SAFE_INTEGER).contains(&expires_at) {
            return Err(Invalid::ExpiresAt);
        }
        if !(1..=MAX_SAFE_INTEGER as u64).contains(&registration_version) {
            return Err(Invalid::RegistrationVersion);
        }
        Ok(Self {
            installation_id,
            event_ref,
            expires_at,
            kind,
            registration_version,
        })
    }

    /// The durable FCM installation this alert is addressed to.
    pub fn installation_id(&self) -> &InstallationId {
        &self.installation_id
    }

    /// The canonical `s1_` reference the phone uses for its exact lookup.
    pub fn event_ref(&self) -> &SessionRef {
        &self.event_ref
    }

    /// The relay-clock epoch milliseconds after which this alert is stale.
    pub fn expires_at(&self) -> i64 {
        self.expires_at
    }

    /// The fixed copy this alert asks the relay to render.
    pub fn kind(&self) -> SessionKind {
        self.kind
    }

    /// The confirmed host generation carried with the enqueue.
    pub fn registration_version(&self) -> u64 {
        self.registration_version
    }
}

impl fmt::Debug for SessionNotification {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SessionNotification")
            .field("installation_id", &self.installation_id)
            .field("event_ref", &self.event_ref)
            .field("expires_at", &self.expires_at)
            .field("kind", &self.kind)
            .field("registration_version", &self.registration_version)
            .finish()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RegistrationStatus {
    Registered,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RevocationStatus {
    Revoked,
    NotRegistered,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QueueStatus {
    Queued,
    Duplicate,
}

/// A relay client bound to one origin and credential.
#[derive(Clone)]
pub struct Client {
    origin: String,
    max_notification_lifetime: Duration,
    /// `None` for a stateless worker.
    authorization: Option<HeaderValue>,
    http: reqwest::Client,
}

fn shared_http() -> std::io::Result<reqwest::Client> {
    static HTTP: std::sync::Mutex<Option<reqwest::Client>> = std::sync::Mutex::new(None);
    let mut guard = HTTP.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(client) = guard.as_ref() {
        return Ok(client.clone());
    }
    let client = reqwest::Client::builder()
        .https_only(true)
        .redirect(reqwest::redirect::Policy::none())
        // The trusted origin is contacted directly. An environment proxy
        // is not part of that configuration and must not pick a different
        // destination for the bearer credential.
        .no_proxy()
        .connect_timeout(CONNECT_TIMEOUT)
        .timeout(REQUEST_TIMEOUT)
        .build()
        .map_err(|_| std::io::Error::other("approval relay transport"))?;
    *guard = Some(client.clone());
    Ok(client)
}

impl Client {
    /// Build the HTTPS transport. Redirects are never followed, the scheme is
    /// pinned to HTTPS and both connecting and the whole request are bounded.
    pub fn new(config: Config) -> std::io::Result<Self> {
        let authorization = config
            .credential
            .as_ref()
            .map(|credential| {
                HeaderValue::from_str(&format!("Bearer {}", credential.0))
                    .map_err(|_| std::io::Error::other("approval relay credential"))
            })
            .transpose()?;
        let http = shared_http()?;
        Ok(Self::with_http(config, authorization, http))
    }

    fn with_http(
        config: Config,
        mut authorization: Option<HeaderValue>,
        http: reqwest::Client,
    ) -> Self {
        if let Some(authorization) = &mut authorization {
            authorization.set_sensitive(true);
        }
        Self {
            origin: config.origin,
            max_notification_lifetime: config.max_notification_lifetime,
            authorization,
            http,
        }
    }

    #[cfg(any(test, feature = "server"))]
    fn matches_config(&self, config: &Config) -> bool {
        self.origin == config.origin
            && self.max_notification_lifetime == config.max_notification_lifetime
            && match (&self.authorization, &config.credential) {
                (Some(authorization), Some(credential)) => {
                    authorization.as_bytes().strip_prefix(b"Bearer ")
                        == Some(credential.0.as_bytes())
                }
                (None, None) => true,
                _ => false,
            }
    }

    /// Whether this client talks to a stateless worker: no credential, no
    /// registration at the far end, and the routing token sent with each alert.
    pub fn is_stateless(&self) -> bool {
        self.authorization.is_none()
    }

    /// The furthest ahead a queued notification may expire. A caller that
    /// wants a short alert lifetime still has to stay inside this bound.
    pub fn max_notification_lifetime(&self) -> Duration {
        self.max_notification_lifetime
    }

    /// `PUT /v1/registrations`.
    pub async fn register(&self, installation: &Installation) -> Result<RegistrationStatus, Error> {
        self.register_inner(installation, None, None).await
    }

    /// Register or rotate with the installation's durable host generation.
    pub async fn register_versioned(
        &self,
        installation: &Installation,
        version: u64,
    ) -> Result<RegistrationStatus, Error> {
        self.register_inner(installation, Some(MutationOrder::new(version)?), None)
            .await
    }

    /// Check whether the credentialed relay supports versioned FCM approval
    /// actions. An older deployment omits this endpoint.
    pub async fn supports_fcm_approval_actions(&self) -> Result<bool, Error> {
        if self.is_stateless() {
            return Ok(false);
        }
        let response = self
            .send(Method::GET, "/v1/capabilities/approval-actions", Vec::new())
            .await?;
        match response.status().as_u16() {
            200 => {}
            401 => return Err(Error::Unauthorized),
            404 => return Ok(false),
            code => return Err(Error::UnexpectedStatus(code)),
        }
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase", deny_unknown_fields)]
        struct Capabilities {
            approval_actions: u8,
        }
        let body = bounded_body(response).await?;
        if !body.trim_ascii_start().starts_with(b"{") {
            return Err(Error::UnexpectedResponse);
        }
        match serde_json::from_slice::<Capabilities>(&body) {
            Ok(Capabilities {
                approval_actions: 0,
            }) => Ok(false),
            Ok(Capabilities {
                approval_actions: 1,
            }) => Ok(true),
            _ => Err(Error::UnexpectedResponse),
        }
    }

    /// Register a canonical FCM installation with an explicit action opt-in.
    pub async fn register_fcm_approval_actions_versioned(
        &self,
        installation: &Installation,
        version: u64,
    ) -> Result<RegistrationStatus, Error> {
        let order = MutationOrder::new(version)?;
        if installation.provider != Provider::Fcm
            || !crate::approval_ref::is_ref(&installation.installation_id.0)
        {
            return Err(Error::BadRequest);
        }
        if !self.supports_fcm_approval_actions().await? {
            return Err(Error::ApprovalActionsUnavailable);
        }
        self.register_inner(installation, Some(order), Some(true))
            .await
    }

    async fn register_inner(
        &self,
        installation: &Installation,
        order: Option<MutationOrder>,
        approval_actions: Option<bool>,
    ) -> Result<RegistrationStatus, Error> {
        // A stateless worker keeps no registration: the host's own record is
        // the whole enrollment.
        if self.is_stateless()
            && crate::push_service::is_built_in_origin(&self.origin)
            && installation.provider == Provider::Fcm
        {
            return Err(Error::ProviderUnavailable);
        }
        if self.is_stateless() {
            return Ok(RegistrationStatus::Registered);
        }
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Body<'a> {
            installation_id: &'a str,
            provider: Provider,
            routing_token: &'a str,
            #[serde(skip_serializing_if = "Option::is_none")]
            approval_actions: Option<bool>,
            #[serde(flatten)]
            order: Option<MutationOrder>,
        }
        let body = serde_json::to_vec(&Body {
            installation_id: &installation.installation_id.0,
            provider: installation.provider,
            routing_token: &installation.routing_token.0,
            approval_actions,
            order,
        })
        .map_err(|_| Error::UnexpectedResponse)?;
        match self
            .exchange(
                Method::PUT,
                REGISTRATIONS,
                body,
                reqwest::StatusCode::OK,
                order.map(|order| order.version),
            )
            .await?
        {
            Status::Registered => Ok(RegistrationStatus::Registered),
            _ => Err(Error::UnexpectedResponse),
        }
    }

    /// `DELETE /v1/registrations`.
    pub async fn revoke(
        &self,
        installation_id: &InstallationId,
    ) -> Result<RevocationStatus, Error> {
        self.revoke_inner(installation_id, None).await
    }

    /// Revoke with the installation's durable host generation.
    pub async fn revoke_versioned(
        &self,
        installation_id: &InstallationId,
        version: u64,
    ) -> Result<RevocationStatus, Error> {
        self.revoke_inner(installation_id, Some(MutationOrder::new(version)?))
            .await
    }

    async fn revoke_inner(
        &self,
        installation_id: &InstallationId,
        order: Option<MutationOrder>,
    ) -> Result<RevocationStatus, Error> {
        // Nothing to revoke at a stateless worker: once the host drops the
        // routing token, no alert can be addressed to the phone.
        if self.is_stateless() {
            return Ok(RevocationStatus::Revoked);
        }
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Body<'a> {
            installation_id: &'a str,
            #[serde(flatten)]
            order: Option<MutationOrder>,
        }
        let body = serde_json::to_vec(&Body {
            installation_id: &installation_id.0,
            order,
        })
        .map_err(|_| Error::UnexpectedResponse)?;
        match self
            .exchange(
                Method::DELETE,
                REGISTRATIONS,
                body,
                reqwest::StatusCode::OK,
                order.map(|order| order.version),
            )
            .await?
        {
            Status::Revoked => Ok(RevocationStatus::Revoked),
            Status::NotRegistered => Ok(RevocationStatus::NotRegistered),
            _ => Err(Error::UnexpectedResponse),
        }
    }

    /// `POST /v1/notifications`. The expiry is checked here first, so an
    /// expired or too-distant alert never reaches the network.
    pub async fn queue(&self, notification: &Notification) -> Result<QueueStatus, Error> {
        self.check_expiry(notification.expires_at)?;
        if self.is_stateless() {
            return self.push(notification).await;
        }
        if matches!(
            notification.kind(),
            Some(Kind::Finished | Kind::Failed | Kind::GoalReached)
        ) {
            // A pending stateless send can race a switch to a durable relay.
            // Its session reference cannot be sent as an ordinary approval.
            return Err(Error::SessionAlertsUnavailable);
        }
        if notification.approval_actions
            && notification.route.as_ref().is_some_and(|route| {
                route.provider == Provider::Fcm && route.kind == Kind::Approval
            })
        {
            return self.queue_fcm_approval_actions(notification).await;
        }
        self.enqueue_approval(notification, false).await
    }

    /// Request Android actions for a live, versioned FCM enrollment. Relays
    /// that report no support receive the ordinary approval notification.
    pub async fn queue_fcm_approval_actions(
        &self,
        notification: &Notification,
    ) -> Result<QueueStatus, Error> {
        if self.is_stateless() {
            return Err(Error::ApprovalActionsUnavailable);
        }
        if notification.registration_version.is_none()
            || !crate::approval_ref::is_ref(&notification.installation_id.0)
            || !crate::approval_ref::is_ref(&notification.event_ref.0)
        {
            return Err(Error::BadRequest);
        }
        self.check_expiry(notification.expires_at)?;
        let approval_actions = self.supports_fcm_approval_actions().await?;
        self.check_expiry(notification.expires_at)?;
        self.enqueue_approval(notification, approval_actions).await
    }

    async fn enqueue_approval(
        &self,
        notification: &Notification,
        approval_actions: bool,
    ) -> Result<QueueStatus, Error> {
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Body<'a> {
            installation_id: &'a str,
            event_ref: &'a str,
            expires_at: i64,
            #[serde(skip_serializing_if = "Option::is_none")]
            registration_version: Option<u64>,
            #[serde(skip_serializing_if = "Option::is_none")]
            approval_actions: Option<bool>,
        }
        let body = serde_json::to_vec(&Body {
            installation_id: &notification.installation_id.0,
            event_ref: &notification.event_ref.0,
            expires_at: notification.expires_at,
            registration_version: notification.registration_version,
            approval_actions: approval_actions.then_some(true),
        })
        .map_err(|_| Error::UnexpectedResponse)?;
        self.enqueue(body).await
    }

    /// `GET /v1/capabilities`, then `POST /v1/notifications` with a typed
    /// session kind. A capability that is not the exact
    /// `200 {"sessionAlerts":1}` answer fails closed. This path never falls
    /// back to the ordinary approval body, and a stateless worker is refused.
    pub async fn queue_session(
        &self,
        notification: &SessionNotification,
    ) -> Result<QueueStatus, Error> {
        if self.is_stateless() {
            return Err(Error::SessionAlertsUnavailable);
        }
        self.check_expiry(notification.expires_at)?;
        self.require_session_alerts().await?;
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Body<'a> {
            installation_id: &'a str,
            event_ref: &'a str,
            expires_at: i64,
            kind: SessionKind,
            registration_version: u64,
        }
        let body = serde_json::to_vec(&Body {
            installation_id: &notification.installation_id.0,
            event_ref: notification.event_ref.as_str(),
            expires_at: notification.expires_at,
            kind: notification.kind,
            registration_version: notification.registration_version,
        })
        .map_err(|_| Error::UnexpectedResponse)?;
        self.enqueue(body).await
    }

    /// Whether this relay advertises the exact typed session-alert capability
    /// the send path requires. This is the same request, bearer credential,
    /// timeout and parser as [`Self::queue_session`], so a settings surface
    /// that reveals the opt-in cannot promise more than an actual send checks.
    /// A stateless worker has no capability endpoint and answers `false`
    /// without a request.
    #[cfg(any(test, feature = "server"))]
    pub(crate) async fn supports_session_alerts(&self) -> bool {
        !self.is_stateless() && self.require_session_alerts().await.is_ok()
    }

    async fn enqueue(&self, body: Vec<u8>) -> Result<QueueStatus, Error> {
        match self
            .exchange(
                Method::POST,
                NOTIFICATIONS,
                body,
                reqwest::StatusCode::ACCEPTED,
                None,
            )
            .await?
        {
            Status::Queued => Ok(QueueStatus::Queued),
            Status::Duplicate => Ok(QueueStatus::Duplicate),
            _ => Err(Error::UnexpectedResponse),
        }
    }

    fn check_expiry(&self, expires_at: i64) -> Result<(), Error> {
        let now = unix_ms();
        if expires_at <= now {
            return Err(Error::Expired);
        }
        let lifetime = self
            .max_notification_lifetime
            .as_millis()
            .min(i64::MAX as u128) as i64;
        if expires_at.saturating_sub(now) > lifetime {
            return Err(Error::ExpiryTooFar);
        }
        Ok(())
    }

    async fn require_session_alerts(&self) -> Result<(), Error> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase", deny_unknown_fields)]
        struct Capabilities {
            session_alerts: u8,
        }

        let response = self.send(Method::GET, CAPABILITIES, Vec::new()).await?;
        let status = response.status().as_u16();
        if status != 200 {
            return Err(match status {
                401 => Error::Unauthorized,
                404 => Error::SessionAlertsUnavailable,
                code => Error::UnexpectedStatus(code),
            });
        }
        let body = bounded_body(response).await?;
        // Serde structs can also decode sequences. This capability requires
        // an object before its fields and version can be checked.
        if !body.trim_ascii_start().starts_with(b"{") {
            return Err(Error::SessionAlertsUnavailable);
        }
        match serde_json::from_slice::<Capabilities>(&body) {
            Ok(Capabilities { session_alerts: 1 }) => Ok(()),
            _ => Err(Error::SessionAlertsUnavailable),
        }
    }

    /// End a single ActivityKit token through the configured OX worker.
    /// The caller passes no thread, turn, or user-defined presentation data.
    #[cfg(feature = "server")]
    pub(crate) async fn end_live_activity(&self, token: &RoutingToken) -> Result<(), Error> {
        self.send_live_activity(token, None, None).await
    }

    #[cfg(feature = "server")]
    pub(crate) async fn update_live_activity(
        &self,
        token: &RoutingToken,
        phase: LiveActivityPhase,
        anchor: Option<i64>,
    ) -> Result<(), Error> {
        let started_at = anchor.filter(|value| {
            phase == LiveActivityPhase::Running
                && (978_307_200..=unix_ms() / 1_000 - 2).contains(value)
        });
        self.send_live_activity(token, Some(phase), started_at)
            .await
    }

    #[cfg(feature = "server")]
    async fn send_live_activity(
        &self,
        token: &RoutingToken,
        phase: Option<LiveActivityPhase>,
        started_at: Option<i64>,
    ) -> Result<(), Error> {
        if !self.supports_live_activity() {
            return Err(Error::BadRequest);
        }
        let lifetime = self
            .max_notification_lifetime()
            .min(Duration::from_secs(90));
        let expires_at = unix_ms().saturating_add(lifetime.as_millis() as i64);
        self.check_expiry(expires_at)?;
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Body<'a> {
            routing_token: &'a str,
            expires_at: i64,
            #[serde(skip_serializing_if = "Option::is_none")]
            phase: Option<LiveActivityPhase>,
            #[serde(skip_serializing_if = "Option::is_none")]
            started_at: Option<i64>,
        }
        let body = serde_json::to_vec(&Body {
            routing_token: &token.0,
            expires_at,
            phase,
            started_at,
        })
        .map_err(|_| Error::UnexpectedResponse)?;
        let path = if phase.is_some() {
            LIVE_ACTIVITY_UPDATE
        } else {
            LIVE_ACTIVITY_END
        };
        let result = self.send(Method::POST, path, body).await?;
        match result.status().as_u16() {
            200 => {
                let body = bounded_body(result).await?;
                if push_error_status(&body).as_deref() == Some("delivered") {
                    Ok(())
                } else {
                    Err(Error::UnexpectedResponse)
                }
            }
            410 => Err(Error::InvalidToken),
            code => Err(Error::UnexpectedStatus(code)),
        }
    }

    #[cfg(feature = "server")]
    pub(crate) fn supports_live_activity(&self) -> bool {
        self.is_stateless() && crate::push_service::is_built_in_origin(&self.origin)
    }

    /// `POST /v2/push` at a stateless worker. One answer per alert: the
    /// worker has handed it to the push provider, or it has not.
    async fn push(&self, notification: &Notification) -> Result<QueueStatus, Error> {
        let Some(route) = &notification.route else {
            return Err(Error::BadRequest);
        };
        let approval_actions = notification.approval_actions;
        // The worker accepts the field only for an APNs approval whose
        // reference and pairing hint are the canonical 43-character forms.
        // Refuse anything else here, before the network.
        if approval_actions
            && !(route.provider == Provider::Apns
                && route.kind == Kind::Approval
                && crate::approval_ref::is_ref(&notification.event_ref.0)
                && route
                    .pairing_hint
                    .as_deref()
                    .is_some_and(crate::approval_ref::is_ref))
        {
            return Err(Error::BadRequest);
        }
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Body<'a> {
            provider: Provider,
            routing_token: &'a str,
            event_ref: &'a str,
            expires_at: i64,
            #[serde(skip_serializing_if = "Option::is_none")]
            pairing_hint: Option<&'a str>,
            // Left out for an approval, which is what a worker without the
            // field sends.
            #[serde(skip_serializing_if = "Option::is_none")]
            kind: Option<Kind>,
            // Absent for every alert that does not ask for the fixed
            // lock-screen actions, which is byte-for-byte the older body.
            #[serde(skip_serializing_if = "Option::is_none")]
            approval_actions: Option<bool>,
        }
        let body = serde_json::to_vec(&Body {
            provider: route.provider,
            routing_token: &route.routing_token.0,
            event_ref: &notification.event_ref.0,
            expires_at: notification.expires_at,
            pairing_hint: route.pairing_hint.as_deref(),
            kind: (route.kind != Kind::Approval).then_some(route.kind),
            approval_actions: approval_actions.then_some(true),
        })
        .map_err(|_| Error::UnexpectedResponse)?;
        let response = self.send(Method::POST, PUSH, body).await?;
        let status = response.status().as_u16();
        let retry_after = response
            .headers()
            .get(RETRY_AFTER)
            .and_then(|value| value.to_str().ok())
            .and_then(retry_after);
        if status != 200 {
            // Only the explicit refusal names the worker's `invalid_request`
            // word, which is the one answer that proves the body was never
            // sent to APNs. An ordinary 400 keeps its earlier meaning and is
            // not read, so an oversized body still answers as before.
            let body = if status == 400 && approval_actions {
                bounded_body(response).await.unwrap_or_default()
            } else {
                Vec::new()
            };
            return Err(match status {
                400 if approval_actions
                    && push_error_status(&body).as_deref() == Some("invalid_request") =>
                {
                    Error::ApprovalActionsUnsupported
                }
                400 => Error::BadRequest,
                404 => Error::NotFound,
                405 => Error::MethodNotAllowed,
                410 => Error::InvalidToken,
                413 => Error::PayloadTooLarge,
                422 => Error::Expired,
                429 => Error::RateLimited { retry_after },
                502 | 503 => Error::NotDelivered,
                code => Error::UnexpectedStatus(code),
            });
        }
        #[derive(Deserialize)]
        struct Delivered {
            status: String,
        }
        let body = bounded_body(response).await?;
        match serde_json::from_slice::<Delivered>(&body) {
            Ok(reply) if reply.status == "delivered" => Ok(QueueStatus::Queued),
            _ => Err(Error::UnexpectedResponse),
        }
    }

    async fn send(&self, method: Method, path: &str, body: Vec<u8>) -> Result<Response, Error> {
        if body.len() > MAX_REQUEST_BYTES {
            return Err(Error::RequestTooLarge);
        }
        let mut headers = HeaderMap::new();
        if let Some(authorization) = &self.authorization {
            headers.insert(AUTHORIZATION, authorization.clone());
        }
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        headers.insert(ACCEPT, HeaderValue::from_static("application/json"));
        self.http
            .request(method, format!("{}{}", self.origin, path))
            .headers(headers)
            .body(body)
            .send()
            .await
            .map_err(|e| {
                if e.is_timeout() {
                    Error::Timeout
                } else {
                    Error::Transport
                }
            })
    }

    async fn exchange(
        &self,
        method: Method,
        path: &str,
        body: Vec<u8>,
        expected: reqwest::StatusCode,
        version: Option<u64>,
    ) -> Result<Status, Error> {
        let response = self.send(method, path, body).await?;
        let status = response.status();
        let retry_after = response
            .headers()
            .get(RETRY_AFTER)
            .and_then(|value| value.to_str().ok())
            .and_then(retry_after);
        if status != expected {
            // Only the refused-status bodies that name a more specific reason
            // need reading; every other status maps without its body, so an
            // oversized error page cannot hide the status.
            let body = if matches!(status.as_u16(), 400 | 404 | 409 | 422) {
                bounded_body(response).await?
            } else {
                Vec::new()
            };
            return Err(failure(status.as_u16(), retry_after, &body));
        }
        let body = bounded_body(response).await?;
        let reply =
            serde_json::from_slice::<StatusBody>(&body).map_err(|_| Error::UnexpectedResponse)?;
        if reply.version != version {
            return Err(Error::UnexpectedResponse);
        }
        Ok(reply.status)
    }
}

impl fmt::Debug for Client {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Client")
            .field("origin", &self.origin)
            .field("credential", &"<redacted>")
            .field("max_notification_lifetime", &self.max_notification_lifetime)
            .finish_non_exhaustive()
    }
}

#[derive(Clone)]
struct Credential(String);

impl Credential {
    fn parse(value: &str) -> Option<Self> {
        let bytes = value.as_bytes();
        if bytes.len() != 43
            || !bytes
                .iter()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        {
            return None;
        }
        let decoded = URL_SAFE_NO_PAD.decode(value).ok()?;
        (decoded.len() == 32 && URL_SAFE_NO_PAD.encode(&decoded) == value)
            .then(|| Self(value.to_owned()))
    }
}

impl fmt::Debug for Credential {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Credential(<redacted>)")
    }
}

fn canonical_origin(input: &str) -> Option<String> {
    let url = Url::parse(input).ok()?;
    url.host_str()?;
    (url.scheme() == "https"
        && url.username().is_empty()
        && url.password().is_none()
        && url.path() == "/"
        && url.query().is_none()
        && url.fragment().is_none()
        && url.origin().ascii_serialization() == input)
        .then(|| url.origin().ascii_serialization())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StatusBody {
    status: Status,
    #[serde(default, deserialize_with = "present_version")]
    version: Option<u64>,
}

fn present_version<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<u64>, D::Error> {
    u64::deserialize(deserializer).map(Some)
}

#[derive(Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum Status {
    Registered,
    Revoked,
    NotRegistered,
    Queued,
    Duplicate,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ErrorBody {
    error: String,
}

fn failure(status: u16, retry_after: Option<Duration>, body: &[u8]) -> Error {
    let code = error_code(body);
    let code = code.as_deref();
    match status {
        400 => match code {
            Some("expired") => Error::Expired,
            Some("expiry_too_far") => Error::ExpiryTooFar,
            Some("bad_request") => Error::BadRequest,
            _ => Error::UnexpectedResponse,
        },
        401 => Error::Unauthorized,
        404 => match code {
            Some("not_registered") => Error::NotRegistered,
            Some("not_found") => Error::NotFound,
            _ => Error::UnexpectedResponse,
        },
        405 => Error::MethodNotAllowed,
        409 if code == Some("stale") => Error::StaleOperation,
        410 => Error::Revoked,
        413 => Error::PayloadTooLarge,
        415 => Error::UnsupportedMediaType,
        422 if code == Some("provider_unavailable") => Error::ProviderUnavailable,
        422 if code == Some("kind_unavailable") => Error::KindUnavailable,
        429 => Error::RateLimited { retry_after },
        500 => Error::Internal,
        503 => Error::StoreUnavailable,
        code => Error::UnexpectedStatus(code),
    }
}

fn error_code(body: &[u8]) -> Option<String> {
    serde_json::from_slice::<ErrorBody>(body)
        .ok()
        .map(|body| body.error)
}

/// The fixed status word a stateless worker answers with.
#[derive(Deserialize)]
struct PushErrorBody {
    status: String,
}

fn push_error_status(body: &[u8]) -> Option<String> {
    serde_json::from_slice::<PushErrorBody>(body)
        .ok()
        .map(|body| body.status)
}

fn retry_after(value: &str) -> Option<Duration> {
    if value.is_empty() || !value.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let seconds = value.parse::<u64>().ok()?;
    (1..=MAX_RETRY_AFTER.as_secs())
        .contains(&seconds)
        .then(|| Duration::from_secs(seconds))
}

/// Read at most [`MAX_RESPONSE_BYTES`], refusing a larger declared length
/// before reading and a streamed body at the first byte past the bound.
async fn bounded_body(mut response: Response) -> Result<Vec<u8>, Error> {
    if response
        .content_length()
        .is_some_and(|length| length > MAX_RESPONSE_BYTES as u64)
    {
        return Err(Error::ResponseTooLarge);
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|e| {
        if e.is_timeout() {
            Error::Timeout
        } else {
            Error::Transport
        }
    })? {
        if body.len() + chunk.len() > MAX_RESPONSE_BYTES {
            return Err(Error::ResponseTooLarge);
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

fn unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis().min(MAX_SAFE_INTEGER as u128) as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests;

/// Durable local enrollment state. The host lifecycle that uses it is
/// [`service`], which the server starts under the existing state directory.
#[allow(dead_code)]
pub(crate) mod enrollment;
#[allow(dead_code)]
pub(crate) mod host_config;
#[cfg(feature = "server")]
pub(crate) mod service;
#[cfg(feature = "server")]
pub(crate) mod session_alert;
