//! Durable host-side state for native push enrollment.
//!
//! One file, [`FILE_NAME`], in the host's existing state directory records one
//! enrollment per already-authorized paired device. The caller supplies the
//! trusted device id; this module never authenticates it and never contacts
//! the relay.
//!
//! The state machine is deliberately small:
//!
//! - A first [`Store::enroll`] generates one opaque random installation id for
//!   the device and records a pending registration.
//! - Delivery stays disabled until [`Store::confirm_registration`] records the
//!   relay's answer for the operation's generation. A rotation replaces the
//!   provider and routing token and disables delivery again until confirmed.
//! - A retry of the same provider and token returns the stored pending
//!   operation without writing, so a restarted host can resend it.
//! - [`Store::revoke`] makes the record ineligible at once and drops the
//!   routing token from the file. The record stays as a tombstone, and a new
//!   enrollment waits, until [`Store::confirm_revocation`] records the relay's
//!   answer. That confirmation removes the tombstone and frees the bounded
//!   slot; a later enrollment mints a fresh installation id.
//! - Every operation has a generation, and a confirmation must match both the
//!   installation id and the generation. A late answer for an older operation,
//!   or for an earlier installation id on the same device, is refused and
//!   changes nothing.
//!
//! The caller must serialize outbound operations per installation: keep one
//! registration or revocation in flight for a device and record its answer
//! before starting another. Generations reject a late answer, but they cannot
//! order two requests that are already at the relay.
//!
//! A replacement that is visible but whose directory sync fails leaves the new
//! state in memory, keeps delivery closed and returns [`Error::Unsettled`]. A
//! later mutation re-persists it, and reopening the store reads whatever
//! survived. A failure before the replacement is visible changes nothing.
//!
//! The file is private: the directory must be owned by this user with no group
//! or other bits, the file is opened without following a symlink or blocking on
//! a FIFO, must be a regular file owned by this user with no group or other
//! bits, and is read to at most [`MAX_BYTES`]. The default enrollment limit
//! bounds pending work after an outage and can be changed or disabled by the
//! host operator. A mutation validates and serializes the whole candidate
//! state first, then replaces the file atomically. A refusal or a failure
//! before the replacement leaves the existing file and memory unchanged; a
//! replacement already visible follows the rule above.
//!
//! Routing tokens are written to this file, because a registration retry after
//! a restart needs them. No error and no [`Debug`] output here contains a
//! token, and no error contains a file path. Protect the state directory like
//! any other credential store.

use super::{InstallationId, Provider, RoutingToken};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
    fs::{self, OpenOptions},
    io::{self, Read, Write},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
};

/// The one file this module reads and writes, inside the host state directory.
pub(crate) const FILE_NAME: &str = "mobile-push-enrollment.json";

/// The format this version writes and the only one it reads.
const VERSION: u32 = 1;

const DEFAULT_MAX_ENROLLMENTS: usize = 32;
const ENROLLMENT_LIMIT_ENV: &str = "OX_HOST_PUSH_MAX_ENROLLMENTS";

/// The most this module reads or writes. The default count of records with
/// maximum-length routing tokens stays under it.
pub(crate) const MAX_BYTES: usize = 256 * 1024;

/// A paired device id, validated before it is used as a map key or written.
///
/// The caller takes this from the device's existing paired record; it is
/// trusted, and this type only refuses a shape that cannot be stored safely.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct DeviceId(String);

impl DeviceId {
    /// Printable, non-space ASCII, 1 to 128 bytes.
    pub(crate) fn new(value: &str) -> Result<Self, Error> {
        let bytes = value.as_bytes();
        (matches!(bytes.len(), 1..=128) && bytes.iter().all(|b| (b'!'..=b'~').contains(b)))
            .then(|| Self(value.to_owned()))
            .ok_or(Error::InvalidDeviceId)
    }

    /// The trusted paired-device id, for status and control-flow decisions.
    /// Never put this value in a reply or a diagnostic.
    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for DeviceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("DeviceId(<opaque>)")
    }
}

