//! Host lifecycle for native push enrollment.
//!
//! The settings surface exposes three signed actions:
//!
//! - `native_push_status` reads the durable enrollment record and reports
//!   `not_configured`, `disabled`, `pending` or `enabled`. An opted-in status
//!   read for an active enrollment also gets its opaque routing hint.
//! - `native_push_enable` records the provider and routing token for the
//!   calling paired phone and leaves the installation pending until the relay
//!   confirms the operation generation.
//! - `native_push_disable` persists a local revocation before any relay work,
//!   so delivery is ineligible at once. The relay is notified in the
//!   background and the tombstone is cleared only when the relay answers.
//!
//! No reply carries a routing token or an installation id. The device id is
//! always the caller's authenticated paired phone; nothing here accepts a
//! device, installation or generation from the request.
//!
//! This module only enrolls. Sending an approval notification is a separate
//! lifecycle, and it must check the current pairing registry too.
//!
//! Timing rules:
//!
//! - One store is opened lazily per service and kept behind a blocking mutex.
//!   Every local read or mutation runs on a blocking thread under that mutex,
//!   so an unsynced replacement stays visible as unsettled until a later
//!   `settle` writes it durably. Reads and relay passes settle first, and a
//!   pass that cannot settle reports no success and retries.
//! - No store lock is held across a relay request. Only the store's exact
//!   installation-and-generation check settles an answer.
//! - One background task reconciles one device at a time, so relay operations
//!   for an installation are serialized and a restarted host picks up every
//!   pending operation again. Per-device retries back off, and every pass
//!   visits only the records in the bounded enrollment file.
//! - A relay request is never treated as success because it timed out or
//!   because the local record was merely written. Only the matching
//!   installation id and generation settle an operation.

use super::{
    Client, Error as RelayError, Installation, InstallationId, Provider, RegistrationStatus,
    RevocationStatus, RoutingToken,
    enrollment::{
        self, DeviceId, Enrollment, Error as StateError, PendingRegistration, PendingRevocation,
        Store,
    },
    host_config, session_alert,
};
use crate::admin::DeviceClass;
use std::{
    collections::HashMap,
    future::Future,
    path::PathBuf,
    pin::Pin,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::sync::Notify;

/// How often an idle background pass looks for work.
const TICK: Duration = Duration::from_secs(15);
/// First retry delay after a retryable relay failure.
const RETRY_BASE: Duration = Duration::from_secs(5);
/// Longest delay between retries of the same operation.
const RETRY_MAX: Duration = Duration::from_secs(5 * 60);

/// The fixed answer to every native push settings action.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Status {
    /// No usable approval relay configuration.
    NotConfigured,
    /// The caller is a paired phone with no enrollment, or its revocation is
    /// waiting for the relay.
    Disabled,
    /// A first registration or a rotation is waiting for the relay.
    Pending,
    /// The relay confirmed the current provider and routing token.
    Enabled,
}

impl Status {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::NotConfigured => "not_configured",
            Self::Disabled => "disabled",
            Self::Pending => "pending",
            Self::Enabled => "enabled",
        }
    }
}

/// The relay operations the reconciliation pass performs. The real client
/// implements it; tests use a local fake with no network at all.
pub(crate) trait Relay: Send + Sync {
    fn register<'a>(
        &'a self,
        installation: &'a Installation,
        version: u64,
        approval_actions: bool,
    ) -> Pin<Box<dyn Future<Output = Result<RegistrationStatus, RelayError>> + Send + 'a>>;
    fn revoke<'a>(
        &'a self,
        installation_id: &'a InstallationId,
        version: u64,
    ) -> Pin<Box<dyn Future<Output = Result<RevocationStatus, RelayError>> + Send + 'a>>;
}

