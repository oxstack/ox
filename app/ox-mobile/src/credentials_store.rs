//! Private model for the phone's multi-host credentials store.
//!
//! One phone may pair with several hosts. This module owns the versioned
//! envelope, the pure operations on it, and the migration and update rules that
//! the platform layer drives through [`Storage`].
//!
//! A credential is kept in its serialized form so unknown fields survive a
//! read and a write, and [`Credential`] is the only source of its origin.
//!
//! A stored envelope is authoritative once it exists, even when empty, so a
//! legacy single-host record never brings back a removed host. While an
//! envelope is valid, nothing reads that legacy record except a best-effort
//! delete: an unreadable stale record must not block pairing or startup.
//! Migration deletes the record only after the envelope is durable; rolling
//! back to an older build therefore needs a fresh pairing, and the old key is
//! not kept as a duplicate. Credentials, extras and parser messages are
//! redacted from `Debug` and errors alike.
//!
//! A decode failure is reported as [`io::ErrorKind::InvalidData`], separately
//! from a temporary storage-access failure, so the UI can offer an explicit
//! [`reset`] only for data this build cannot read.
//!
//! A credential that decodes but whose saved software key or cookie cannot be
//! opened is a narrower case: [`discard_damaged_active`] removes that one
//! pairing on explicit request, after revalidating its identity under the
//! storage lock, and leaves every other record in place.

use crate::approval_routing::{PairingHint, TapHint};
use ox_host_web::client::{Credential, canonical_origin};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    error::Error as StdError,
    fmt, io,
};

/// The only envelope version this build writes and accepts.
pub(crate) const VERSION: u64 = 1;

/// Pairing references are the 16 random bytes the platform generates, written
/// as 32 lowercase hexadecimal digits.
const PAIRING_ID_LEN: usize = 32;

/// Fields this version does not know, kept so a later version's metadata is
/// not erased by a downgrade and re-save.
type Extras = BTreeMap<String, Value>;
const ROUTING_HINT: &str = "approval_routing_hint";
/// The host's display name, saved at pairing and refreshed on connect.
const HOST_NAME: &str = "host_name";

#[derive(Clone, Serialize, Deserialize)]
struct RoutingBinding {
    identity: String,
    hint: PairingHint,
}

/// One saved pairing as the host list shows it: the local reference that
/// selects it, the origin its credential holds and the host's name. No key,
/// token or other metadata leaves the envelope.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PairedHost {
    pub(crate) pairing: String,
    pub(crate) origin: String,
    /// The name the host last reported, if it has.
    pub(crate) name: Option<String>,
    /// A pairing made through Tailscale, which OX no longer uses. It cannot
    /// be opened; the list shows [`ox_host_web::LEGACY_TAILSCALE_HELP`] and
    /// offers to remove it.
    pub(crate) legacy: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Error {
    InvalidJson,
    Encode,
    UnknownVersion(u64),
    InvalidPairingId,
    InvalidOrigin,
    DuplicatePairing,
    DuplicateOrigin,
    MissingActive,
    UnknownActive,
    UnknownPairing,
    InvalidCredential,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidJson => f.write_str("paired-host storage is not valid JSON"),
            Self::Encode => f.write_str("could not encode paired-host storage"),
            Self::UnknownVersion(version) => write!(
                f,
                "paired-host storage version {version} is not supported by this build"
            ),
            Self::InvalidPairingId => f.write_str("invalid pairing reference"),
            Self::InvalidOrigin => f.write_str("invalid host origin"),
            Self::DuplicatePairing => f.write_str("duplicate pairing reference"),
            Self::DuplicateOrigin => f.write_str("duplicate host origin"),
            Self::MissingActive => f.write_str("paired-host storage has no active pairing"),
            Self::UnknownActive => f.write_str("active pairing is not in the envelope"),
            Self::UnknownPairing => f.write_str("pairing is not in the envelope"),
            Self::InvalidCredential => f.write_str("invalid device credential"),
        }
    }
}

impl StdError for Error {}

/// The stored form. `version`, `active` and `hosts` are the model's; every
/// other key is preserved in `extras`.
#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Envelope {
    version: u64,
    #[serde(default)]
    active: Option<String>,
    hosts: Vec<Entry>,
    #[serde(default, flatten)]
    extras: Extras,
    /// Pairings made through Tailscale, which OX no longer uses. They are set
    /// aside when the envelope is read, so every other host keeps working and
    /// none of them can become active. They are written back unchanged until
    /// the user removes them.
    #[serde(skip)]
    legacy_tailscale: Vec<Entry>,
}

/// One pairing. Its origin is read from `credential`; keeping a second copy
/// would let the two disagree.
#[derive(Clone, Serialize, Deserialize)]
struct Entry {
    pairing: String,
    credential: Value,
    #[serde(default, flatten)]
    extras: Extras,
}

impl Entry {
    fn credential_identity(&self) -> Option<String> {
        serde_json::from_value::<Credential>(self.credential.clone())
            .ok()
            .map(|credential| credential.identity())
    }

    fn host_name(&self) -> Option<String> {
        self.extras
            .get(HOST_NAME)
            .and_then(Value::as_str)
            .map(str::to_owned)
    }

    /// Record the host's name. Returns whether it changed.
    fn set_host_name(&mut self, name: Option<&str>) -> bool {
        let Some(name) = name.map(str::trim).filter(|name| valid_host_name(name)) else {
            return false;
        };
        if self.host_name().as_deref() == Some(name) {
            return false;
        }
        self.extras.insert(HOST_NAME.into(), Value::from(name));
        true
    }

    fn routing_binding(&self) -> Option<RoutingBinding> {
        self.extras
            .get(ROUTING_HINT)
            .and_then(|value| serde_json::from_value::<RoutingBinding>(value.clone()).ok())
    }
}

impl fmt::Debug for Envelope {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Envelope")
            .field("version", &self.version)
            .field("active", &self.active)
            .field("host_count", &self.hosts.len())
            .field("extras", &"<redacted>")
            .finish()
    }
}

impl Envelope {
    pub(crate) fn empty() -> Self {
        Self {
            version: VERSION,
            active: None,
            hosts: Vec::new(),
            extras: Extras::new(),
            legacy_tailscale: Vec::new(),
        }
    }

    /// Read a stored envelope and enforce every invariant before it is used.
    pub(crate) fn decode(bytes: &[u8]) -> Result<Self, Error> {
        let mut envelope: Self = serde_json::from_slice(bytes).map_err(|_| Error::InvalidJson)?;
        envelope.set_aside_tailscale();
        envelope.validate()?;
        Ok(envelope)
    }

    /// Move pairings whose credential names an HTTPS (Tailscale) origin out of
    /// the host list. The active choice falls to the first remaining host.
    fn set_aside_tailscale(&mut self) {
        let mut kept = Vec::with_capacity(self.hosts.len());
        for entry in std::mem::take(&mut self.hosts) {
            if legacy_origin(&entry.credential).is_some() {
                self.legacy_tailscale.push(entry);
            } else {
                kept.push(entry);
            }
        }
        self.hosts = kept;
        if self
            .active
            .as_ref()
            .is_some_and(|active| !self.hosts.iter().any(|entry| &entry.pairing == active))
            && !self.legacy_tailscale.is_empty()
        {
            self.active = self.hosts.first().map(|entry| entry.pairing.clone());
        }
    }

    /// Validate, then serialize. Extras and the serialized credentials are
    /// emitted unchanged, and pairings set aside as Tailscale ones are kept
    /// after the others.
    pub(crate) fn encode(&self) -> Result<Vec<u8>, Error> {
        self.validate()?;
        if self.legacy_tailscale.is_empty() {
            return serde_json::to_vec(self).map_err(|_| Error::Encode);
        }
        let mut stored = self.clone();
        stored.hosts.append(&mut stored.legacy_tailscale);
        serde_json::to_vec(&stored).map_err(|_| Error::Encode)
    }

    fn validate(&self) -> Result<(), Error> {
        if self.version != VERSION {
            return Err(Error::UnknownVersion(self.version));
        }
        let mut pairings = BTreeSet::new();
        let mut origins = BTreeSet::new();
        for entry in &self.hosts {
            check_pairing(&entry.pairing)?;
            let origin = credential_origin(&entry.credential)?;
            if !pairings.insert(entry.pairing.as_str()) {
                return Err(Error::DuplicatePairing);
            }
            if !origins.insert(origin) {
                return Err(Error::DuplicateOrigin);
            }
        }
        match &self.active {
            None if self.hosts.is_empty() => Ok(()),
            None => Err(Error::MissingActive),
            Some(active) if self.hosts.iter().any(|entry| &entry.pairing == active) => Ok(()),
            Some(_) => Err(Error::UnknownActive),
        }
    }

    pub(crate) fn active_pairing(&self) -> Option<&str> {
        self.active.as_deref()
    }

    pub(crate) fn credential(&self, pairing: &str) -> Option<&Value> {
        self.hosts
            .iter()
            .find(|entry| entry.pairing == pairing)
            .map(|entry| &entry.credential)
    }

    fn accepts_approval_tap(&self, pairing: &str, identity: &str, hint: &TapHint) -> bool {
        let is_current = |entry: &Entry| {
            entry.pairing == pairing && entry.credential_identity().as_deref() == Some(identity)
        };
        match hint {
            // The registry count includes saved entries whose platform key can no longer load.
            TapHint::Legacy => self.hosts.len() == 1 && is_current(&self.hosts[0]),
            TapHint::Routed(hint) => self
                .approval_pairing(hint)
                .is_some_and(|(selected, bound)| selected == pairing && bound == identity),
            TapHint::Malformed => false,
        }
    }

    fn approval_pairing(&self, hint: &PairingHint) -> Option<(&str, String)> {
        let mut matching = self.hosts.iter().filter_map(|entry| {
            let binding = entry.routing_binding()?;
            (binding.hint == *hint).then_some((entry, binding.identity))
        });
        let (entry, identity) = matching.next()?;
        if matching.next().is_some() || entry.credential_identity().as_deref() != Some(&identity) {
            return None;
        }
        Some((&entry.pairing, identity))
    }

