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
//! legacy single-host record never brings back a removed host. Migration
//! deletes that record only after the envelope is durable; rolling back to an
//! older build therefore needs a fresh pairing, and the old key is not kept as
//! a duplicate. Credentials, extras and parser messages are redacted from
//! `Debug` and errors alike.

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
        }
    }

    /// Read a stored envelope and enforce every invariant before it is used.
    pub(crate) fn decode(bytes: &[u8]) -> Result<Self, Error> {
        let envelope: Self = serde_json::from_slice(bytes).map_err(|_| Error::InvalidJson)?;
        envelope.validate()?;
        Ok(envelope)
    }

    /// Validate, then serialize. Extras and the serialized credentials are
    /// emitted unchanged.
    pub(crate) fn encode(&self) -> Result<Vec<u8>, Error> {
        self.validate()?;
        serde_json::to_vec(self).map_err(|_| Error::Encode)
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
    /// new device key and a second entry for one origin is invalid.
    pub(crate) fn save_pairing(&mut self, pairing: &str, credential: Value) -> Result<(), Error> {
        check_pairing(pairing)?;
        let origin = credential_origin(&credential)?;
        if let Some(entry) = self.hosts.iter_mut().find(|entry| entry.pairing == pairing) {
            entry.credential = credential;
            return self.activate(pairing);
        }
        if let Some(entry) = self.hosts.iter_mut().find(|entry| {
            credential_origin(&entry.credential).is_ok_and(|existing| existing == origin)
        }) {
            entry.credential = credential;
            let pairing = entry.pairing.clone();
            return self.activate(&pairing);
        }
        self.insert(pairing, credential)?;
        self.activate(pairing)
    }

    /// Leave the envelope in place but with no hosts. Used by the one-host UI's
    /// "forget" so no hidden pairing can be selected later.
    pub(crate) fn clear_hosts(&mut self) {
        while let Some(pairing) = self.hosts.first().map(|entry| entry.pairing.clone()) {
            if self.remove(&pairing).is_err() {
                break;
            }
        }
        self.active = None;
    }
}

/// What a startup migration decided. The caller must persist `envelope`
/// atomically and durably before acting on `delete_legacy`; a failed write has
/// to leave the legacy record in place so the next start can try again.
///
/// `Debug` comes from the envelope, which redacts credentials and extras.
#[derive(Debug)]
pub(crate) struct Migration {
    pub(crate) envelope: Envelope,
    pub(crate) write: bool,
    pub(crate) delete_legacy: bool,
}

/// Fold the single-host record of an older build into the envelope.
///
/// A stored envelope wins whenever it is present and valid, even when empty:
/// importing the legacy record again would resurrect a removed host. A legacy
/// record next to it is only deleted, so an interrupted deletion is retried.
/// Deletion is local; it revokes nothing on the host.
pub(crate) fn migrate(
    legacy: Option<&[u8]>,
    stored: Option<&[u8]>,
    pairing: &str,
) -> Result<Migration, Error> {
    let mut envelope = match stored {
        Some(bytes) => Envelope::decode(bytes)?,
        None => Envelope::empty(),
    };
    if stored.is_some() {
        return Ok(Migration {
            envelope,
            write: false,
            delete_legacy: legacy.is_some(),
        });
    }
    let Some(bytes) = legacy else {
        return Ok(Migration {
            envelope,
            write: false,
            delete_legacy: false,
        });
    };
    let credential: Value = serde_json::from_slice(bytes).map_err(|_| Error::InvalidJson)?;
    envelope.insert(pairing, credential)?;
    Ok(Migration {
        envelope,
        write: true,
        delete_legacy: true,
    })
}

/// The whole-record storage a platform supplies. Reads return the record's
/// bytes; a write must replace the record atomically and durably, because a
/// half-written envelope would be authoritative on the next start.
pub(crate) trait Storage {
    fn envelope(&mut self) -> io::Result<Option<Vec<u8>>>;
    fn legacy(&mut self) -> io::Result<Option<Vec<u8>>>;
    fn write(&mut self, bytes: &[u8]) -> io::Result<()>;
    fn delete_legacy(&mut self) -> io::Result<()>;
}