impl Relay for Client {
    fn register<'a>(
        &'a self,
        installation: &'a Installation,
        version: u64,
        approval_actions: bool,
    ) -> Pin<Box<dyn Future<Output = Result<RegistrationStatus, RelayError>> + Send + 'a>> {
        Box::pin(async move {
            if approval_actions {
                self.register_fcm_approval_actions_versioned(installation, version)
                    .await
            } else {
                self.register_versioned(installation, version).await
            }
        })
    }

    fn revoke<'a>(
        &'a self,
        installation_id: &'a InstallationId,
        version: u64,
    ) -> Pin<Box<dyn Future<Output = Result<RevocationStatus, RelayError>> + Send + 'a>> {
        Box::pin(Client::revoke_versioned(self, installation_id, version))
    }
}

/// What one reconciliation pass achieved for one device.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Outcome {
    /// The record is settled, or there was nothing to send.
    Done,
    /// A transient relay failure: try again with backoff.
    Retry,
    /// A refusal no retry can fix, such as a malformed request or a stale
    /// operation. Keep the local state and wait for a later user action,
    /// state change or long-delay retry.
    Stuck,
}

/// One process-wide enrollment lifecycle for one host state directory.
pub(crate) struct Service {
    dir: PathBuf,
    /// The one open enrollment store. The mutex serializes local
    /// read/modify/write cycles and preserves the store's in-memory
    /// `unsettled` flag until a later write makes the file durable. It is
    /// never held across a relay request.
    store: Arc<Mutex<Option<Store>>>,
    /// Wakes the background task after a local mutation.
    notify: Notify,
    pub(crate) session_alerts: Mutex<session_alert::Cache>,
    pub(crate) live_activities: crate::live_activity::Leases,
}

/// One durable, active enrollment a native alert may target.
#[derive(Clone)]
pub(crate) struct ActiveDelivery {
    pub(crate) device: String,
    pub(crate) installation_id: InstallationId,
    pub(crate) provider: Provider,
    pub(crate) generation: u64,
}

impl Service {
    pub(crate) fn new(dir: PathBuf) -> Self {
        Self {
            session_alerts: Mutex::new(session_alert::Cache::load(&dir)),
            dir,
            store: Arc::new(Mutex::new(None)),
            notify: Notify::new(),
            live_activities: Default::default(),
        }
    }

    /// Read the fixed status for one authenticated phone. This touches only
    /// the relay configuration and the local enrollment file.
    pub(crate) async fn status(&self, device: &str) -> Status {
        self.read_status(device, false).await.0
    }

    /// Read status and its routing hint from the same durable enrollment record.
    pub(crate) async fn status_with_hint(
        &self,
        device: &str,
    ) -> (Status, Option<String>, Option<bool>) {
        self.read_status(device, true).await
    }

    async fn read_status(
        &self,
        device: &str,
        include_hint: bool,
    ) -> (Status, Option<String>, Option<bool>) {
        let Some(device) = device_id(device) else {
            return (Status::NotConfigured, None, None);
        };
        let Some(config) = self.config().await else {
            return (Status::NotConfigured, None, None);
        };
        match self
            .file(move |store| {
                store.settle()?;
                Ok(store.view(&device))
            })
            .await
        {
            Ok(Some(view)) if !config.supports(view.provider()) => {
                (Status::NotConfigured, None, None)
            }
            Ok(Some(view)) => {
                let actions = (include_hint
                    && config.credential.is_some()
                    && view.provider() == Provider::Fcm)
                    .then_some(view.approval_actions);
                match view.state() {
                    enrollment::State::PendingRegistration => (Status::Pending, None, actions),
                    enrollment::State::Active => (
                        Status::Enabled,
                        include_hint.then(|| view.installation_id().routing_hint_v1()),
                        actions,
                    ),
                    enrollment::State::PendingRevocation => (Status::Disabled, None, None),
                }
            }
            Ok(None) => (Status::Disabled, None, None),
            // A host that cannot read its own enrollment state cannot promise
            // delivery either. The reason is never put in the reply.
            Err(_) => (Status::NotConfigured, None, None),
        }
    }

    /// Record an opt-in for one authenticated phone and return the fixed
    /// status. Nothing is recorded without usable relay configuration, and an
    /// uncertain directory sync is an error rather than a success status.
    pub(crate) async fn enable(
        &self,
        device: &str,
        provider: Provider,
        routing_token: RoutingToken,
    ) -> Result<Status, StateError> {
        self.enable_with_approval_actions(device, provider, routing_token, false)
            .await
    }