/// What the caller should do after [`Store::enroll`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Enrollment {
    /// Send the pending registration. [`Store::pending_registration`] returns
    /// the installation id, provider, routing token and generation.
    Register,
    /// This provider and routing token are already confirmed. Nothing to send.
    Registered,
    /// The record is locally revoked and the relay has not confirmed the
    /// revocation. Do not register again until it does.
    RevocationPending,
}

/// The state a device's record is in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum State {
    /// A registration or rotation is waiting for the relay. No delivery.
    PendingRegistration,
    /// The relay confirmed the current provider and routing token.
    Active,
    /// The record was revoked locally; the relay has not confirmed it. No
    /// delivery, and no new enrollment yet.
    PendingRevocation,
}

/// A token-free summary for status and tests.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct View {
    installation_id: InstallationId,
    provider: Provider,
    state: State,
    generation: u64,
    pub(crate) approval_actions: bool,
}

impl View {
    /// The stable, opaque installation id the relay knows.
    pub(crate) fn installation_id(&self) -> &InstallationId {
        &self.installation_id
    }

    pub(crate) fn provider(&self) -> Provider {
        self.provider
    }

    pub(crate) fn state(&self) -> State {
        self.state
    }

    /// The newest operation generation for this device.
    pub(crate) fn generation(&self) -> u64 {
        self.generation
    }
}

/// A registration the caller must send.
#[derive(Clone)]
pub(crate) struct PendingRegistration {
    installation_id: InstallationId,
    provider: Provider,
    routing_token: RoutingToken,
    generation: u64,
    approval_actions: bool,
}

impl PendingRegistration {
    pub(crate) fn installation_id(&self) -> &InstallationId {
        &self.installation_id
    }

    pub(crate) fn provider(&self) -> Provider {
        self.provider
    }

    /// The routing token to send. Never log or format this value; it is a
    /// provider credential.
    pub(crate) fn routing_token(&self) -> &RoutingToken {
        &self.routing_token
    }

    /// The generation to pass to [`Store::confirm_registration`].
    pub(crate) fn generation(&self) -> u64 {
        self.generation
    }

    pub(crate) fn approval_actions(&self) -> bool {
        self.approval_actions
    }
}

impl fmt::Debug for PendingRegistration {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PendingRegistration")
            .field("installation_id", &self.installation_id)
            .field("provider", &self.provider)
            .field("routing_token", &self.routing_token)
            .field("generation", &self.generation)
            .finish()
    }
}

/// A revocation the caller must send.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PendingRevocation {
    installation_id: InstallationId,
    generation: u64,
}

impl PendingRevocation {
    pub(crate) fn installation_id(&self) -> &InstallationId {
        &self.installation_id
    }

    /// The generation to pass to [`Store::confirm_revocation`].
    pub(crate) fn generation(&self) -> u64 {
        self.generation
    }
}

/// An approved installation whose delivery is enabled: the relay confirmed
/// the current provider and routing token.
#[derive(Clone)]
pub(crate) struct Delivery {
    installation_id: InstallationId,
    provider: Provider,
    routing_token: RoutingToken,
    /// The durable host generation the relay confirmed. A rotation keeps the
    /// installation id and moves this forward.
    generation: u64,
    pub(crate) approval_actions: bool,
}

impl Delivery {
    pub(crate) fn installation_id(&self) -> &InstallationId {
        &self.installation_id
    }

    pub(crate) fn provider(&self) -> Provider {
        self.provider
    }

    /// The routing token to send. Never log or format this value.
    pub(crate) fn routing_token(&self) -> &RoutingToken {
        &self.routing_token
    }

    /// The confirmed operation generation for this binding.
    pub(crate) fn generation(&self) -> u64 {
        self.generation
    }
}