    /// The host list: each local pairing reference with the canonical origin
    /// its credential holds and the host's saved name, then the pairings made
    /// through Tailscale. Decoding has already validated the usable ones.
    pub(crate) fn paired_hosts(&self) -> Result<Vec<PairedHost>, Error> {
        let mut rows = self
            .hosts
            .iter()
            .map(|entry| {
                Ok(PairedHost {
                    pairing: entry.pairing.clone(),
                    origin: credential_origin(&entry.credential)?,
                    name: entry.host_name(),
                    legacy: false,
                })
            })
            .collect::<Result<Vec<_>, Error>>()?;
        rows.extend(self.legacy_tailscale.iter().filter_map(|entry| {
            Some(PairedHost {
                pairing: entry.pairing.clone(),
                origin: legacy_origin(&entry.credential)?,
                name: entry.host_name(),
                legacy: true,
            })
        }));
        Ok(rows)
    }

    /// Save the name the host reports for the pairing whose credential has
    /// `identity`. Returns whether anything changed.
    pub(crate) fn rename(&mut self, identity: &str, name: &str) -> bool {
        self.hosts
            .iter_mut()
            .find(|entry| entry.credential_identity().as_deref() == Some(identity))
            .is_some_and(|entry| entry.set_host_name(Some(name)))
    }

    /// Add a pairing. Its origin comes from the credential; the first pairing
    /// becomes active and later ones leave the user's choice alone.
    pub(crate) fn insert(&mut self, pairing: &str, credential: Value) -> Result<(), Error> {
        check_pairing(pairing)?;
        let origin = credential_origin(&credential)?;
        if self.hosts.iter().any(|entry| entry.pairing == pairing) {
            return Err(Error::DuplicatePairing);
        }
        if self.hosts.iter().any(|entry| {
            credential_origin(&entry.credential).is_ok_and(|existing| existing == origin)
        }) {
            return Err(Error::DuplicateOrigin);
        }
        self.hosts.push(Entry {
            pairing: pairing.to_owned(),
            credential,
            extras: Extras::new(),
        });
        if self.active.is_none() {
            self.active = Some(pairing.to_owned());
        }
        Ok(())
    }

    pub(crate) fn activate(&mut self, pairing: &str) -> Result<(), Error> {
        if !self.hosts.iter().any(|entry| entry.pairing == pairing) {
            return Err(Error::UnknownPairing);
        }
        self.active = Some(pairing.to_owned());
        Ok(())
    }

    /// Remove a pairing and return its credential, so the caller can discard
    /// the key. Removing the active pairing selects the next entry in list
    /// order, or the previous one when it was last; removing the last host
    /// leaves the envelope empty and inactive.
    pub(crate) fn remove(&mut self, pairing: &str) -> Result<Value, Error> {
        if let Some(index) = self
            .legacy_tailscale
            .iter()
            .position(|entry| entry.pairing == pairing)
        {
            return Ok(self.legacy_tailscale.remove(index).credential);
        }
        let index = self
            .hosts
            .iter()
            .position(|entry| entry.pairing == pairing)
            .ok_or(Error::UnknownPairing)?;
        let removed = self.hosts.remove(index);
        if self.active.as_deref() == Some(pairing) {
            self.active = self
                .hosts
                .get(index)
                .or_else(|| self.hosts.last())
                .map(|entry| entry.pairing.clone());
        }
        Ok(removed.credential)
    }

    /// Store a freshly paired credential and make it active. Pairing the same
    /// host again replaces its credential in place, because the host issued a
    /// new device key and a second entry for one origin is invalid. `name` is
    /// the host's name from the pairing reply, when it sent one.
    pub(crate) fn save_pairing(
        &mut self,
        pairing: &str,
        credential: Value,
        name: Option<&str>,
    ) -> Result<(), Error> {
        check_pairing(pairing)?;
        let origin = credential_origin(&credential)?;
        if let Some(entry) = self.hosts.iter_mut().find(|entry| entry.pairing == pairing) {
            entry.credential = credential;
            entry.extras.remove(ROUTING_HINT);
            entry.set_host_name(name);
            return self.activate(pairing);
        }
        if let Some(entry) = self.hosts.iter_mut().find(|entry| {
            credential_origin(&entry.credential).is_ok_and(|existing| existing == origin)
        }) {
            entry.credential = credential;
            entry.extras.remove(ROUTING_HINT);
            entry.set_host_name(name);
            let pairing = entry.pairing.clone();
            return self.activate(&pairing);
        }
        self.insert(pairing, credential)?;
        if let Some(entry) = self.hosts.last_mut() {
            entry.set_host_name(name);
        }
        self.activate(pairing)
    }
}

/// What a startup migration decided. `write` is true when the legacy record
/// must be folded in; the caller persists `envelope` and then removes the
/// record best-effort. `Debug` comes from the envelope, which redacts
/// credentials and extras.
#[derive(Debug)]
pub(crate) struct Migration {
    pub(crate) envelope: Envelope,
    pub(crate) write: bool,
}

/// Fold the single-host record of an older build into an empty envelope.
///
/// This only runs when no envelope is stored: a stored envelope wins even when
/// empty, because importing the legacy record again would resurrect a removed
/// host. Deletion is local; it revokes nothing on the host.
pub(crate) fn migrate(legacy: Option<&[u8]>, pairing: &str) -> Result<Migration, Error> {
    let mut envelope = Envelope::empty();
    let Some(bytes) = legacy else {
        return Ok(Migration {
            envelope,
            write: false,
        });
    };
    let credential: Value = serde_json::from_slice(bytes).map_err(|_| Error::InvalidJson)?;
    // A single-host record from a Tailscale pairing is kept aside, never
    // active, so the host list can show the helper and remove it.
    if legacy_origin(&credential).is_some() {
        check_pairing(pairing)?;
        envelope.legacy_tailscale.push(Entry {
            pairing: pairing.to_owned(),
            credential,
            extras: Extras::new(),
        });
        return Ok(Migration {
            envelope,
            write: true,
        });
    }
    envelope.insert(pairing, credential)?;
    Ok(Migration {
        envelope,
        write: true,
    })
}

/// How much a successful [`Storage::write`] proved about the new record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Committed {
    /// The record is replaced and its directory entry is durable.
    Durable,
    /// The record is replaced and visible now, but the platform could not
    /// confirm the directory entry (a rename whose directory sync failed). The
    /// write succeeded for this session and must not be reported as a failure;
    /// the older legacy record is kept until a later write is durable.
    Visible,
}

/// The whole-record storage a platform supplies. Reads return the record's
/// bytes; a write must replace the record atomically, because a half-written
/// envelope would be authoritative on the next start.
pub(crate) trait Storage {
    fn envelope(&mut self) -> io::Result<Option<Vec<u8>>>;
    fn legacy(&mut self) -> io::Result<Option<Vec<u8>>>;
    fn write(&mut self, bytes: &[u8]) -> io::Result<Committed>;
    fn delete_legacy(&mut self) -> io::Result<()>;
}

/// A decode failure is unreadable stored data, not a temporary access problem.
/// Access failures from [`Storage`] keep their own `io::ErrorKind`.
fn unreadable(error: Error) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, error)
}

/// Retry removing the legacy record, but never let it block a valid envelope.
///
/// The legacy record is authoritative only when no envelope exists, so an
/// access failure here merely means the stale record may need another attempt.
fn retry_legacy_delete(storage: &mut impl Storage) {
    match storage.legacy() {
        Ok(None) => {}
        Ok(Some(_)) | Err(_) => {
            let _ = storage.delete_legacy();
        }
    }
}

/// Startup: fold in a legacy single-host record, then return the active
/// pairing reference and its credential.
///
/// A stored envelope is authoritative on its own: it is decoded before the
/// legacy record is consulted, and an unreadable legacy record cannot fail the
/// load. Deleting that stale record is retried best-effort. A stored envelope
/// that does not parse is reported as [`io::ErrorKind::InvalidData`] before
/// anything is written, so corrupt data is never overwritten. Without an
/// envelope, a failed write leaves the legacy record in place for the next
/// start.
pub(crate) fn load(
    storage: &mut impl Storage,
    pairing: &str,
) -> io::Result<Option<(String, Value)>> {
    if let Some(bytes) = storage.envelope()? {
        let envelope = Envelope::decode(&bytes).map_err(unreadable)?;
        retry_legacy_delete(storage);
        return Ok(active_entry(&envelope));
    }
    let legacy = storage.legacy()?;
    let migration = migrate(legacy.as_deref(), pairing).map_err(unreadable)?;
    if migration.write {
        let bytes = migration.envelope.encode().map_err(io::Error::other)?;
        if storage.write(&bytes)? == Committed::Durable {
            let _ = storage.delete_legacy();
        }
    }
    Ok(active_entry(&migration.envelope))
}

fn active_entry(envelope: &Envelope) -> Option<(String, Value)> {
    let pairing = envelope.active_pairing()?.to_owned();
    let credential = envelope.credential(&pairing)?.clone();
    Some((pairing, credential))
}

/// Decode the stored envelope, or start from an empty one when nothing has
/// been stored yet. Nothing is written; the caller decides.
fn stored_envelope(storage: &mut impl Storage) -> io::Result<Envelope> {
    match storage.envelope()? {
        Some(bytes) => Envelope::decode(&bytes).map_err(unreadable),
        None => Ok(Envelope::empty()),
    }
}

/// The saved host list. Each entry is the local pairing reference with the
/// canonical origin its credential holds; key material never leaves the
/// envelope. This reads only the phone's storage and contacts no host. Startup
/// [`load`] folds in a legacy record first, so a list after startup is
/// complete; before that a lone legacy record is not shown.
pub(crate) fn hosts(storage: &mut impl Storage) -> io::Result<Vec<PairedHost>> {
    stored_envelope(storage)?
        .paired_hosts()
        .map_err(io::Error::other)
}

/// Save the name a host reported on connect for the pairing whose credential
/// has `identity`, so a rename on the host reaches the host list. Nothing is
/// written when the name is unchanged.
pub(crate) fn rename(storage: &mut impl Storage, identity: &str, name: &str) -> io::Result<()> {
    let Some(bytes) = storage.envelope()? else {
        return Ok(());
    };
    let mut envelope = Envelope::decode(&bytes).map_err(unreadable)?;
    if envelope.rename(identity, name) {
        let bytes = envelope.encode().map_err(io::Error::other)?;
        storage.write(&bytes)?;
    }
    Ok(())
}