    pub(crate) async fn enable_with_approval_actions(
        &self,
        device: &str,
        provider: Provider,
        routing_token: RoutingToken,
        approval_actions: bool,
    ) -> Result<Status, StateError> {
        let Some(device) = device_id(device) else {
            return Err(StateError::InvalidDeviceId);
        };
        if !self.config().await.is_some_and(|c| c.supports(provider)) {
            return Ok(Status::NotConfigured);
        }
        let enrollment = self
            .file(move |store| {
                if approval_actions {
                    store.enroll_with_approval_actions(&device, provider, &routing_token, true)
                } else {
                    store.enroll(&device, provider, &routing_token)
                }
            })
            .await;
        // Even an unsettled write is worth retrying in the background, but it
        // is never reported as success to the phone.
        self.notify.notify_one();
        let enrollment = enrollment?;
        Ok(enrollment_status(enrollment))
    }

    pub(crate) async fn set_fcm_approval_actions(
        &self,
        device: &str,
        enabled: bool,
    ) -> Result<Status, StateError> {
        let Some(device) = device_id(device) else {
            return Err(StateError::InvalidDeviceId);
        };
        let enrollment = self
            .file(move |store| store.set_fcm_approval_actions(&device, enabled))
            .await;
        self.notify.notify_one();
        Ok(enrollment_status(enrollment?))
    }

    /// Persist a local revocation for one authenticated phone and return the
    /// fixed status. The local record is ineligible before this returns, even
    /// when the relay cannot be reached.
    pub(crate) async fn disable(&self, device: &str) -> Result<Status, StateError> {
        let Some(device) = device_id(device) else {
            return Err(StateError::InvalidDeviceId);
        };
        let result = self
            .file(move |store| match store.revoke(&device) {
                Ok(_) => Ok(()),
                Err(StateError::NotEnrolled) => Ok(()),
                Err(error) => Err(error),
            })
            .await;
        self.notify.notify_one();
        result?;
        Ok(Status::Disabled)
    }

    /// A relay client for the current configuration, or `None` when push is
    /// not configured or the configuration cannot be used.
    pub(crate) async fn relay(&self) -> Option<Client> {
        let dir = self.dir.clone();
        tokio::task::spawn_blocking(move || match host_config::load(&dir) {
            Ok(Some(config)) => Client::new(config).ok(),
            _ => None,
        })
        .await
        .ok()
        .flatten()
    }

    /// An open notification feed may outlive the relay file it started with.
    /// Check the current configuration before using that feed's client.
    pub(crate) async fn still_configured_for(&self, client: &Client) -> bool {
        let dir = self.dir.clone();
        let client = client.clone();
        tokio::task::spawn_blocking(move || {
            host_config::load(&dir)
                .is_ok_and(|config| config.is_some_and(|config| client.matches_config(&config)))
        })
        .await
        .unwrap_or(false)
    }

    /// Every device with a durable record, in a token-free form.
    pub(crate) async fn devices(&self) -> Vec<String> {
        self.file(move |store| {
            // An unsettled replacement is not enrolled state yet.
            store.settle()?;
            Ok(store
                .devices()
                .into_iter()
                .map(|device| device.as_str().to_owned())
                .collect())
        })
        .await
        .unwrap_or_default()
    }

    /// The devices delivery may target right now: a durable record with a
    /// confirmed, current registration. The pairing registry still decides
    /// whether each device is a live phone; this only reads enrollment state
    /// and holds no lock across a network request.
    pub(crate) async fn active_deliveries(&self) -> Vec<ActiveDelivery> {
        self.file(move |store| {
            // A replacement whose directory sync is still uncertain cannot
            // deliver. Settling first makes a durable record visible.
            store.settle()?;
            Ok(store
                .devices()
                .into_iter()
                .filter_map(|device| {
                    let delivery = store.delivery(&device)?;
                    Some(ActiveDelivery {
                        device: device.as_str().to_owned(),
                        installation_id: delivery.installation_id().clone(),
                        provider: delivery.provider(),
                        generation: delivery.generation(),
                    })
                })
                .collect())
        })
        .await
        .unwrap_or_default()
    }