impl fmt::Debug for Delivery {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Delivery")
            .field("installation_id", &self.installation_id)
            .field("provider", &self.provider)
            .field("routing_token", &self.routing_token)
            .field("generation", &self.generation)
            .finish()
    }
}

/// A value this module refused, or a state file it could not use.
///
/// Every message is fixed text. None carries a routing token, a device id, a
/// file path or a parser diagnostic.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Error {
    /// The state directory is not owned by this user with no group or other
    /// permission bits, or it is a symlink.
    UnsafeDirectory,
    /// The state file is not a regular file owned by this user with no group
    /// or other permission bits, or opening it would follow a symlink.
    UnsafeFile,
    /// The state file exists but could not be read.
    Unreadable,
    /// The state file or the candidate state is larger than [`MAX_BYTES`].
    TooLarge,
    /// The JSON is not exactly this module's shape, or its records fail the
    /// state invariants.
    InvalidFile,
    /// The state file's version is not the one this build writes.
    UnsupportedVersion,
    /// The device id is not printable, non-space ASCII of 1 to 128 bytes.
    InvalidDeviceId,
    /// The device has no enrollment record.
    NotEnrolled,
    /// A registration or revocation was requested for a device whose state
    /// does not allow it.
    NotAllowed,
    /// A confirmation named an operation that is no longer current.
    Stale,
    /// The host's enrollment limit was reached by a new device.
    TooManyEnrollments,
    /// The operation generation would overflow.
    Exhausted,
    /// The operating system random source failed.
    NoRandom,
    /// The state file could not be written or replaced.
    Write,
    /// The candidate state was replaced but the directory entry was not
    /// synced. Delivery is closed until a later mutation re-persists the state
    /// or the store is reopened.
    Unsettled,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::UnsafeDirectory => {
                "the push enrollment state directory must be private to this user"
            }
            Self::UnsafeFile => "the push enrollment state must be an owner-only regular file",
            Self::Unreadable => "the push enrollment state could not be read",
            Self::TooLarge => "the push enrollment state is larger than its bound",
            Self::InvalidFile => "the push enrollment state is not valid",
            Self::UnsupportedVersion => "the push enrollment state has an unsupported version",
            Self::InvalidDeviceId => "the paired device id is not a safe printable identifier",
            Self::NotEnrolled => "the device has no push enrollment",
            Self::NotAllowed => "the push enrollment state does not allow this operation",
            Self::Stale => "the push enrollment confirmation is for an older operation",
            Self::TooManyEnrollments => {
                "the push enrollment limit is full; adjust OX_HOST_PUSH_MAX_ENROLLMENTS on the host"
            }
            Self::Exhausted => "the push enrollment generation is exhausted",
            Self::NoRandom => "the operating system random source is unavailable",
            Self::Write => "the push enrollment state could not be written",
            Self::Unsettled => {
                "the push enrollment state was replaced but not synced; retry or reopen"
            }
        })
    }
}

impl std::error::Error for Error {}

/// The durable enrollment registry for one host state directory.
pub(crate) struct Store {
    path: PathBuf,
    records: BTreeMap<DeviceId, Record>,
    enrollment_limit: usize,
    /// A replacement is visible but not known to be durable. Delivery stays
    /// closed until [`Store::settle`] succeeds or the store is reopened.
    unsettled: bool,
}

impl Store {
    /// Read the registry. A missing directory or file is an empty registry and
    /// writes nothing; a file that exists but cannot be used is refused.
    pub(crate) fn open(state_dir: &Path) -> Result<Self, Error> {
        let enrollment_limit = std::env::var(ENROLLMENT_LIMIT_ENV)
            .ok()
            .and_then(|value| value.parse().ok())
            .unwrap_or(DEFAULT_MAX_ENROLLMENTS);
        Self::open_with_limit(state_dir, enrollment_limit)
    }