/// Remove a pairing made through Tailscale and return its credential, so the
/// caller can discard its key. Like [`remove`], it is reported only after a
/// durable write. An absent pairing returns `None`.
pub(crate) fn remove_tailscale(
    storage: &mut impl Storage,
    pairing: &str,
) -> io::Result<Option<Value>> {
    let Some(stored) = storage.envelope()? else {
        return Ok(None);
    };
    let mut envelope = Envelope::decode(&stored).map_err(unreadable)?;
    if !envelope
        .legacy_tailscale
        .iter()
        .any(|entry| entry.pairing == pairing)
    {
        return Ok(None);
    }
    let credential = envelope.remove(pairing).map_err(io::Error::other)?;
    persist(storage, &envelope)?;
    Ok(Some(credential))
}

/// The credential saved under one local pairing reference, used to open that
/// host. The caller builds the client before making the pairing active.
pub(crate) fn credential(storage: &mut impl Storage, pairing: &str) -> io::Result<Option<Value>> {
    Ok(stored_envelope(storage)?.credential(pairing).cloned())
}

pub(crate) fn accepts_approval_tap(
    storage: &mut impl Storage,
    pairing: &str,
    identity: &str,
    hint: &TapHint,
) -> io::Result<bool> {
    Ok(stored_envelope(storage)?.accepts_approval_tap(pairing, identity, hint))
}

#[cfg(any(
    target_os = "ios",
    all(target_os = "android", feature = "android-fcm"),
    test
))]
pub(crate) fn approval_pairing(
    storage: &mut impl Storage,
    hint: &PairingHint,
) -> io::Result<Option<(String, String)>> {
    Ok(stored_envelope(storage)?
        .approval_pairing(hint)
        .map(|(pairing, identity)| (pairing.into(), identity)))
}

/// The hint this host's alerts carry, if the pairing still has `identity`.
#[cfg(any(target_os = "ios", test))]
pub(crate) fn routing_hint(
    storage: &mut impl Storage,
    pairing: &str,
    identity: &str,
) -> io::Result<Option<PairingHint>> {
    Ok(stored_envelope(storage)?
        .hosts
        .iter()
        .find(|entry| {
            entry.pairing == pairing && entry.credential_identity().as_deref() == Some(identity)
        })
        .and_then(Entry::routing_binding)
        .filter(|binding| binding.identity == identity)
        .map(|binding| binding.hint))
}

pub(crate) fn save_routing_hint(
    storage: &mut impl Storage,
    pairing: &str,
    identity: &str,
    hint: Option<PairingHint>,
) -> io::Result<()> {
    let mut envelope = stored_envelope(storage)?;
    let Some(entry) = envelope.hosts.iter_mut().find(|entry| {
        entry.pairing == pairing && entry.credential_identity().as_deref() == Some(identity)
    }) else {
        return Ok(());
    };
    let value = hint
        .map(|hint| {
            serde_json::to_value(RoutingBinding {
                identity: identity.into(),
                hint,
            })
        })
        .transpose()
        .map_err(|_| io::Error::other(Error::Encode))?;
    if entry.extras.get(ROUTING_HINT) == value.as_ref() {
        return Ok(());
    }
    if let Some(value) = value {
        entry.extras.insert(ROUTING_HINT.into(), value);
    } else {
        entry.extras.remove(ROUTING_HINT);
    }
    let bytes = envelope.encode().map_err(io::Error::other)?;
    storage.write(&bytes)?;
    Ok(())
}

/// Persist a freshly paired credential and make it active. Returns the pairing
/// reference that is now active; re-pairing the same origin reuses its entry
/// and therefore keeps the reference the host list already displays.
///
/// The existing envelope is decoded before anything is written, so an
/// unreadable envelope is reported and left untouched. A stale legacy record
/// is deleted only after a durable write; a write that is merely visible is
/// still a success, so a post-rename fsync failure does not make the caller
/// revoke the key it just stored.
pub(crate) fn save(
    storage: &mut impl Storage,
    pairing: &str,
    credential: Value,
    name: Option<&str>,
) -> io::Result<String> {
    let mut envelope = stored_envelope(storage)?;
    envelope
        .save_pairing(pairing, credential, name)
        .map_err(io::Error::other)?;
    let active = envelope
        .active_pairing()
        .map(str::to_owned)
        .ok_or_else(|| io::Error::other(Error::MissingActive))?;
    let bytes = envelope.encode().map_err(io::Error::other)?;
    if storage.write(&bytes)? == Committed::Durable {
        retry_legacy_delete(storage);
    }
    Ok(active)
}

/// Make an existing pairing the one the phone opens next. The envelope is
/// decoded before anything is written, so unreadable data is left untouched,
/// and a pairing that is not saved is refused rather than recorded.
pub(crate) fn activate(storage: &mut impl Storage, pairing: &str) -> io::Result<()> {
    let mut envelope = stored_envelope(storage)?;
    envelope.activate(pairing).map_err(io::Error::other)?;
    let bytes = envelope.encode().map_err(io::Error::other)?;
    if storage.write(&bytes)? == Committed::Durable {
        retry_legacy_delete(storage);
    }
    Ok(())
}

/// Remove one pairing and keep every other saved host. Returns the pairing that
/// is now active, or `None` when no host remains. The envelope stays in place,
/// empty, so a legacy record cannot bring a removed host back on the next
/// start.
///
/// A pairing that is already absent from a stored envelope is a retry, not an
/// error: the earlier removal may have written its envelope only visibly or
/// failed to unlink the legacy record. Rewriting that same envelope durably and
/// cleaning up again finishes the removal without touching another host. With
/// no stored envelope there is nothing to retry, so neither an envelope nor the
/// legacy record is created or removed.
///
/// The removal is reported only after a durable write, so the phone never says
/// a host is gone while it would return on the next start.
pub(crate) fn remove(storage: &mut impl Storage, pairing: &str) -> io::Result<Option<String>> {
    let Some(stored) = storage.envelope()? else {
        return Err(io::Error::other(Error::UnknownPairing));
    };
    let mut envelope = Envelope::decode(&stored).map_err(unreadable)?;
    match envelope.remove(pairing) {
        Ok(_) => {}
        // Already gone: only a syntactically valid reference can be the retry
        // of a removal this build started.
        Err(Error::UnknownPairing) => check_pairing(pairing).map_err(io::Error::other)?,
        Err(error) => return Err(io::Error::other(error)),
    }
    let next = envelope.active_pairing().map(str::to_owned);
    finish_removal(storage, &envelope)?;
    Ok(next)
}

/// Explicitly discard stored data this build cannot read.
///
/// Callers hold the storage lock, so this revalidates the same bytes the
/// failed load saw: a valid envelope is preserved and nothing is written, and
/// a temporary access failure is reported rather than treated as corruption.
/// Otherwise an empty authoritative envelope becomes durable before removing
/// the legacy record. The Pair screen calls this only on explicit request.
/// Returns whether unreadable data was reset.
pub(crate) fn reset(storage: &mut impl Storage) -> io::Result<bool> {
    match storage.envelope()? {
        Some(bytes) => {
            if let Ok(envelope) = Envelope::decode(&bytes) {
                if envelope.active_pairing().is_none() {
                    // Retry cleanup if an earlier reset left a valid empty
                    // envelope with a legacy record still present.
                    remove_legacy(storage)?;
                }
                return Ok(false);
            }
        }
        None => {
            let Some(legacy) = storage.legacy()? else {
                return Ok(false);
            };
            // A readable legacy record would migrate on the next load; it is
            // not unreadable stored data and must not be discarded here.
            if migrate(Some(&legacy), RESET_PAIRING).is_ok() {
                return Ok(false);
            }
        }
    }
    finish_removal(storage, &Envelope::empty())?;
    Ok(true)
}

/// Remove the active pairing when its saved credential cannot be opened for a
/// deterministic local reason.
///
/// Callers hold the storage lock. The envelope is re-read and decoded here, so
/// a record that changed since startup is preserved unless `pairing` still
/// names the active credential with `identity` and a local defect. If the
/// pairing is already absent, a previous attempt may have made the removal
/// visible before the directory was synced. Rewrite the current envelope
/// durably in either case, then clean up a stale legacy record best-effort.
/// Unreadable bytes are left for [`reset`]. Returns whether the removal is
/// confirmed.
pub(crate) fn discard_damaged_active(
    storage: &mut impl Storage,
    pairing: &str,
    identity: &str,
) -> io::Result<bool> {
    let Some(bytes) = storage.envelope()? else {
        return Ok(false);
    };
    let Ok(mut envelope) = Envelope::decode(&bytes) else {
        return Ok(false);
    };
    check_pairing(pairing).map_err(io::Error::other)?;
    if let Some(value) = envelope.credential(pairing) {
        if envelope.active_pairing() != Some(pairing) {
            return Ok(false);
        }
        let Ok(credential) = serde_json::from_value::<Credential>(value.clone()) else {
            return Ok(false);
        };
        if credential.identity() != identity || credential.local_corruption().is_none() {
            return Ok(false);
        }
        envelope.remove(pairing).map_err(io::Error::other)?;
    }
    persist(storage, &envelope)?;
    // An envelope exists, so a legacy record is stale and never authoritative.
    retry_legacy_delete(storage);
    Ok(true)
}

fn persist(storage: &mut impl Storage, envelope: &Envelope) -> io::Result<()> {
    let bytes = envelope.encode().map_err(io::Error::other)?;
    if storage.write(&bytes)? != Committed::Durable {
        return Err(io::Error::other(
            "Could not confirm the pairing removal on this phone. Try again.",
        ));
    }
    Ok(())
}

fn finish_removal(storage: &mut impl Storage, empty: &Envelope) -> io::Result<()> {
    persist(storage, empty)?;
    remove_legacy(storage)
}

fn remove_legacy(storage: &mut impl Storage) -> io::Result<()> {
    storage
        .delete_legacy()
        .map_err(|_| io::Error::other("Could not remove the previous pairing data. Try again."))
}