    pub(crate) async fn alert_devices(&self) -> Vec<String> {
        let Some(config) = self.config().await else {
            return Vec::new();
        };
        self.active_deliveries()
            .await
            .into_iter()
            .filter(|delivery| config.supports(delivery.provider))
            .map(|delivery| delivery.device)
            .collect()
    }

    /// The current active installation and generation for one device, read
    /// again just before a send. `None` while a registration or revocation is
    /// pending, while the record is revoked, or while the state is not known
    /// to be durable.
    pub(crate) async fn current_delivery(&self, device: &str) -> Option<enrollment::Delivery> {
        let device = device_id(device)?;
        self.file(move |store| {
            store.settle()?;
            Ok(store.delivery(&device))
        })
        .await
        .ok()
        .flatten()
    }

    /// Whether this phone could turn on typed session alerts right now: a
    /// confirmed, current FCM enrollment on the configured relay, and that
    /// credentialed relay's exact session-alert capability. The enrollment
    /// and configuration are read fresh for the question; a stateless worker
    /// is refused before any request. A failure to reach the relay, or any
    /// answer other than the exact capability, is `false`.
    ///
    /// The capability request is an await. Afterwards the enrollment must
    /// still be the same confirmed FCM delivery for the same installation and
    /// generation, and the relay client must still match the current
    /// configuration, or the answer is `false`. This keeps a phone from
    /// showing a control the send path would refuse after a rotation,
    /// revocation or relay change.
    pub(crate) async fn supports_fcm_session_alerts(&self, device: &str) -> bool {
        let Some(delivery) = self.current_delivery(device).await else {
            return false;
        };
        if delivery.provider() != Provider::Fcm {
            return false;
        }
        let Some(relay) = self.relay().await else {
            return false;
        };
        if !relay.supports_session_alerts().await {
            return false;
        }
        let Some(current) = self.current_delivery(device).await else {
            return false;
        };
        current.provider() == Provider::Fcm
            && current.installation_id() == delivery.installation_id()
            && current.generation() == delivery.generation()
            && self.still_configured_for(&relay).await
    }

    /// Reconcile one device once.
    ///
    /// `member` is the current pairing registry: it must answer whether the
    /// device is still a live paired phone. It is consulted before a
    /// registration and again before a confirmation, so a pairing removed
    /// while a request was in flight is revoked rather than enabled.
    pub(crate) async fn reconcile_one<F>(
        &self,
        device: &str,
        member: &F,
        relay: Option<&dyn Relay>,
    ) -> Outcome
    where
        F: Fn(&str) -> bool + Sync + ?Sized,
    {
        let Some(device) = device_id(device) else {
            return Outcome::Done;
        };
        let present = member(device.as_str());
        if !present {
            self.session_alerts.lock().unwrap().forget(device.as_str());
        }
        let local = match self.local_step(&device, present).await {
            Ok(local) => local,
            Err(_) => return Outcome::Retry,
        };
        let Some(relay) = relay else {
            // Local revocation has already been persisted; the relay half
            // waits for a configuration to appear.
            return match local {
                Local::Nothing => Outcome::Done,
                _ => Outcome::Retry,
            };
        };
        match local {
            Local::Register(pending) => {
                // Check membership at registration time, not only at enqueue.
                if !member(device.as_str()) {
                    return Outcome::Retry;
                }
                let installation = Installation::new(
                    pending.installation_id().clone(),
                    pending.provider(),
                    pending.routing_token().clone(),
                );
                match relay
                    .register(
                        &installation,
                        pending.generation(),
                        pending.approval_actions(),
                    )
                    .await
                {
                    Ok(RegistrationStatus::Registered) => {
                        if !member(device.as_str()) {
                            // The pairing went away while the request was in
                            // flight. Persist a local revocation and let the
                            // next pass tell the relay.
                            return match self.local_revoke(&device).await {
                                Ok(_) => Outcome::Retry,
                                Err(_) => Outcome::Retry,
                            };
                        }
                        match self.confirm_registration(&device, &pending).await {
                            Ok(()) => Outcome::Done,
                            Err(_) => Outcome::Retry,
                        }
                    }
                    Err(RelayError::Revoked) => {
                        // The relay no longer knows this installation. Make
                        // the local record ineligible and let the revocation
                        // path clear it; this is not a success.
                        match self.local_revoke(&device).await {
                            Ok(_) | Err(_) => Outcome::Retry,
                        }
                    }
                    Err(error) if retryable(&error) => Outcome::Retry,
                    Err(_) => Outcome::Stuck,
                }
            }
            Local::Revoke(pending) => {
                match relay
                    .revoke(pending.installation_id(), pending.generation())
                    .await
                {
                    Ok(RevocationStatus::Revoked | RevocationStatus::NotRegistered) => {
                        match self.confirm_revocation(&device, &pending).await {
                            Ok(()) => Outcome::Done,
                            Err(_) => Outcome::Retry,
                        }
                    }
                    Err(error) if retryable(&error) => Outcome::Retry,
                    Err(_) => Outcome::Stuck,
                }
            }
            Local::Nothing => Outcome::Done,
        }
    }