    fn open_with_limit(state_dir: &Path, enrollment_limit: usize) -> Result<Self, Error> {
        let path = state_dir.join(FILE_NAME);
        let records = match read(&path)? {
            Some(bytes) => parse(&bytes)?,
            None => BTreeMap::new(),
        };
        Ok(Self {
            path,
            records,
            enrollment_limit,
            unsettled: false,
        })
    }

    /// Ask to register or rotate one device's provider and routing token.
    ///
    /// The first call generates the installation id. A repeated call with the
    /// provider and token already stored as pending returns the same operation
    /// without writing. A different provider or token while a registration is
    /// pending, or while the record is active, starts a newer generation and
    /// disables delivery until it is confirmed.
    pub(crate) fn enroll(
        &mut self,
        device: &DeviceId,
        provider: Provider,
        routing_token: &RoutingToken,
    ) -> Result<Enrollment, Error> {
        self.enroll_with_approval_actions(device, provider, routing_token, false)
    }

    pub(crate) fn enroll_with_approval_actions(
        &mut self,
        device: &DeviceId,
        provider: Provider,
        routing_token: &RoutingToken,
        approval_actions: bool,
    ) -> Result<Enrollment, Error> {
        if approval_actions && provider != Provider::Fcm {
            return Err(Error::NotAllowed);
        }
        self.settle()?;
        let mut records = self.records.clone();
        let Some(record) = records.get(device).cloned() else {
            if self.enrollment_limit != 0 && records.len() >= self.enrollment_limit {
                return Err(Error::TooManyEnrollments);
            }
            records.insert(
                device.clone(),
                Record {
                    installation_id: new_installation_id()?,
                    provider,
                    routing_token: Some(routing_token.clone()),
                    generation: 1,
                    pending: Some(Pending {
                        operation: Operation::Register,
                        generation: 1,
                    }),
                    revoked: false,
                    approval_actions,
                },
            );
            self.commit(records)?;
            return Ok(Enrollment::Register);
        };

        if record.revoked {
            return Ok(Enrollment::RevocationPending);
        }

        if record.provider == provider
            && record.routing_token.as_ref() == Some(routing_token)
            && record.approval_actions == approval_actions
        {
            return Ok(if record.pending.is_some() {
                Enrollment::Register
            } else {
                Enrollment::Registered
            });
        }
        if approval_actions && !crate::approval_ref::is_ref(&record.installation_id.0) {
            return Err(Error::NotAllowed);
        }

        let generation = next_generation(record.generation)?;
        records.insert(
            device.clone(),
            Record {
                installation_id: record.installation_id,
                provider,
                routing_token: Some(routing_token.clone()),
                generation,
                pending: Some(Pending {
                    operation: Operation::Register,
                    generation,
                }),
                revoked: false,
                approval_actions,
            },
        );
        self.commit(records)?;
        Ok(Enrollment::Register)
    }

    /// Change the action mode of an existing FCM binding without accepting a
    /// new routing token from the phone.
    pub(crate) fn set_fcm_approval_actions(
        &mut self,
        device: &DeviceId,
        enabled: bool,
    ) -> Result<Enrollment, Error> {
        self.settle()?;
        let record = self.records.get(device).ok_or(Error::NotEnrolled)?;
        if record.provider != Provider::Fcm || record.revoked {
            return Err(Error::NotAllowed);
        }
        let token = record.routing_token.clone().ok_or(Error::NotAllowed)?;
        self.enroll_with_approval_actions(device, Provider::Fcm, &token, enabled)
    }

    /// Record the relay's confirmation of the pending registration.
    ///
    /// `installation_id` and `generation` are the ones
    /// [`Self::pending_registration`] returned. Either one failing to match is
    /// [`Error::Stale`] and changes nothing, so a late answer for an earlier
    /// installation on the same device cannot settle this one. Confirming an
    /// already-confirmed operation is a no-op.
    pub(crate) fn confirm_registration(
        &mut self,
        device: &DeviceId,
        installation_id: &InstallationId,
        generation: u64,
    ) -> Result<(), Error> {
        self.settle()?;
        let mut records = self.records.clone();
        let record = records.get_mut(device).ok_or(Error::NotEnrolled)?;
        if record.installation_id != *installation_id || record.generation != generation {
            return Err(Error::Stale);
        }
        match record.pending {
            Some(Pending {
                operation: Operation::Register,
                ..
            }) => {}
            None if !record.revoked => return Ok(()),
            _ => return Err(Error::Stale),
        }
        record.pending = None;
        self.commit(records)
    }