/// Startup: fold in a legacy single-host record, then return the active
/// credential.
///
/// A stored envelope that does not parse is an error before anything is
/// written, so corrupt data is never overwritten. A failed write leaves the
/// legacy record in place for the next start; a failed legacy delete is
/// harmless because the envelope is already authoritative and the delete is
/// retried on the next start.
pub(crate) fn load(storage: &mut impl Storage, pairing: &str) -> io::Result<Option<Value>> {
    let stored = storage.envelope()?;
    let legacy = storage.legacy()?;
    let migration =
        migrate(legacy.as_deref(), stored.as_deref(), pairing).map_err(io::Error::other)?;
    if migration.write {
        storage.write(&migration.envelope.encode().map_err(io::Error::other)?)?;
    }
    if migration.delete_legacy {
        let _ = storage.delete_legacy();
    }
    let active = migration.envelope.active_pairing().map(str::to_owned);
    Ok(active.and_then(|pairing| migration.envelope.credential(&pairing).cloned()))
}

/// Persist a freshly paired credential and make it active.
///
/// The existing envelope is decoded before anything is written, so an
/// unreadable envelope is reported and left untouched. A stale legacy record
/// is deleted only after the new envelope is durable.
pub(crate) fn save(storage: &mut impl Storage, pairing: &str, credential: Value) -> io::Result<()> {
    let stored = storage.envelope()?;
    let legacy = storage.legacy()?;
    let mut envelope = match stored {
        Some(bytes) => Envelope::decode(&bytes).map_err(io::Error::other)?,
        None => Envelope::empty(),
    };
    envelope
        .save_pairing(pairing, credential)
        .map_err(io::Error::other)?;
    storage.write(&envelope.encode().map_err(io::Error::other)?)?;
    if legacy.is_some() {
        let _ = storage.delete_legacy();
    }
    Ok(())
}

/// Forget every pairing while keeping the envelope authoritative.
///
/// The envelope is rewritten empty instead of deleted: without a stored
/// envelope, a legacy record would be imported again on the next start. An
/// envelope that cannot be decoded is left untouched.
pub(crate) fn clear(storage: &mut impl Storage) -> io::Result<()> {
    let stored = storage.envelope()?;
    let legacy = storage.legacy()?;
    let mut envelope = match stored {
        Some(bytes) => Envelope::decode(&bytes).map_err(io::Error::other)?,
        None if legacy.is_none() => return Ok(()),
        None => Envelope::empty(),
    };
    envelope.clear_hosts();
    storage.write(&envelope.encode().map_err(io::Error::other)?)?;
    if legacy.is_some() {
        let _ = storage.delete_legacy();
    }
    Ok(())
}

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