    async fn config(&self) -> Option<super::Config> {
        let dir = self.dir.clone();
        tokio::task::spawn_blocking(move || host_config::load(&dir).ok().flatten())
            .await
            .ok()
            .flatten()
    }

    /// The local half of one pass: make a removed pairing ineligible first,
    /// then read whatever operation is due. All file work is serialized and
    /// runs on a blocking thread.
    async fn local_step(&self, device: &DeviceId, present: bool) -> Result<Local, StateError> {
        let device = device.clone();
        self.file(move |store| {
            // Never read or send from a replacement whose directory sync is
            // still uncertain. A failed settle keeps the record ineligible
            // and the pass retries.
            store.settle()?;
            if !present {
                return match store.revoke(&device) {
                    Ok(pending) => Ok(Local::Revoke(pending)),
                    Err(StateError::NotEnrolled) => Ok(Local::Nothing),
                    Err(error) => Err(error),
                };
            }
            if let Some(pending) = store.pending_registration(&device) {
                return Ok(Local::Register(pending));
            }
            if let Some(pending) = store.pending_revocation(&device) {
                return Ok(Local::Revoke(pending));
            }
            Ok(Local::Nothing)
        })
        .await
    }

    async fn local_revoke(&self, device: &DeviceId) -> Result<(), StateError> {
        let device = device.clone();
        self.file(move |store| match store.revoke(&device) {
            Ok(_) | Err(StateError::NotEnrolled) => Ok(()),
            Err(error) => Err(error),
        })
        .await
    }

    async fn confirm_registration(
        &self,
        device: &DeviceId,
        pending: &PendingRegistration,
    ) -> Result<(), StateError> {
        let device = device.clone();
        let installation_id = pending.installation_id().clone();
        let generation = pending.generation();
        self.file(move |store| {
            match store.confirm_registration(&device, &installation_id, generation) {
                // A late answer for an older operation must change nothing.
                Ok(()) | Err(StateError::Stale) => Ok(()),
                Err(error) => Err(error),
            }
        })
        .await
    }

    async fn confirm_revocation(
        &self,
        device: &DeviceId,
        pending: &PendingRevocation,
    ) -> Result<(), StateError> {
        let device = device.clone();
        let installation_id = pending.installation_id().clone();
        let generation = pending.generation();
        self.file(move |store| {
            match store.confirm_revocation(&device, &installation_id, generation) {
                Ok(()) | Err(StateError::Stale) => Ok(()),
                Err(error) => Err(error),
            }
        })
        .await
    }