    /// Revoke one device locally.
    ///
    /// The record becomes ineligible before this returns: delivery stops and
    /// the routing token is removed from the file. The tombstone remains until
    /// [`Self::confirm_revocation`] records the relay's answer. Repeating the
    /// call while the revocation is pending returns the same operation.
    pub(crate) fn revoke(&mut self, device: &DeviceId) -> Result<PendingRevocation, Error> {
        self.settle()?;
        let mut records = self.records.clone();
        let record = records.get(device).ok_or(Error::NotEnrolled)?;
        if record.revoked {
            return Ok(PendingRevocation {
                installation_id: record.installation_id.clone(),
                generation: record.generation,
            });
        }
        let generation = next_generation(record.generation)?;
        let pending = PendingRevocation {
            installation_id: record.installation_id.clone(),
            generation,
        };
        records.insert(
            device.clone(),
            Record {
                installation_id: record.installation_id.clone(),
                provider: record.provider,
                routing_token: None,
                generation,
                pending: Some(Pending {
                    operation: Operation::Revoke,
                    generation,
                }),
                revoked: true,
                approval_actions: false,
            },
        );
        self.commit(records)?;
        Ok(pending)
    }

    /// Record the relay's confirmation of the pending revocation.
    ///
    /// `installation_id` and `generation` are the ones [`Self::revoke`] or
    /// [`Self::pending_revocation`] returned. Either one failing to match is
    /// [`Error::Stale`] and changes nothing. A match removes the tombstone and
    /// frees its slot; the next enrollment for this device gets a fresh
    /// installation id. With no record left, the confirmation is already
    /// settled and this returns `Ok`.
    pub(crate) fn confirm_revocation(
        &mut self,
        device: &DeviceId,
        installation_id: &InstallationId,
        generation: u64,
    ) -> Result<(), Error> {
        self.settle()?;
        let mut records = self.records.clone();
        let Some(record) = records.get(device) else {
            return Ok(());
        };
        if record.installation_id != *installation_id || record.generation != generation {
            return Err(Error::Stale);
        }
        if !matches!(
            record.pending,
            Some(Pending {
                operation: Operation::Revoke,
                ..
            })
        ) {
            return Err(Error::Stale);
        }
        records.remove(device);
        self.commit(records)
    }

    /// The registration to send, if one is pending. Survives a restart.
    pub(crate) fn pending_registration(&self, device: &DeviceId) -> Option<PendingRegistration> {
        let record = self.records.get(device)?;
        let pending = record.pending?;
        if pending.operation != Operation::Register || record.revoked {
            return None;
        }
        Some(PendingRegistration {
            installation_id: record.installation_id.clone(),
            provider: record.provider,
            routing_token: record.routing_token.clone()?,
            generation: pending.generation,
            approval_actions: record.approval_actions,
        })
    }

    /// The revocation to send, if one is pending. Survives a restart.
    pub(crate) fn pending_revocation(&self, device: &DeviceId) -> Option<PendingRevocation> {
        let record = self.records.get(device)?;
        let pending = record.pending?;
        (pending.operation == Operation::Revoke && record.revoked).then(|| PendingRevocation {
            installation_id: record.installation_id.clone(),
            generation: pending.generation,
        })
    }