/// Validate a credential with the format's own deserializer and require its
/// origin to be the canonical HTTPS Tailscale origin the repository accepts.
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

    const A: &str = "https://alpha.example.ts.net";
    const B: &str = "https://bravo.example.ts.net";
    const TOKEN: &str = "synthetic-token-4f1c";
    const KEY: &str = "c3ludGhldGlj";
    const EXTRA: &str = "future-metadata-9a2e";

    fn id(n: u8) -> String {
        format!("{n:02x}").repeat(PAIRING_ID_LEN / 2)
    }

    fn cred(origin: &str, token: &str) -> Value {
        json!({ "origin": origin, "key": { "Software": KEY }, "token": token })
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
            (&three, "https://charlie.example.ts.net", "three"),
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
            cred("https://charlie.example.ts.net", "three")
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
        let m = migrate(Some(&bytes(cred(A, TOKEN))), None, &one).unwrap();
        assert!(m.write && m.delete_legacy);
        assert_eq!(m.envelope.active_pairing(), Some(one.as_str()));
        assert_eq!(m.envelope.credential(&one), Some(&cred(A, TOKEN)));

        // An empty envelope is authoritative: a removed host stays removed.
        let empty = bytes(json!({ "version": VERSION, "active": null, "hosts": [] }));
        let m = migrate(Some(&bytes(cred(A, TOKEN))), Some(&empty), &one).unwrap();
        assert!(!m.write && m.delete_legacy);
        assert!(m.envelope.active_pairing().is_none());

        // A host the envelope does not know is not imported either.
        let stored = stored(&one, vec![entry(&one, A, "current")]);
        let m = migrate(Some(&bytes(cred(B, "legacy"))), Some(&stored), &id(2)).unwrap();
        assert!(!m.write && m.delete_legacy);
        assert_eq!(m.envelope.credential(&one), Some(&cred(A, "current")));
        assert!(m.envelope.credential(&id(2)).is_none());

        // No legacy record at all is also a no-op.
        let none = migrate(None, None, &one).unwrap();
        assert!(!none.write && !none.delete_legacy);
    }

    #[test]
    fn migration_retries_a_pending_delete_and_ignores_unreadable_legacy() {
        let one = id(1);
        let stored = stored(&one, vec![entry(&one, A, TOKEN)]);
        for legacy in [bytes(cred(A, TOKEN)), b"not json".to_vec()] {
            let m = migrate(Some(&legacy), Some(&stored), &id(2)).unwrap();
            assert!(!m.write && m.delete_legacy);
            assert_eq!(m.envelope.credential(&one), Some(&cred(A, TOKEN)));
        }
    }

    #[test]
    fn migration_refuses_inputs_it_cannot_read() {
        let good = bytes(cred(A, TOKEN));
        let future = bytes(json!({ "version": VERSION + 1, "active": null, "hosts": [] }));
        let cases = [
            (
                Some(good.clone()),
                Some(future),
                Error::UnknownVersion(VERSION + 1),
            ),
            (
                Some(good.clone()),
                Some(b"not json".to_vec()),
                Error::InvalidJson,
            ),
            (Some(b"not json".to_vec()), None, Error::InvalidJson),
            (
                Some(bytes(json!({ "origin": A }))),
                None,
                Error::InvalidCredential,
            ),
            (
                Some(bytes(cred("https://alpha.example.com", TOKEN))),
                None,
                Error::InvalidOrigin,
            ),
        ];
        for (legacy, stored, expected) in cases {
            assert_eq!(
                migrate(legacy.as_deref(), stored.as_deref(), &id(1)).unwrap_err(),
                expected
            );
        }
        assert_eq!(
            migrate(Some(&good), None, "SHORT").unwrap_err(),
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
                order: Vec::new(),
            }
        }
    }

    impl Storage for Memory {
        fn envelope(&mut self) -> io::Result<Option<Vec<u8>>> {
            Ok(self.envelope.clone())
        }

        fn legacy(&mut self) -> io::Result<Option<Vec<u8>>> {
            Ok(self.legacy.clone())
        }

        fn write(&mut self, bytes: &[u8]) -> io::Result<()> {
            self.order.push("write");
            if self.fail_write {
                return Err(io::Error::other("synthetic write failure"));
            }
            self.writes += 1;
            self.envelope = Some(bytes.to_vec());
            Ok(())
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

    #[test]
    fn load_writes_the_envelope_before_deleting_the_legacy_record() {
        let one = id(1);
        let mut storage = Memory::new(None, legacy());
        assert_eq!(load(&mut storage, &one).unwrap(), Some(cred(A, TOKEN)));
        assert_eq!(storage.order, ["write", "delete_legacy"]);
        assert!(storage.legacy.is_none());
        let envelope = Envelope::decode(storage.envelope.as_deref().unwrap()).unwrap();
        assert_eq!(envelope.active_pairing(), Some(one.as_str()));
    }

    #[test]
    fn load_never_overwrites_an_unreadable_envelope() {
        let mut storage = Memory::new(Some(b"not json".to_vec()), legacy());
        assert!(load(&mut storage, &id(1)).is_err());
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
        assert_eq!(load(&mut storage, &id(2)).unwrap(), Some(cred(A, TOKEN)));
        assert!(storage.legacy.is_some());
        assert_eq!(storage.writes, 0);

        storage.fail_delete = false;
        assert_eq!(load(&mut storage, &id(2)).unwrap(), Some(cred(A, TOKEN)));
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
        save(&mut storage, &two, cred(A, "new")).unwrap();
        let envelope = Envelope::decode(storage.envelope.as_deref().unwrap()).unwrap();
        assert_eq!(envelope.active_pairing(), Some(one.as_str()));
        assert_eq!(envelope.credential(&one), Some(&cred(A, "new")));
        assert!(envelope.credential(&two).is_none());

        let mut storage = Memory::new(Some(stored(&one, vec![entry(&one, A, TOKEN)])), None);
        save(&mut storage, &two, cred(B, "second")).unwrap();
        let envelope = Envelope::decode(storage.envelope.as_deref().unwrap()).unwrap();
        assert_eq!(envelope.active_pairing(), Some(two.as_str()));
        assert_eq!(envelope.credential(&one), Some(&cred(A, TOKEN)));
    }

    #[test]
    fn save_never_overwrites_an_unreadable_envelope() {
        let mut storage = Memory::new(Some(b"not json".to_vec()), legacy());
        assert!(save(&mut storage, &id(1), cred(A, TOKEN)).is_err());
        assert_eq!(storage.envelope.as_deref(), Some(b"not json".as_slice()));
        assert_eq!(storage.writes, 0);
        assert!(storage.legacy.is_some());
    }

    #[test]
    fn save_deletes_the_legacy_record_only_after_a_durable_write() {
        let mut storage = Memory::new(None, Some(bytes(cred(B, "legacy"))));
        storage.fail_write = true;
        assert!(save(&mut storage, &id(1), cred(A, TOKEN)).is_err());
        assert!(storage.legacy.is_some());
        assert_eq!(storage.deletes, 0);

        storage.fail_write = false;
        save(&mut storage, &id(1), cred(A, TOKEN)).unwrap();
        assert!(storage.legacy.is_none());
        assert_eq!(storage.order, ["write", "write", "delete_legacy"]);
    }

    #[test]
    fn clear_writes_an_empty_authoritative_envelope() {
        let one = id(1);
        let mut storage = Memory::new(Some(stored(&one, vec![entry(&one, A, TOKEN)])), legacy());
        clear(&mut storage).unwrap();
        assert!(storage.legacy.is_none());
        assert_eq!(storage.writes, 1);
        let envelope = Envelope::decode(storage.envelope.as_deref().unwrap()).unwrap();
        assert!(envelope.active_pairing().is_none());
        assert_eq!(load(&mut storage, &id(2)).unwrap(), None);
    }

    #[test]
    fn clear_with_only_a_legacy_record_cannot_be_undone_by_migration() {
        let mut storage = Memory::new(None, legacy());
        clear(&mut storage).unwrap();
        assert!(storage.legacy.is_none());
        assert_eq!(load(&mut storage, &id(1)).unwrap(), None);
    }

    #[test]
    fn clear_refuses_an_unreadable_envelope_and_does_nothing_when_empty() {
        let mut storage = Memory::new(Some(b"not json".to_vec()), legacy());
        assert!(clear(&mut storage).is_err());
        assert_eq!(storage.envelope.as_deref(), Some(b"not json".as_slice()));
        assert_eq!(storage.writes, 0);
        assert!(storage.legacy.is_some());

        let mut empty = Memory::new(None, None);
        clear(&mut empty).unwrap();
        assert_eq!(empty.writes, 0);
    }
}