    /// Run one operation on the single open store under its blocking mutex.
    /// The store is created lazily on first use and kept, so its `unsettled`
    /// flag survives until a later write makes the file durable. The mutex is
    /// never held across a relay request.
    async fn file<T, F>(&self, operation: F) -> Result<T, StateError>
    where
        T: Send + 'static,
        F: FnOnce(&mut Store) -> Result<T, StateError> + Send + 'static,
    {
        let dir = self.dir.clone();
        let slot = self.store.clone();
        tokio::task::spawn_blocking(move || {
            let mut slot = slot.lock().unwrap_or_else(|error| error.into_inner());
            if slot.is_none() {
                *slot = Some(Store::open(&dir)?);
            }
            operation(slot.as_mut().expect("enrollment store opened above"))
        })
        .await
        .map_err(|_| StateError::Write)?
    }
}

impl std::fmt::Debug for Service {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Service")
            .field("dir", &"<private state directory>")
            .finish_non_exhaustive()
    }
}

enum Local {
    Register(PendingRegistration),
    Revoke(PendingRevocation),
    Nothing,
}

fn device_id(device: &str) -> Option<DeviceId> {
    DeviceId::new(device).ok()
}

fn enrollment_status(enrollment: Enrollment) -> Status {
    match enrollment {
        Enrollment::Register => Status::Pending,
        Enrollment::Registered => Status::Enabled,
        Enrollment::RevocationPending => Status::Disabled,
    }
}

/// A failure that another pass, or a corrected configuration, may resolve.
/// Everything else is treated as fixed until the user acts again.
fn retryable(error: &RelayError) -> bool {
    matches!(
        error,
        RelayError::Timeout
            | RelayError::Transport
            | RelayError::RateLimited { .. }
            | RelayError::Internal
            | RelayError::StoreUnavailable
            | RelayError::Unauthorized
            | RelayError::UnexpectedStatus(_)
            | RelayError::UnexpectedResponse
            | RelayError::ResponseTooLarge
    )
}

#[derive(Clone, Copy)]
struct Retry {
    attempts: u32,
    at: Instant,
}

/// The background reconciliation loop. One pass handles one device at a time.
pub(crate) async fn watch(app: crate::server::App) {
    let Some(service) = app.push_relay.clone() else {
        return;
    };
    let mut changed = app.state.lock().unwrap().changed.subscribe();
    let member = {
        let app = app.clone();
        move |device: &str| {
            let state = app.state.lock().unwrap();
            state.alive(device) && state.device_class(device) == Some(DeviceClass::Phone)
        }
    };
    let mut retries: HashMap<String, Retry> = HashMap::new();
    loop {
        let devices = service.devices().await;
        let now = Instant::now();
        let due: Vec<&String> = devices
            .iter()
            .filter(|device| !retries.get(*device).is_some_and(|retry| retry.at > now))
            .collect();
        if !due.is_empty() {
            let relay = service.relay().await;
            for device in due {
                let outcome = service
                    .reconcile_one(
                        device,
                        &member,
                        relay.as_ref().map(|client| client as &dyn Relay),
                    )
                    .await;
                match outcome {
                    Outcome::Done => {
                        retries.remove(device);
                    }
                    Outcome::Retry | Outcome::Stuck => {
                        let retry = retries.entry(device.clone()).or_insert(Retry {
                            attempts: 0,
                            at: now,
                        });
                        retry.attempts = retry.attempts.saturating_add(1);
                        let shift = retry.attempts.min(7);
                        let delay = if outcome == Outcome::Stuck {
                            RETRY_MAX
                        } else {
                            RETRY_BASE.saturating_mul(1u32 << shift).min(RETRY_MAX)
                        };
                        retry.at = now + delay;
                    }
                }
            }
        }
        retries.retain(|device, _| devices.contains(device));

        // A user action or any pairing change retries every device at once.
        // Otherwise an idle tick lets a long backoff expire.
        {
            let notified = service.notify.notified();
            tokio::select! {
                _ = notified => retries.clear(),
                _ = changed.changed() => retries.clear(),
                _ = tokio::time::sleep(TICK) => {}
            }
        }
    }
}

#[cfg(test)]
mod tests;