    /// The approved installation delivery may use. `None` while a
    /// registration is pending, a revocation is pending or the record is
    /// revoked.
    pub(crate) fn delivery(&self, device: &DeviceId) -> Option<Delivery> {
        if self.unsettled {
            return None;
        }
        let record = self.records.get(device)?;
        if record.pending.is_some() || record.revoked {
            return None;
        }
        Some(Delivery {
            installation_id: record.installation_id.clone(),
            provider: record.provider,
            routing_token: record.routing_token.clone()?,
            generation: record.generation,
            approval_actions: record.approval_actions,
        })
    }

    /// A token-free summary, for status and tests.
    pub(crate) fn view(&self, device: &DeviceId) -> Option<View> {
        let record = self.records.get(device)?;
        Some(View {
            installation_id: record.installation_id.clone(),
            provider: record.provider,
            state: record.state(),
            generation: record.generation,
            approval_actions: record.approval_actions,
        })
    }

    /// Every device with a stored record, including active records and
    /// revocations still waiting for the relay. The caller reconciles these
    /// against the current pairing registry; a record whose device is gone is
    /// revoked here and cleared once the relay confirms. The result is
    /// token-free and bounded by [`MAX_ENROLLMENTS`].
    pub(crate) fn devices(&self) -> Vec<DeviceId> {
        self.records.keys().cloned().collect()
    }

    /// Write the candidate state, then make it current. A failure before the
    /// replacement leaves both the file and the in-memory records as they
    /// were. A replacement that was already published keeps the candidate in
    /// memory and closes delivery until the state is made durable again.
    fn commit(&mut self, records: BTreeMap<DeviceId, Record>) -> Result<(), Error> {
        let file = File {
            version: VERSION,
            enrollments: records
                .iter()
                .map(|(device, record)| (device.0.clone(), Stored::from(record)))
                .collect(),
        };
        let bytes = serde_json::to_vec(&file).map_err(|_| Error::Write)?;
        if bytes.len() > MAX_BYTES {
            return Err(Error::TooLarge);
        }
        match write(&self.path, &bytes)? {
            Written::Durable => {
                self.records = records;
                self.unsettled = false;
                Ok(())
            }
            Written::Unsynced => {
                self.records = records;
                self.unsettled = true;
                Err(Error::Unsettled)
            }
        }
    }

    /// Re-persist a state that was published without its directory sync. A
    /// successful write makes delivery eligible again; a failure keeps it
    /// closed.
    /// Re-persist a state that was published without its directory sync. A
    /// successful write makes delivery eligible again; a failure keeps it
    /// closed. The host lifecycle calls this before reading enrollment state
    /// or contacting the relay, so an uncertain replacement is never treated
    /// as durable.
    pub(crate) fn settle(&mut self) -> Result<(), Error> {
        if self.unsettled {
            self.commit(self.records.clone())?;
        }
        Ok(())
    }
}

impl fmt::Debug for Store {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Store")
            .field("path", &self.path)
            .field("enrollments", &self.records.len())
            .field("unsettled", &self.unsettled)
            .finish()
    }
}

#[derive(Clone)]
struct Record {
    installation_id: InstallationId,
    provider: Provider,
    routing_token: Option<RoutingToken>,
    generation: u64,
    pending: Option<Pending>,
    revoked: bool,
    approval_actions: bool,
}

impl Record {
    fn state(&self) -> State {
        match self.pending {
            Some(Pending {
                operation: Operation::Register,
                ..
            }) => State::PendingRegistration,
            Some(Pending {
                operation: Operation::Revoke,
                ..
            }) => State::PendingRevocation,
            None => State::Active,
        }
    }
}