/// A syntactically valid pairing reference used only to revalidate a legacy
/// record with the same rules startup migration applies.
const RESET_PAIRING: &str = "00000000000000000000000000000000";

fn check_pairing(pairing: &str) -> Result<(), Error> {
    let valid = pairing.len() == PAIRING_ID_LEN
        && pairing
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'));
    if valid {
        Ok(())
    } else {
        Err(Error::InvalidPairingId)
    }
}

/// The origin of a credential made through Tailscale: an `https://` one.
fn legacy_origin(value: &Value) -> Option<String> {
    serde_json::from_value::<Credential>(value.clone())
        .ok()
        .map(|credential| credential.origin().to_owned())
        .filter(|origin| ox_host_web::is_legacy_tailscale(origin))
}

/// A host name worth showing: not blank and short enough for one line.
fn valid_host_name(name: &str) -> bool {
    !name.is_empty() && name.chars().count() <= 128 && !name.chars().any(char::is_control)
}

/// Validate a credential with the format's own deserializer and require its
/// origin to be the canonical host key address the repository accepts.
fn credential_origin(value: &Value) -> Result<String, Error> {
    let credential: Credential =
        serde_json::from_value(value.clone()).map_err(|_| Error::InvalidCredential)?;
    let origin = credential.origin();
    canonical_origin(origin)
        .filter(|canonical| canonical.as_str() == origin)
        .ok_or(Error::InvalidOrigin)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::io;

    const A: &str = "iroh://aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const B: &str = "iroh://bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    const TOKEN: &str = "synthetic-token-4f1c";
    const KEY: &str = "c3ludGhldGlj";
    // A synthetic valid P-256 scalar: 32 bytes of one.
    const VALID_KEY: &str = "AQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQE";
    const EXTRA: &str = "future-metadata-9a2e";

    fn id(n: u8) -> String {
        format!("{n:02x}").repeat(PAIRING_ID_LEN / 2)
    }

    fn cred(origin: &str, token: &str) -> Value {
        json!({ "origin": origin, "key": { "Software": KEY }, "token": token })
    }

    fn healthy(origin: &str, token: &str) -> Value {
        json!({ "origin": origin, "key": { "Software": VALID_KEY }, "token": token })
    }

    fn identity(value: &Value) -> String {
        serde_json::from_value::<Credential>(value.clone())
            .unwrap()
            .identity()
    }

    fn entry(pairing: &str, origin: &str, token: &str) -> Value {
        json!({ "pairing": pairing, "credential": cred(origin, token) })
    }

    fn bytes(value: Value) -> Vec<u8> {
        serde_json::to_vec(&value).unwrap()
    }

    fn stored(active: &str, hosts: Vec<Value>) -> Vec<u8> {
        bytes(json!({ "version": VERSION, "active": active, "hosts": hosts }))
    }

    fn decoded(value: Value) -> Result<Envelope, Error> {
        Envelope::decode(&bytes(value))
    }

    fn insert_error(pairing: &str, origin: &str) -> Error {
        Envelope::empty()
            .insert(pairing, cred(origin, TOKEN))
            .unwrap_err()
    }

    #[test]
    fn a_tailscale_row_is_set_aside_listed_and_removable() {
        const TAILNET: &str = "https://alpha.example.ts.net";
        let (one, two) = (id(1), id(2));
        // The Tailscale row is the active one and comes first.
        let envelope = Envelope::decode(&stored(
            &one,
            vec![entry(&one, TAILNET, TOKEN), entry(&two, B, "second")],
        ))
        .unwrap();
        assert_eq!(
            envelope.paired_hosts().unwrap(),
            [
                PairedHost {
                    pairing: two.clone(),
                    origin: B.into(),
                    name: None,
                    legacy: false,
                },
                PairedHost {
                    pairing: one.clone(),
                    origin: TAILNET.into(),
                    name: None,
                    legacy: true,
                }
            ]
        );
        assert_eq!(envelope.active_pairing(), Some(two.as_str()));
        assert!(envelope.credential(&one).is_none());
        // A write keeps it, after the usable hosts, until it is removed.
        let written: Value = serde_json::from_slice(&envelope.encode().unwrap()).unwrap();
        assert_eq!(written["hosts"].as_array().unwrap().len(), 2);
        assert_eq!(written["hosts"][1]["pairing"], one.as_str());
        assert_eq!(written["active"], two.as_str());
        let mut storage = Memory::new(
            Some(stored(
                &one,
                vec![entry(&one, TAILNET, TOKEN), entry(&two, B, "second")],
            )),
            None,
        );
        assert_eq!(hosts(&mut storage).unwrap().len(), 2);
        assert_eq!(storage.writes, 0);
        activate(&mut storage, &two).unwrap();
        assert!(String::from_utf8_lossy(storage.envelope.as_deref().unwrap()).contains(TAILNET));
        // It cannot be chosen, only removed, and removing it returns its key.
        assert!(activate(&mut storage, &one).is_err());
        let removed = remove_tailscale(&mut storage, &one).unwrap().unwrap();
        assert_eq!(removed["origin"], TAILNET);
        assert!(!String::from_utf8_lossy(storage.envelope.as_deref().unwrap()).contains(TAILNET));
        assert_eq!(remove_tailscale(&mut storage, &one).unwrap(), None);
        assert_eq!(remove_tailscale(&mut storage, &two).unwrap(), None);
        assert_eq!(hosts(&mut storage).unwrap().len(), 1);
        // Only the Tailscale host: nothing active, one row to remove.
        let only = Envelope::decode(&stored(&one, vec![entry(&one, TAILNET, TOKEN)])).unwrap();
        assert_eq!(only.active_pairing(), None);
        assert!(only.paired_hosts().unwrap()[0].legacy);
        // A single-host record from a Tailscale pairing is kept aside too.
        let migration = migrate(Some(&bytes(cred(TAILNET, TOKEN))), &one).unwrap();
        assert!(migration.write);
        assert_eq!(migration.envelope.active_pairing(), None);
        assert!(migration.envelope.paired_hosts().unwrap()[0].legacy);
        let reread = Envelope::decode(&migration.envelope.encode().unwrap()).unwrap();
        assert!(reread.paired_hosts().unwrap()[0].legacy);
    }

    #[test]
    fn the_host_name_is_saved_at_pairing_and_follows_a_rename() {
        let (one, two) = (id(1), id(2));
        let mut storage = Memory::new(None, None);
        save(&mut storage, &one, cred(A, TOKEN), Some("Studio")).unwrap();
        save(&mut storage, &two, cred(B, "second"), None).unwrap();
        let names = |storage: &mut Memory| {
            hosts(storage)
                .unwrap()
                .into_iter()
                .map(|host| host.name)
                .collect::<Vec<_>>()
        };
        assert_eq!(names(&mut storage), [Some("Studio".into()), None]);
        let writes = storage.writes;
        rename(&mut storage, &identity(&cred(A, TOKEN)), "Studio").unwrap();
        rename(&mut storage, &identity(&cred(A, TOKEN)), "  ").unwrap();
        assert_eq!(storage.writes, writes, "an unchanged name writes nothing");
        rename(&mut storage, &identity(&cred(B, "second")), "Laptop").unwrap();
        rename(&mut storage, &identity(&cred(A, TOKEN)), "Big studio").unwrap();
        assert_eq!(
            names(&mut storage),
            [Some("Big studio".into()), Some("Laptop".into())]
        );
        // Pairing the same host again keeps its name unless a new one came.
        save(&mut storage, &id(3), cred(A, "again"), None).unwrap();
        assert_eq!(names(&mut storage)[0].as_deref(), Some("Big studio"));
        // A name for a pairing that is gone changes nothing.
        rename(&mut storage, &identity(&cred(A, TOKEN)), "Old").unwrap();
        assert_eq!(names(&mut storage)[0].as_deref(), Some("Big studio"));
    }

    #[test]
    fn insert_reads_the_origin_from_the_credential() {
        let (one, two) = (id(1), id(2));
        let mut envelope = Envelope::empty();
        envelope.insert(&one, cred(A, TOKEN)).unwrap();
        assert_eq!(envelope.active_pairing(), Some(one.as_str()));
        assert_eq!(envelope.credential(&one), Some(&cred(A, TOKEN)));

        let written: Value = serde_json::from_slice(&envelope.encode().unwrap()).unwrap();
        assert_eq!(written["hosts"][0], entry(&one, A, TOKEN));

        envelope.insert(&two, cred(B, "second")).unwrap();
        assert_eq!(envelope.active_pairing(), Some(one.as_str()));
        envelope.activate(&two).unwrap();
        assert_eq!(envelope.active_pairing(), Some(two.as_str()));

        assert_eq!(
            envelope.insert(&one, cred(B, "two")).unwrap_err(),
            Error::DuplicatePairing
        );
        assert_eq!(
            envelope.insert(&id(3), cred(A, "two")).unwrap_err(),
            Error::DuplicateOrigin
        );
        assert!(envelope.credential(&id(3)).is_none());
    }

    #[test]
    fn pairing_ids_and_origins_are_exactly_canonical() {
        let invalids = [
            String::new(),
            "0".repeat(PAIRING_ID_LEN - 1),
            "0".repeat(PAIRING_ID_LEN + 1),
            "A".repeat(PAIRING_ID_LEN),
            format!("{}g", "0".repeat(PAIRING_ID_LEN - 1)),
        ];
        for pairing in invalids {
            assert_eq!(insert_error(&pairing, A), Error::InvalidPairingId);
        }
        for origin in [
            "",
            "http://alpha.example.ts.net",
            "https://alpha.example.com",
            "https://alpha.example.ts.net/",
            "https://alpha.example.ts.net/path",
            "https://alpha.example.ts.net?x=1",
        ] {
            assert_eq!(insert_error(&id(1), origin), Error::InvalidOrigin);
        }
    }

    #[test]
    fn remove_promotes_next_then_previous_and_empties() {
        let (one, two, three) = (id(1), id(2), id(3));
        let mut e = Envelope::empty();
        for (pairing, origin, token) in [
            (&one, A, TOKEN),
            (&two, B, "two"),
            (
                &three,
                "iroh://cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc",
                "three",
            ),
        ] {
            e.insert(pairing, cred(origin, token)).unwrap();
        }

        e.activate(&two).unwrap();
        assert_eq!(e.remove(&one).unwrap(), cred(A, TOKEN));
        assert_eq!(e.active_pairing(), Some(two.as_str()));

        e.activate(&two).unwrap();
        assert_eq!(e.remove(&two).unwrap(), cred(B, "two"));
        assert_eq!(e.active_pairing(), Some(three.as_str()));

        assert_eq!(
            e.remove(&three).unwrap(),
            cred(
                "iroh://cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc",
                "three"
            )
        );
        assert_eq!(e.active_pairing(), None);

        assert_eq!(e.activate(&id(9)).unwrap_err(), Error::UnknownPairing);
        assert_eq!(e.remove(&id(9)).unwrap_err(), Error::UnknownPairing);
    }

    #[test]
    fn decode_enforces_every_invariant() {
        let (one, two) = (id(1), id(2));
        let upper = id(0xab).to_uppercase();
        let cases = [
            (
                bytes(json!({ "version": VERSION + 1, "active": null, "hosts": [] })),
                Error::UnknownVersion(VERSION + 1),
            ),
            (
                bytes(
                    json!({ "version": VERSION, "active": null, "hosts": [entry(&one, A, TOKEN)] }),
                ),
                Error::MissingActive,
            ),
            (
                bytes(
                    json!({ "version": VERSION, "active": two, "hosts": [entry(&one, A, TOKEN)] }),
                ),
                Error::UnknownActive,
            ),
            (
                stored(&upper, vec![entry(&upper, A, TOKEN)]),
                Error::InvalidPairingId,
            ),
            (
                stored(&one, vec![entry(&one, A, TOKEN), entry(&one, B, "b")]),
                Error::DuplicatePairing,
            ),
            (
                stored(&one, vec![entry(&one, A, TOKEN), entry(&two, A, "b")]),
                Error::DuplicateOrigin,
            ),
            (
                stored(
                    &one,
                    vec![json!({ "pairing": one, "credential": { "origin": A } })],
                ),
                Error::InvalidCredential,
            ),
            (b"not json".to_vec(), Error::InvalidJson),
        ];
        for (bytes, expected) in cases {
            assert_eq!(Envelope::decode(&bytes).unwrap_err(), expected);
        }
    }

    #[test]
    fn unknown_fields_survive_a_round_trip_unchanged() {
        let one = id(1);
        let original = json!({
            "version": VERSION,
            "active": one,
            "hosts": [{
                "pairing": one,
                "credential": cred(A, TOKEN),
                "label": EXTRA,
            }],
            "future_envelope_field": { "nested": EXTRA },
        });

        let mut envelope = decoded(original.clone()).unwrap();
        let again: Value = serde_json::from_slice(&envelope.encode().unwrap()).unwrap();
        assert_eq!(again, original);

        envelope.insert(&id(2), cred(B, "second")).unwrap();
        envelope.activate(&id(2)).unwrap();
        envelope.remove(&id(2)).unwrap();
        let again: Value = serde_json::from_slice(&envelope.encode().unwrap()).unwrap();
        assert_eq!(again, original);
    }

    #[test]
    fn debug_and_errors_redact_values() {
        let one = id(1);
        let envelope = decoded(json!({
            "version": VERSION,
            "active": one,
            "hosts": [{
                "pairing": one,
                "credential": cred(A, TOKEN),
                "label": EXTRA,
            }],
            "future_envelope_field": EXTRA,
        }))
        .unwrap();
        let shown = format!("{envelope:?}");
        assert!(
            [TOKEN, KEY, EXTRA]
                .iter()
                .all(|secret| !shown.contains(secret)),
            "{shown}"
        );

        let bad_key = json!({
            "origin": "https://SECRET-host.example.ts.net",
            "key": "SECRET-KEY",
            "token": "SECRET-TOKEN",
        });
        let errors = [
            insert_error("SECRET-PAIRING", A),
            Envelope::empty().insert(&one, bad_key).unwrap_err(),
            insert_error(&one, "https://SECRET.example.com"),
            Envelope::decode(b"{\"secret\":\"SECRET-JSON\"}").unwrap_err(),
            decoded(json!({
                "version": VERSION,
                "active": "SECRET-ACTIVE",
                "hosts": [entry(&one, A, TOKEN)],
            }))
            .unwrap_err(),
        ];
        let secrets = [
            "SECRET-PAIRING",
            "SECRET-host",
            "SECRET-KEY",
            "SECRET-TOKEN",
            "SECRET-JSON",
            "SECRET-ACTIVE",
        ];
        for error in errors {
            let shown = format!("{error} {error:?}");
            assert!(
                secrets.iter().all(|secret| !shown.contains(secret)),
                "{shown}"
            );
        }
    }

    #[test]
    fn migration_imports_only_without_an_envelope() {
        let one = id(1);
        let m = migrate(Some(&bytes(cred(A, TOKEN))), &one).unwrap();
        assert!(m.write);
        assert_eq!(m.envelope.active_pairing(), Some(one.as_str()));
        assert_eq!(m.envelope.credential(&one), Some(&cred(A, TOKEN)));

        // No legacy record at all is a no-op.
        let none = migrate(None, &one).unwrap();
        assert!(!none.write);
        assert!(none.envelope.active_pairing().is_none());
    }

    #[test]
    fn migration_refuses_inputs_it_cannot_read() {
        let good = bytes(cred(A, TOKEN));
        let cases = [
            (Some(b"not json".to_vec()), Error::InvalidJson),
            (
                Some(bytes(json!({ "origin": A }))),
                Error::InvalidCredential,
            ),
            (
                Some(bytes(cred("iroh://not-a-host-key", TOKEN))),
                Error::InvalidOrigin,
            ),
        ];
        for (legacy, expected) in cases {
            assert_eq!(migrate(legacy.as_deref(), &id(1)).unwrap_err(), expected);
        }
        assert_eq!(
            migrate(Some(&good), "SHORT").unwrap_err(),
            Error::InvalidPairingId
        );
    }

    /// In-memory storage that records the order of mutations. Nothing here is
    /// real: no Keychain, no Android file.
    struct Memory {
        envelope: Option<Vec<u8>>,
        legacy: Option<Vec<u8>>,
        writes: usize,
        deletes: usize,
        fail_write: bool,
        fail_delete: bool,
        fail_read_envelope: bool,
        fail_read_legacy: bool,
        visible_write: bool,
        order: Vec<&'static str>,
    }

    impl Memory {
        fn new(envelope: Option<Vec<u8>>, legacy: Option<Vec<u8>>) -> Self {
            Self {
                envelope,
                legacy,
                writes: 0,
                deletes: 0,
                fail_write: false,
                fail_delete: false,
                fail_read_envelope: false,
                fail_read_legacy: false,
                visible_write: false,
                order: Vec::new(),
            }
        }
    }

    impl Storage for Memory {
        fn envelope(&mut self) -> io::Result<Option<Vec<u8>>> {
            if self.fail_read_envelope {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "synthetic access failure",
                ));
            }
            Ok(self.envelope.clone())
        }

        fn legacy(&mut self) -> io::Result<Option<Vec<u8>>> {
            if self.fail_read_legacy {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "synthetic access failure",
                ));
            }
            Ok(self.legacy.clone())
        }

        fn write(&mut self, bytes: &[u8]) -> io::Result<Committed> {
            self.order.push("write");
            if self.fail_write {
                return Err(io::Error::other("synthetic write failure"));
            }
            self.writes += 1;
            self.envelope = Some(bytes.to_vec());
            Ok(if self.visible_write {
                Committed::Visible
            } else {
                Committed::Durable
            })
        }

        fn delete_legacy(&mut self) -> io::Result<()> {
            self.order.push("delete_legacy");
            if self.fail_delete {
                return Err(io::Error::other("synthetic delete failure"));
            }
            self.deletes += 1;
            self.legacy = None;
            Ok(())
        }
    }

    fn legacy() -> Option<Vec<u8>> {
        Some(bytes(cred(A, TOKEN)))
    }

    fn saved_credential(result: io::Result<Option<(String, Value)>>) -> Option<Value> {
        result.unwrap().map(|(_, credential)| credential)
    }

    #[test]
    fn load_writes_the_envelope_before_deleting_the_legacy_record() {
        let one = id(1);
        let mut storage = Memory::new(None, legacy());
        assert_eq!(
            load(&mut storage, &one).unwrap(),
            Some((one.clone(), cred(A, TOKEN)))
        );
        assert_eq!(storage.order, ["write", "delete_legacy"]);
        assert!(storage.legacy.is_none());
        let envelope = Envelope::decode(storage.envelope.as_deref().unwrap()).unwrap();
        assert_eq!(envelope.active_pairing(), Some(one.as_str()));
    }

    #[test]
    fn load_never_overwrites_an_unreadable_envelope() {
        let mut storage = Memory::new(Some(b"not json".to_vec()), legacy());
        let error = load(&mut storage, &id(1)).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert_eq!(storage.envelope.as_deref(), Some(b"not json".as_slice()));
        assert_eq!((storage.writes, storage.deletes), (0, 0));
        assert!(storage.legacy.is_some());
    }

    #[test]
    fn load_keeps_the_legacy_record_when_the_envelope_write_fails() {
        let mut storage = Memory::new(None, legacy());
        storage.fail_write = true;
        assert!(load(&mut storage, &id(1)).is_err());
        assert!(storage.envelope.is_none());
        assert!(storage.legacy.is_some());
        assert_eq!(storage.deletes, 0);
    }

    #[test]
    fn load_retries_a_stale_legacy_delete_without_rewriting_the_envelope() {
        let one = id(1);
        let stored = stored(&one, vec![entry(&one, A, TOKEN)]);
        let mut storage = Memory::new(Some(stored), legacy());
        storage.fail_delete = true;
        assert_eq!(
            saved_credential(load(&mut storage, &id(2))),
            Some(cred(A, TOKEN))
        );
        assert!(storage.legacy.is_some());
        assert_eq!(storage.writes, 0);

        storage.fail_delete = false;
        assert_eq!(
            saved_credential(load(&mut storage, &id(2))),
            Some(cred(A, TOKEN))
        );
        assert!(storage.legacy.is_none());
    }

    #[test]
    fn load_never_resurrects_a_host_removed_from_an_empty_envelope() {
        let empty = bytes(json!({ "version": VERSION, "active": null, "hosts": [] }));
        let mut storage = Memory::new(Some(empty), legacy());
        assert_eq!(load(&mut storage, &id(1)).unwrap(), None);
        assert!(storage.legacy.is_none());
        assert_eq!(storage.writes, 0);
    }

    #[test]
    fn save_replaces_the_same_origin_and_activates_the_paired_host() {
        let (one, two) = (id(1), id(2));
        let mut storage = Memory::new(Some(stored(&one, vec![entry(&one, A, "old")])), None);
        assert_eq!(save(&mut storage, &two, cred(A, "new"), None).unwrap(), one);
        let envelope = Envelope::decode(storage.envelope.as_deref().unwrap()).unwrap();
        assert_eq!(envelope.active_pairing(), Some(one.as_str()));
        assert_eq!(envelope.credential(&one), Some(&cred(A, "new")));
        assert!(envelope.credential(&two).is_none());

        let mut storage = Memory::new(Some(stored(&one, vec![entry(&one, A, TOKEN)])), None);
        assert_eq!(
            save(&mut storage, &two, cred(B, "second"), None).unwrap(),
            two
        );
        let envelope = Envelope::decode(storage.envelope.as_deref().unwrap()).unwrap();
        assert_eq!(envelope.active_pairing(), Some(two.as_str()));
        assert_eq!(envelope.credential(&one), Some(&cred(A, TOKEN)));
    }

    #[test]
    fn save_never_overwrites_an_unreadable_envelope() {
        let mut storage = Memory::new(Some(b"not json".to_vec()), legacy());
        let error = save(&mut storage, &id(1), cred(A, TOKEN), None).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert_eq!(storage.envelope.as_deref(), Some(b"not json".as_slice()));
        assert_eq!(storage.writes, 0);
        assert!(storage.legacy.is_some());
    }

    #[test]
    fn save_deletes_the_legacy_record_only_after_a_durable_write() {
        let mut storage = Memory::new(None, Some(bytes(cred(B, "legacy"))));
        storage.fail_write = true;
        assert!(save(&mut storage, &id(1), cred(A, TOKEN), None).is_err());
        assert!(storage.legacy.is_some());
        assert_eq!(storage.deletes, 0);

        storage.fail_write = false;
        save(&mut storage, &id(1), cred(A, TOKEN), None).unwrap();
        assert!(storage.legacy.is_none());
        assert_eq!(storage.order, ["write", "write", "delete_legacy"]);
    }

    #[test]
    fn hosts_lists_each_canonical_origin_and_never_credentials() {
        let (one, two) = (id(1), id(2));
        let envelope = stored(&two, vec![entry(&one, A, TOKEN), entry(&two, B, "second")]);
        let mut storage = Memory::new(Some(envelope), None);
        assert_eq!(
            hosts(&mut storage).unwrap(),
            vec![
                PairedHost {
                    pairing: one.clone(),
                    origin: A.into(),
                    name: None,
                    legacy: false,
                },
                PairedHost {
                    pairing: two.clone(),
                    origin: B.into(),
                    name: None,
                    legacy: false,
                },
            ]
        );
        let shown = format!("{:?}", hosts(&mut storage).unwrap());
        assert!(
            [TOKEN, KEY, "second"]
                .iter()
                .all(|secret| !shown.contains(secret)),
            "{shown}"
        );

        // Listing contacts neither storage nor anything else for a mere read.
        let mut empty = Memory::new(None, None);
        assert!(hosts(&mut empty).unwrap().is_empty());
        assert_eq!((empty.writes, empty.deletes), (0, 0));
    }

    #[test]
    fn hosts_reports_an_unreadable_envelope_without_writing() {
        let mut storage = Memory::new(Some(b"not json".to_vec()), legacy());
        assert_eq!(
            hosts(&mut storage).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        assert_eq!((storage.writes, storage.deletes), (0, 0));
    }

    #[test]
    fn activate_persists_the_chosen_pairing_and_keeps_the_other_hosts() {
        let (one, two) = (id(1), id(2));
        let envelope = stored(&one, vec![entry(&one, A, TOKEN), entry(&two, B, "second")]);
        let mut storage = Memory::new(Some(envelope), None);
        activate(&mut storage, &two).unwrap();
        assert_eq!(storage.writes, 1);
        let written = Envelope::decode(storage.envelope.as_deref().unwrap()).unwrap();
        assert_eq!(written.active_pairing(), Some(two.as_str()));
        assert_eq!(written.credential(&one), Some(&cred(A, TOKEN)));
        assert_eq!(written.credential(&two), Some(&cred(B, "second")));

        assert_eq!(
            activate(&mut storage, &id(9)).unwrap_err().to_string(),
            Error::UnknownPairing.to_string()
        );
        assert_eq!(storage.writes, 1);
    }

    #[test]
    fn activate_refuses_unreadable_storage_and_a_blank_store() {
        let mut storage = Memory::new(Some(b"not json".to_vec()), legacy());
        assert_eq!(
            activate(&mut storage, &id(1)).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        assert_eq!((storage.writes, storage.deletes), (0, 0));
        assert_eq!(storage.envelope.as_deref(), Some(b"not json".as_slice()));
        assert!(storage.legacy.is_some());

        // No envelope means no saved pairing, so a reference is not recorded.
        let mut empty = Memory::new(None, None);
        assert_eq!(
            activate(&mut empty, &id(1)).unwrap_err().to_string(),
            Error::UnknownPairing.to_string()
        );
        assert_eq!(empty.writes, 0);
    }

    #[test]
    fn credential_reads_only_the_requested_entry() {
        let (one, two) = (id(1), id(2));
        let envelope = stored(&one, vec![entry(&one, A, TOKEN), entry(&two, B, "second")]);
        let mut storage = Memory::new(Some(envelope), None);
        assert_eq!(
            credential(&mut storage, &two).unwrap(),
            Some(cred(B, "second"))
        );
        assert_eq!(credential(&mut storage, &id(9)).unwrap(), None);
        assert_eq!((storage.writes, storage.deletes), (0, 0));
    }

    #[test]
    fn tap_routing_binds_the_saved_slot_and_credential_and_rejects_ambiguity() {
        let (one, two) = (id(1), id(2));
        let mut storage = Memory::new(Some(stored(&one, vec![entry(&one, A, TOKEN)])), None);
        let identity = |origin, token| {
            serde_json::from_value::<Credential>(cred(origin, token))
                .unwrap()
                .identity()
        };
        let first = identity(A, TOKEN);
        let second = identity(B, "second");
        let hint = PairingHint::parse("AotRyyBJqaA9SJpj5QmKEth9c6Q0fAgK1whvlSmTBmQ").unwrap();
        let routed = TapHint::Routed(hint.clone());

        assert!(accepts_approval_tap(&mut storage, &one, &first, &TapHint::Legacy).unwrap());
        assert!(!accepts_approval_tap(&mut storage, &one, &second, &TapHint::Legacy).unwrap());
        assert!(!accepts_approval_tap(&mut storage, &one, &first, &TapHint::Malformed).unwrap());
        assert!(!accepts_approval_tap(&mut storage, &one, &first, &routed).unwrap());
        save_routing_hint(&mut storage, &one, &first, Some(hint.clone())).unwrap();
        assert!(accepts_approval_tap(&mut storage, &one, &first, &routed).unwrap());
        assert!(routing_hint(&mut storage, &one, &first).unwrap() == Some(hint.clone()));
        assert!(routing_hint(&mut storage, &one, &second).unwrap().is_none());

        save(&mut storage, &two, cred(B, "second"), None).unwrap();
        assert!(!accepts_approval_tap(&mut storage, &one, &first, &TapHint::Legacy).unwrap());
        assert!(!accepts_approval_tap(&mut storage, &two, &second, &routed).unwrap());
        save_routing_hint(&mut storage, &two, &second, Some(hint.clone())).unwrap();
        assert!(!accepts_approval_tap(&mut storage, &one, &first, &routed).unwrap());
        remove(&mut storage, &two).unwrap();
        assert!(accepts_approval_tap(&mut storage, &one, &first, &routed).unwrap());

        let rotated = PairingHint::parse(&"A".repeat(43)).unwrap();
        save_routing_hint(&mut storage, &one, &first, Some(rotated.clone())).unwrap();
        assert!(!accepts_approval_tap(&mut storage, &one, &first, &routed).unwrap());
        assert!(
            accepts_approval_tap(&mut storage, &one, &first, &TapHint::Routed(rotated)).unwrap()
        );

        save_routing_hint(&mut storage, &one, &first, None).unwrap();
        assert!(!accepts_approval_tap(&mut storage, &one, &first, &routed).unwrap());
        save_routing_hint(&mut storage, &one, &first, Some(hint.clone())).unwrap();
        assert_eq!(
            save(&mut storage, &id(3), cred(A, "replacement"), None).unwrap(),
            one
        );
        let replacement = identity(A, "replacement");
        save_routing_hint(&mut storage, &one, &first, Some(hint)).unwrap();
        assert!(!accepts_approval_tap(&mut storage, &one, &replacement, &routed).unwrap());
        assert!(!accepts_approval_tap(&mut storage, &one, &first, &routed).unwrap());
    }

    #[test]
    fn a_saved_hint_selects_the_other_credential_without_activating_it() {
        let (source, destination) = (id(1), id(2));
        let stored = stored(
            &source,
            vec![entry(&source, A, TOKEN), entry(&destination, B, "second")],
        );
        let mut storage = Memory::new(Some(stored), None);
        let identity = serde_json::from_value::<Credential>(cred(B, "second"))
            .unwrap()
            .identity();
        let hint = PairingHint::parse(&"A".repeat(43)).unwrap();
        save_routing_hint(&mut storage, &destination, &identity, Some(hint.clone())).unwrap();

        let writes = storage.writes;
        assert_eq!(
            approval_pairing(&mut storage, &hint).unwrap(),
            Some((destination.clone(), identity))
        );
        assert_eq!(storage.writes, writes);
        assert_eq!(
            stored_envelope(&mut storage).unwrap().active_pairing(),
            Some(source.as_str())
        );

        remove(&mut storage, &destination).unwrap();
        assert_eq!(approval_pairing(&mut storage, &hint).unwrap(), None);
        assert_eq!(
            stored_envelope(&mut storage).unwrap().active_pairing(),
            Some(source.as_str())
        );
    }

    #[test]
    fn remove_keeps_the_other_hosts_and_returns_the_new_active() {
        let (one, two, three) = (id(1), id(2), id(3));
        let charlie = "iroh://cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc";
        let envelope = stored(
            &two,
            vec![
                entry(&one, A, TOKEN),
                entry(&two, B, "second"),
                entry(&three, charlie, "third"),
            ],
        );
        let mut storage = Memory::new(Some(envelope.clone()), None);

        // Removing a host that is not active leaves the active choice alone.
        assert_eq!(remove(&mut storage, &one).unwrap(), Some(two.clone()));
        let written = Envelope::decode(storage.envelope.as_deref().unwrap()).unwrap();
        assert_eq!(written.active_pairing(), Some(two.as_str()));
        assert!(written.credential(&one).is_none());
        assert_eq!(written.credential(&two), Some(&cred(B, "second")));

        let mut storage = Memory::new(Some(envelope), None);
        assert_eq!(remove(&mut storage, &two).unwrap(), Some(three.clone()));
        let written = Envelope::decode(storage.envelope.as_deref().unwrap()).unwrap();
        assert_eq!(written.active_pairing(), Some(three.as_str()));
        assert_eq!(written.credential(&one), Some(&cred(A, TOKEN)));
        assert!(written.credential(&two).is_none());

        assert_eq!(remove(&mut storage, &one).unwrap(), Some(three.clone()));
        assert_eq!(remove(&mut storage, &three).unwrap(), None);
        let written = Envelope::decode(storage.envelope.as_deref().unwrap()).unwrap();
        assert!(written.active_pairing().is_none());
        assert!(written.hosts.is_empty());
        assert_eq!(load(&mut storage, &id(9)).unwrap(), None);
    }

    #[test]
    fn remove_of_an_absent_pairing_rewrites_the_same_envelope() {
        let one = id(1);
        let mut storage = Memory::new(Some(stored(&one, vec![entry(&one, A, TOKEN)])), None);
        // An earlier removal may have run only partly, so an absent valid
        // reference retries the same envelope instead of failing forever.
        assert_eq!(remove(&mut storage, &id(9)).unwrap(), Some(one.clone()));
        assert_eq!(storage.writes, 1);
        let written = Envelope::decode(storage.envelope.as_deref().unwrap()).unwrap();
        assert_eq!(written.active_pairing(), Some(one.as_str()));
        assert_eq!(written.credential(&one), Some(&cred(A, TOKEN)));

        // A reference this build could never have saved is still refused and
        // writes nothing.
        assert_eq!(
            remove(&mut storage, "not-a-pairing")
                .unwrap_err()
                .to_string(),
            Error::InvalidPairingId.to_string()
        );
        assert_eq!(storage.writes, 1);
    }

    #[test]
    fn remove_without_an_envelope_creates_and_removes_nothing() {
        // No envelope means this build never saved a pairing here, so removal
        // must not start an envelope or discard the authoritative legacy record.
        let mut storage = Memory::new(None, legacy());
        assert_eq!(
            remove(&mut storage, &id(1)).unwrap_err().to_string(),
            Error::UnknownPairing.to_string()
        );
        assert_eq!((storage.writes, storage.deletes), (0, 0));
        assert!(storage.legacy.is_some());
        assert!(storage.envelope.is_none());

        let mut empty = Memory::new(None, None);
        assert_eq!(
            remove(&mut empty, &id(1)).unwrap_err().to_string(),
            Error::UnknownPairing.to_string()
        );
        assert_eq!((empty.writes, empty.deletes), (0, 0));
    }

    #[test]
    fn remove_refuses_an_unreadable_envelope() {
        let mut storage = Memory::new(Some(b"not json".to_vec()), legacy());
        assert_eq!(
            remove(&mut storage, &id(1)).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        assert_eq!((storage.writes, storage.deletes), (0, 0));
        assert_eq!(storage.envelope.as_deref(), Some(b"not json".as_slice()));
        assert!(storage.legacy.is_some());
    }

    #[test]
    fn remove_requires_a_durable_write_before_reporting_success() {
        let (one, two) = (id(1), id(2));
        let envelope = stored(&one, vec![entry(&one, A, TOKEN), entry(&two, B, "second")]);
        let mut storage = Memory::new(Some(envelope), legacy());
        storage.visible_write = true;
        assert!(remove(&mut storage, &one).is_err());
        assert_eq!(storage.writes, 1);
        assert_eq!(storage.deletes, 0);
        assert!(storage.legacy.is_some());

        let envelope = stored(&one, vec![entry(&one, A, TOKEN), entry(&two, B, "second")]);
        let mut durable = Memory::new(Some(envelope), legacy());
        assert_eq!(remove(&mut durable, &one).unwrap(), Some(two.clone()));
        assert!(durable.legacy.is_none());
    }

    #[test]
    fn remove_after_a_visible_write_retries_the_same_removal() {
        let (one, two) = (id(1), id(2));
        let envelope = stored(&one, vec![entry(&one, A, TOKEN), entry(&two, B, "second")]);
        let mut storage = Memory::new(Some(envelope), legacy());
        storage.visible_write = true;
        assert!(remove(&mut storage, &one).is_err());
        assert_eq!(storage.writes, 1);
        assert_eq!(storage.deletes, 0);
        assert!(storage.legacy.is_some());
        let written = Envelope::decode(storage.envelope.as_deref().unwrap()).unwrap();
        assert!(written.credential(&one).is_none());
        assert_eq!(written.credential(&two), Some(&cred(B, "second")));

        // The same removal, on the same storage, finishes the durable write and
        // leaves the other host alone.
        storage.visible_write = false;
        assert_eq!(remove(&mut storage, &one).unwrap(), Some(two.clone()));
        assert_eq!(storage.writes, 2);
        assert_eq!(storage.deletes, 1);
        assert!(storage.legacy.is_none());
        let written = Envelope::decode(storage.envelope.as_deref().unwrap()).unwrap();
        assert_eq!(written.active_pairing(), Some(two.as_str()));
        assert!(written.credential(&one).is_none());
        assert_eq!(written.credential(&two), Some(&cred(B, "second")));
    }

    #[test]
    fn remove_after_a_failed_legacy_unlink_retries_the_same_removal() {
        let (one, two) = (id(1), id(2));
        let envelope = stored(&two, vec![entry(&one, A, TOKEN), entry(&two, B, "second")]);
        let mut storage = Memory::new(Some(envelope), legacy());
        storage.fail_delete = true;
        assert!(remove(&mut storage, &one).is_err());
        assert_eq!(storage.writes, 1);
        assert_eq!(storage.deletes, 0);
        assert!(storage.legacy.is_some());

        storage.fail_delete = false;
        assert_eq!(remove(&mut storage, &one).unwrap(), Some(two.clone()));
        assert_eq!(storage.writes, 2);
        assert_eq!(storage.deletes, 1);
        assert!(storage.legacy.is_none());
        let written = Envelope::decode(storage.envelope.as_deref().unwrap()).unwrap();
        assert_eq!(written.active_pairing(), Some(two.as_str()));
        assert!(written.credential(&one).is_none());
        assert_eq!(written.credential(&two), Some(&cred(B, "second")));
    }

    #[test]
    fn removing_the_last_host_reports_failed_legacy_cleanup_and_startup_retries_it() {
        let one = id(1);
        let mut storage = Memory::new(Some(stored(&one, vec![entry(&one, A, TOKEN)])), legacy());
        storage.fail_delete = true;
        assert!(remove(&mut storage, &one).is_err());
        assert!(storage.legacy.is_some());
        let written = Envelope::decode(storage.envelope.as_deref().unwrap()).unwrap();
        assert!(written.active_pairing().is_none());

        storage.fail_delete = false;
        assert_eq!(load(&mut storage, &id(2)).unwrap(), None);
        assert!(storage.legacy.is_none());
    }

    #[test]
    fn a_valid_envelope_ignores_an_unreadable_legacy_record() {
        let one = id(1);
        let stored = stored(&one, vec![entry(&one, A, TOKEN)]);
        let mut storage = Memory::new(Some(stored), Some(b"stale legacy".to_vec()));
        storage.fail_read_legacy = true;
        assert_eq!(
            saved_credential(load(&mut storage, &id(2))),
            Some(cred(A, TOKEN))
        );
        assert_eq!(storage.writes, 0);
        assert_eq!(storage.deletes, 1);
        assert!(storage.legacy.is_none());
    }

    #[test]
    fn save_and_remove_do_not_let_an_unreadable_legacy_record_block_them() {
        let (one, two) = (id(1), id(2));
        let envelope = stored(&one, vec![entry(&one, A, TOKEN), entry(&two, B, "two")]);

        let mut storage = Memory::new(Some(envelope.clone()), Some(b"stale legacy".to_vec()));
        storage.fail_read_legacy = true;
        save(&mut storage, &id(3), cred(B, "second"), None).unwrap();
        assert_eq!(storage.writes, 1);
        assert_eq!(storage.deletes, 1);

        let mut storage = Memory::new(Some(envelope), Some(b"stale legacy".to_vec()));
        storage.fail_read_legacy = true;
        assert_eq!(remove(&mut storage, &two).unwrap(), Some(one.clone()));
        assert_eq!(storage.writes, 1);
        assert_eq!(storage.deletes, 1);
    }

    #[test]
    fn access_failures_are_not_mistaken_for_corruption() {
        let mut storage = Memory::new(Some(b"not json".to_vec()), None);
        assert_eq!(
            load(&mut storage, &id(1)).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );

        let one = id(1);
        let mut storage = Memory::new(Some(stored(&one, vec![entry(&one, A, TOKEN)])), None);
        storage.fail_read_envelope = true;
        let error = load(&mut storage, &id(1)).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        assert_ne!(error.kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn a_visible_write_succeeds_without_removing_the_legacy_record() {
        let mut storage = Memory::new(None, legacy());
        storage.visible_write = true;
        save(&mut storage, &id(1), cred(A, TOKEN), None).unwrap();
        assert_eq!(storage.writes, 1);
        assert_eq!(storage.deletes, 0);
        assert!(storage.legacy.is_some());

        let mut storage = Memory::new(None, legacy());
        storage.visible_write = true;
        assert_eq!(
            saved_credential(load(&mut storage, &id(1))),
            Some(cred(A, TOKEN))
        );
        assert_eq!(storage.writes, 1);
        assert_eq!(storage.deletes, 0);
        assert!(storage.legacy.is_some());
    }

    #[test]
    fn reset_preserves_a_valid_envelope_and_a_readable_legacy_record() {
        let one = id(1);
        let mut storage = Memory::new(Some(stored(&one, vec![entry(&one, A, TOKEN)])), legacy());
        assert!(!reset(&mut storage).unwrap());
        assert_eq!(storage.writes, 0);
        assert_eq!(storage.deletes, 0);
        assert!(storage.legacy.is_some());

        // Without an envelope, a readable legacy record would migrate on the
        // next load; reset must not discard it.
        let mut storage = Memory::new(None, legacy());
        assert!(!reset(&mut storage).unwrap());
        assert_eq!(storage.writes, 0);
        assert!(storage.legacy.is_some());
    }

    #[test]
    fn reset_does_nothing_when_nothing_is_stored() {
        let mut storage = Memory::new(None, None);
        assert!(!reset(&mut storage).unwrap());
        assert_eq!((storage.writes, storage.deletes), (0, 0));
    }

    #[test]
    fn reset_reports_an_access_failure_without_writing() {
        let mut storage = Memory::new(Some(b"not json".to_vec()), legacy());
        storage.fail_read_envelope = true;
        let error = reset(&mut storage).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        assert_eq!((storage.writes, storage.deletes), (0, 0));
        assert_eq!(storage.envelope.as_deref(), Some(b"not json".as_slice()));
        assert!(storage.legacy.is_some());
    }

    #[test]
    fn reset_writes_an_empty_envelope_before_dropping_unreadable_data() {
        let mut storage = Memory::new(Some(b"not json".to_vec()), legacy());
        assert!(reset(&mut storage).unwrap());
        assert_eq!(storage.order, ["write", "delete_legacy"]);
        let envelope = Envelope::decode(storage.envelope.as_deref().unwrap()).unwrap();
        assert!(envelope.active_pairing().is_none());
        assert!(storage.legacy.is_none());
        assert_eq!(load(&mut storage, &id(1)).unwrap(), None);
    }

    #[test]
    fn reset_clears_an_unreadable_legacy_record_without_an_envelope() {
        for legacy in [b"not json".to_vec(), bytes(json!({ "origin": A }))] {
            let mut storage = Memory::new(None, Some(legacy));
            assert!(reset(&mut storage).unwrap());
            assert_eq!(storage.order, ["write", "delete_legacy"]);
            let envelope = Envelope::decode(storage.envelope.as_deref().unwrap()).unwrap();
            assert!(envelope.active_pairing().is_none());
            assert!(storage.legacy.is_none());
        }
    }

    #[test]
    fn reset_keeps_the_legacy_record_when_the_empty_envelope_is_only_visible() {
        let mut storage = Memory::new(Some(b"not json".to_vec()), legacy());
        storage.visible_write = true;
        assert!(reset(&mut storage).is_err());
        assert_eq!(storage.writes, 1);
        assert_eq!(storage.deletes, 0);
        assert!(storage.legacy.is_some());
        assert_eq!(storage.order, ["write"]);

        storage.visible_write = false;
        assert!(!reset(&mut storage).unwrap());
        assert!(storage.legacy.is_none());
    }

    #[test]
    fn discard_damaged_active_removes_only_the_matching_corrupt_entry() {
        let (one, two) = (id(1), id(2));
        let broken = cred(A, TOKEN);
        let original = json!({
            "version": VERSION,
            "active": one,
            "hosts": [
                { "pairing": one, "credential": broken.clone(), "label": EXTRA },
                { "pairing": two, "credential": healthy(B, "other-token") },
            ],
            "future_envelope_field": EXTRA,
        });
        let mut storage = Memory::new(Some(bytes(original.clone())), legacy());

        assert!(discard_damaged_active(&mut storage, &one, &identity(&broken)).unwrap());
        assert_eq!(storage.order, ["write", "delete_legacy"]);
        assert!(storage.legacy.is_none());

        let after: Value = serde_json::from_slice(storage.envelope.as_deref().unwrap()).unwrap();
        assert_eq!(after["active"], json!(two));
        assert_eq!(after["hosts"], json!([original["hosts"][1].clone()]));
        assert_eq!(after["future_envelope_field"], json!(EXTRA));
    }

    #[test]
    fn discard_damaged_active_removes_a_malformed_cookie_entry() {
        let one = id(1);
        let broken = json!({
            "origin": A,
            "key": { "Software": VALID_KEY },
            "token": "synthetic\ncookie",
        });
        let mut storage = Memory::new(
            Some(stored(
                &one,
                vec![json!({ "pairing": one, "credential": broken.clone() })],
            )),
            None,
        );
        assert!(discard_damaged_active(&mut storage, &one, &identity(&broken)).unwrap());
        assert_eq!(storage.writes, 1);
        assert_eq!(load(&mut storage, &id(2)).unwrap(), None);
    }

    #[test]
    fn discard_damaged_active_preserves_a_usable_or_unclassified_record() {
        let one = id(1);
        let usable = healthy(A, TOKEN);
        let mut storage = Memory::new(
            Some(stored(
                &one,
                vec![json!({ "pairing": one, "credential": usable.clone() })],
            )),
            legacy(),
        );
        assert!(!discard_damaged_active(&mut storage, &one, &identity(&usable)).unwrap());
        assert_eq!((storage.writes, storage.deletes), (0, 0));
        assert!(storage.legacy.is_some());

        // A Secure Enclave reference is deliberately never classified: whether
        // its key is missing is a Keychain answer, not stored-data corruption.
        #[cfg(target_os = "macos")]
        {
            let one = id(1);
            let enclave = json!({
                "origin": A,
                "key": { "Enclave": "c3ludGhldGlj" },
                "token": TOKEN,
            });
            let mut storage = Memory::new(
                Some(stored(
                    &one,
                    vec![json!({ "pairing": one, "credential": enclave.clone() })],
                )),
                None,
            );
            assert!(!discard_damaged_active(&mut storage, &one, &identity(&enclave)).unwrap());
            assert_eq!(storage.writes, 0);
        }
    }

    #[test]
    fn discard_damaged_active_preserves_a_record_whose_identity_changed() {
        let one = id(1);
        let broken = cred(A, TOKEN);
        let mut storage = Memory::new(
            Some(stored(
                &one,
                vec![json!({ "pairing": one, "credential": broken.clone() })],
            )),
            None,
        );
        let stale_identity = identity(&healthy(A, "a-newer-token"));
        assert!(!discard_damaged_active(&mut storage, &one, &stale_identity).unwrap());
        assert_eq!(storage.writes, 0);

        // Unreadable bytes are the structural reset's case, not this one.
        let mut storage = Memory::new(Some(b"not json".to_vec()), None);
        assert!(!discard_damaged_active(&mut storage, &one, &identity(&broken)).unwrap());
        assert_eq!(storage.writes, 0);
    }

    #[test]
    fn recovery_of_one_pairing_cannot_remove_another_using_the_same_credential() {
        let (one, two) = (id(1), id(2));
        let broken = cred(A, TOKEN);
        let stored = bytes(json!({
            "version": VERSION,
            "active": two,
            "hosts": [
                {"pairing": one, "credential": broken.clone()},
                {"pairing": two, "credential": broken.clone()},
            ],
        }));
        let mut storage = Memory::new(Some(stored.clone()), None);
        assert!(!discard_damaged_active(&mut storage, &one, &identity(&broken)).unwrap());
        assert_eq!(storage.envelope, Some(stored));
        assert_eq!(storage.writes, 0);
    }

    #[test]
    fn discard_damaged_active_reports_access_and_durability_failures() {
        let one = id(1);
        let broken = cred(A, TOKEN);
        let stored = stored(
            &one,
            vec![json!({ "pairing": one, "credential": broken.clone() })],
        );
        let mut storage = Memory::new(Some(stored.clone()), legacy());
        storage.fail_read_envelope = true;
        let error = discard_damaged_active(&mut storage, &one, &identity(&broken)).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        assert_eq!((storage.writes, storage.deletes), (0, 0));
        assert!(storage.legacy.is_some());

        let mut storage = Memory::new(Some(stored), legacy());
        storage.visible_write = true;
        assert!(discard_damaged_active(&mut storage, &one, &identity(&broken)).is_err());
        assert_eq!(storage.writes, 1);
        assert_eq!(storage.deletes, 0);
        assert!(storage.legacy.is_some());
    }

    #[test]
    fn discard_damaged_active_can_finish_a_visible_removal() {
        let (one, two) = (id(1), id(2));
        let broken = cred(A, TOKEN);
        let other = healthy(B, "other-token");
        let mut storage = Memory::new(
            Some(stored(
                &one,
                vec![
                    json!({ "pairing": one, "credential": broken.clone() }),
                    json!({ "pairing": two, "credential": other.clone() }),
                ],
            )),
            legacy(),
        );
        storage.visible_write = true;
        assert!(discard_damaged_active(&mut storage, &one, &identity(&broken)).is_err());
        let visible = storage.envelope.clone();
        assert!(storage.legacy.is_some());

        storage.visible_write = false;
        assert!(discard_damaged_active(&mut storage, &one, &identity(&broken)).unwrap());
        assert_eq!(storage.order, ["write", "write", "delete_legacy"]);
        assert_eq!(storage.envelope, visible);
        let saved = Envelope::decode(storage.envelope.as_deref().unwrap()).unwrap();
        assert_eq!(saved.active_pairing(), Some(two.as_str()));
        assert_eq!(saved.credential(&two), Some(&other));
        assert!(saved.credential(&one).is_none());
    }
}