impl fmt::Debug for Record {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Record")
            .field("installation_id", &self.installation_id)
            .field("provider", &self.provider)
            .field("routing_token", &self.routing_token)
            .field("generation", &self.generation)
            .field("pending", &self.pending)
            .field("revoked", &self.revoked)
            .finish()
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Pending {
    operation: Operation,
    generation: u64,
}

impl fmt::Debug for Pending {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Pending")
            .field("operation", &self.operation)
            .field("generation", &self.generation)
            .finish()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Operation {
    Register,
    Revoke,
}

/// The on-disk shape. Every routing token is read back through
/// [`RoutingToken::new`], so a file cannot introduce a value the relay client
/// would refuse.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    version: u32,
    #[serde(default)]
    enrollments: BTreeMap<String, Stored>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Stored {
    installation_id: String,
    provider: Provider,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    routing_token: Option<String>,
    generation: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pending: Option<Pending>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    revoked: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    approval_actions: bool,
}

impl From<&Record> for Stored {
    fn from(record: &Record) -> Self {
        Self {
            installation_id: record.installation_id.0.clone(),
            provider: record.provider,
            routing_token: record.routing_token.as_ref().map(|token| token.0.clone()),
            generation: record.generation,
            pending: record.pending,
            revoked: record.revoked,
            approval_actions: record.approval_actions,
        }
    }
}

impl Stored {
    fn into_record(self) -> Result<Record, Error> {
        let installation_id =
            InstallationId::new(&self.installation_id).map_err(|_| Error::InvalidFile)?;
        let routing_token = match self.routing_token {
            Some(value) => Some(RoutingToken::new(&value).map_err(|_| Error::InvalidFile)?),
            None => None,
        };
        if self.generation == 0
            || self.approval_actions
                && (self.revoked
                    || self.provider != Provider::Fcm
                    || !crate::approval_ref::is_ref(&installation_id.0))
        {
            return Err(Error::InvalidFile);
        }
        if let Some(pending) = self.pending {
            if pending.generation != self.generation {
                return Err(Error::InvalidFile);
            }
            match (pending.operation, self.revoked, routing_token.is_some()) {
                (Operation::Register, false, true) | (Operation::Revoke, true, false) => {}
                _ => return Err(Error::InvalidFile),
            }
        } else if self.revoked || routing_token.is_none() {
            // Without a pending operation the record is active: not revoked,
            // with a routing token. A local revocation always has a pending
            // revocation, and a confirmed one has already been removed.
            return Err(Error::InvalidFile);
        }
        Ok(Record {
            installation_id,
            provider: self.provider,
            routing_token,
            generation: self.generation,
            pending: self.pending,
            revoked: self.revoked,
            approval_actions: self.approval_actions,
        })
    }
}

fn parse(bytes: &[u8]) -> Result<BTreeMap<DeviceId, Record>, Error> {
    let file: File = serde_json::from_slice(bytes).map_err(|_| Error::InvalidFile)?;
    if file.version != VERSION {
        return Err(Error::UnsupportedVersion);
    }
    let mut records = BTreeMap::new();
    let mut installation_ids = BTreeSet::new();
    for (device, stored) in file.enrollments {
        let device = DeviceId::new(&device).map_err(|_| Error::InvalidFile)?;
        let record = stored.into_record()?;
        if !installation_ids.insert(record.installation_id.0.clone()) {
            return Err(Error::InvalidFile);
        }
        records.insert(device, record);
    }
    Ok(records)
}

/// Read the state file without following a symlink or blocking on a FIFO. A
/// missing entry is `Ok(None)`.
fn read(path: &Path) -> Result<Option<Vec<u8>>, Error> {
    let file = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) if error.raw_os_error() == Some(libc::ELOOP) => {
            return Err(Error::UnsafeFile);
        }
        Err(_) => return Err(Error::Unreadable),
    };
    let metadata = file.metadata().map_err(|_| Error::Unreadable)?;
    if !metadata.is_file()
        || metadata.uid() != unsafe { libc::geteuid() }
        || metadata.mode() & 0o077 != 0
    {
        return Err(Error::UnsafeFile);
    }
    if metadata.len() > MAX_BYTES as u64 {
        return Err(Error::TooLarge);
    }
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    file.take(MAX_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| Error::Unreadable)?;
    if bytes.len() > MAX_BYTES {
        return Err(Error::TooLarge);
    }
    Ok(Some(bytes))
}

/// Whether the replacement is known to be durable.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Written {
    Durable,
    /// The file was replaced, but its directory entry was not synced.
    Unsynced,
}

/// Replace the state file atomically with a private temporary file, then make
/// the directory entry durable.
///
/// The directory handle is opened before the replacement, so a failure after
/// [`tempfile::NamedTempFile::persist`] is known to follow a published
/// replacement rather than being a pre-rename failure.
fn write(path: &Path, bytes: &[u8]) -> Result<Written, Error> {
    let dir = path.parent().ok_or(Error::Write)?;
    private_dir(dir)?;
    let directory = fs::File::open(dir).map_err(|_| Error::Write)?;
    let mut file = tempfile::NamedTempFile::new_in(dir).map_err(|_| Error::Write)?;
    file.as_file()
        .set_permissions(fs::Permissions::from_mode(0o600))
        .map_err(|_| Error::Write)?;
    file.write_all(bytes).map_err(|_| Error::Write)?;
    file.flush().map_err(|_| Error::Write)?;
    file.as_file().sync_all().map_err(|_| Error::Write)?;
    file.persist(path).map_err(|_| Error::Write)?;
    #[cfg(test)]
    if UNSYNCED_ONCE.with(std::cell::Cell::take) || unsynced_for(path) {
        return Ok(Written::Unsynced);
    }
    // Directory descriptors are synced with fsync itself; `File::sync_all` is
    // specified for regular files and may use a stronger call on some systems.
    if unsafe { libc::fsync(std::os::fd::AsRawFd::as_raw_fd(&directory)) } == 0 {
        Ok(Written::Durable)
    } else {
        Ok(Written::Unsynced)
    }
}

/// The state directory must already be private. It is created with mode 0700
/// when absent, then checked the same way an existing one is.
fn private_dir(dir: &Path) -> Result<(), Error> {
    match fs::symlink_metadata(dir) {
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(dir)
                .map_err(|_| Error::Write)?;
        }
        Err(_) => return Err(Error::UnsafeDirectory),
    }
    let metadata = fs::symlink_metadata(dir).map_err(|_| Error::UnsafeDirectory)?;
    if !metadata.is_dir()
        || metadata.uid() != unsafe { libc::geteuid() }
        || metadata.mode() & 0o077 != 0
    {
        return Err(Error::UnsafeDirectory);
    }
    Ok(())
}

fn next_generation(generation: u64) -> Result<u64, Error> {
    generation.checked_add(1).ok_or(Error::Exhausted)
}

/// One random 32-byte installation id, generated once for a device's binding.
/// Base64url without padding is 43 printable characters.
fn new_installation_id() -> Result<InstallationId, Error> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|_| Error::NoRandom)?;
    InstallationId::new(&URL_SAFE_NO_PAD.encode(bytes)).map_err(|_| Error::NoRandom)
}

#[cfg(test)]
thread_local! {
    /// Make the next replacement visible but report its directory sync as
    /// failed, so the durability tests need no filesystem fault injection.
    static UNSYNCED_ONCE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(test)]
fn fail_directory_sync_once() {
    UNSYNCED_ONCE.with(|flag| flag.set(true));
}

#[cfg(test)]
static UNSYNCED_PATHS: std::sync::Mutex<Vec<PathBuf>> = std::sync::Mutex::new(Vec::new());

/// Make the next replacement of exactly `path` report its directory sync as
/// failed. The service runs file work on a blocking worker, where the
/// thread-local hook above cannot be set, so this variant names the file.
#[cfg(test)]
pub(crate) fn fail_directory_sync_for(path: &Path) {
    UNSYNCED_PATHS
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .push(path.to_path_buf());
}

#[cfg(test)]
fn unsynced_for(path: &Path) -> bool {
    let mut paths = UNSYNCED_PATHS
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    match paths.iter().position(|queued| queued == path) {
        Some(index) => {
            paths.remove(index);
            true
        }
        None => false,
    }
}

#[cfg(test)]
mod tests;
