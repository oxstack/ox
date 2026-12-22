//! Addresses for session alerts this host sent to a paired phone.
//!
//! A notification stays in the phone's list long after its delivery deadline,
//! so an address is kept for days and survives a host restart. The file holds
//! project paths and thread IDs: it is owner-only and never leaves the host.

use super::InstallationId;
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD as B64};
use ox_desk_core::host_protocol::Scope;
use ring::rand::{SecureRandom, SystemRandom};
use serde::{Deserialize, Serialize};
use std::{
    collections::VecDeque,
    io::{self, Read as _},
    os::unix::fs::{MetadataExt as _, OpenOptionsExt as _},
    path::{Path, PathBuf},
    time::Duration,
};

/// Distinguishes references with a host lookup from older session alert IDs.
const PREFIX: &str = "s1_";
const CAPACITY: usize = 2048;
/// How long a tap can still find the session behind its alert.
pub(crate) const LOOKUP_TTL: Duration = Duration::from_secs(7 * 24 * 60 * 60);
const FILE_NAME: &str = "session-alerts.json";
const MAX_FILE_BYTES: u64 = 16 * 1024 * 1024;

pub(crate) fn new_reference() -> Option<String> {
    let mut bytes = [0u8; 32];
    SystemRandom::new().fill(&mut bytes).ok()?;
    Some(format!("{PREFIX}{}", B64.encode(bytes)))
}

pub(crate) fn reference_suffix(reference: &str) -> Option<&str> {
    reference
        .strip_prefix(PREFIX)
        .filter(|suffix| crate::approval_ref::is_ref(suffix))
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Target {
    pub(crate) scope: Scope,
    pub(crate) thread: String,
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Sent {
    pub(crate) target: Target,
    #[serde(with = "installation")]
    pub(crate) installation: InstallationId,
    pub(crate) lookup_until: i64,
}

mod installation {
    use super::InstallationId;
    use serde::{Deserialize as _, Deserializer, Serializer, de::Error as _};

    pub(super) fn serialize<S: Serializer>(id: &InstallationId, out: S) -> Result<S::Ok, S::Error> {
        out.serialize_str(&id.0)
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(
        input: D,
    ) -> Result<InstallationId, D::Error> {
        InstallationId::new(&String::deserialize(input)?)
            .map_err(|_| D::Error::custom("invalid installation id"))
    }
}

/// `(device, reference, address)`, oldest first.
type Entries = VecDeque<(String, String, Sent)>;

#[derive(Default)]
pub(crate) struct Cache {
    entries: Entries,
    /// Where the entries are kept. `None` keeps them in memory only.
    path: Option<PathBuf>,
}

impl Cache {
    /// Continue from the addresses an earlier host process kept in `dir`. An
    /// unreadable file only means that its alerts no longer open a session.
    pub(crate) fn load(dir: &Path) -> Self {
        let path = dir.join(FILE_NAME);
        let entries = read(&path).unwrap_or_else(|error| {
            eprintln!("ox: could not read session alert addresses: {error}");
            Entries::new()
        });
        Self {
            entries,
            path: Some(path),
        }
    }

    pub(crate) fn remember(&mut self, device: String, reference: String, sent: Sent, now: i64) {
        self.entries
            .retain(|(_, _, entry)| entry.lookup_until > now);
        if self.entries.len() >= CAPACITY {
            self.entries.pop_front();
        }
        self.entries.push_back((device, reference, sent));
        self.save();
    }

    pub(crate) fn get(&self, device: &str, reference: &str, now: i64) -> Option<&Sent> {
        self.entries
            .iter()
            .rev()
            .find(|(owner, id, sent)| owner == device && id == reference && sent.lookup_until > now)
            .map(|(_, _, sent)| sent)
    }

    /// Drop the addresses of a phone that is no longer paired.
    pub(crate) fn forget(&mut self, device: &str) {
        let before = self.entries.len();
        self.entries.retain(|(owner, _, _)| owner != device);
        if self.entries.len() != before {
            self.save();
        }
    }

    /// A failed write costs a tap after the next restart, never the alert.
    fn save(&self) {
        let Some(path) = &self.path else { return };
        if let Err(error) = write(path, &self.entries) {
            eprintln!("ox: could not keep session alert addresses: {error}");
        }
    }
}

fn read(path: &Path) -> io::Result<Entries> {
    let file = match std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Entries::new()),
        Err(error) => return Err(error),
    };
    let metadata = file.metadata()?;
    if !metadata.is_file()
        || metadata.uid() != unsafe { libc::geteuid() }
        || metadata.mode() & 0o077 != 0
        || metadata.len() > MAX_FILE_BYTES
    {
        return Err(io::Error::other("unsafe file"));
    }
    let mut bytes = Vec::new();
    file.take(MAX_FILE_BYTES).read_to_end(&mut bytes)?;
    let mut entries: Entries = serde_json::from_slice(&bytes)?;
    entries.drain(..entries.len().saturating_sub(CAPACITY));
    Ok(entries)
}

fn write(path: &Path, entries: &Entries) -> io::Result<()> {
    let dir = path
        .parent()
        .ok_or_else(|| io::Error::other("no state directory"))?;
    // A temporary file is created owner-only.
    let mut file = tempfile::NamedTempFile::new_in(dir)?;
    serde_json::to_writer(io::BufWriter::new(file.as_file_mut()), entries)?;
    file.persist(path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ox_desk_core::runtime::{Billing, Route, Runtime};

    fn sent(lookup_until: i64) -> Sent {
        Sent {
            target: Target {
                scope: Scope {
                    project: "/fixture/project".into(),
                    route: Route {
                        runtime: Runtime::Codex,
                        billing: Billing::Subscription,
                    },
                },
                thread: "thread".into(),
            },
            installation: InstallationId::new("fixture-installation").unwrap(),
            lookup_until,
        }
    }

    #[test]
    fn routing_references_are_distinct_and_compatible_with_the_relay() {
        let first = new_reference().unwrap();
        let second = new_reference().unwrap();
        assert_ne!(first, second);
        assert!(super::super::EventRef::new(&first).is_ok());
        assert!(reference_suffix(&first).is_some());
        assert!(reference_suffix(&first[3..]).is_none());
        assert!(reference_suffix("s1_short").is_none());
    }

    #[test]
    fn cache_is_recipient_bound_and_expires_at_the_deadline() {
        let mut cache = Cache::default();
        cache.remember("first".into(), "reference".into(), sent(10), 0);
        assert!(cache.get("other", "reference", 5).is_none());
        assert!(cache.get("first", "other", 5).is_none());
        assert!(cache.get("first", "reference", 9).is_some());
        assert!(cache.get("first", "reference", 10).is_none());
    }

    #[test]
    fn cache_evicts_the_oldest_address_when_full() {
        let mut cache = Cache::default();
        for index in 0..=CAPACITY {
            cache.remember("phone".into(), index.to_string(), sent(10), 0);
        }
        assert!(cache.get("phone", "0", 0).is_none());
        assert!(cache.get("phone", "1", 0).is_some());
        assert_eq!(cache.entries.len(), CAPACITY);
    }

    #[test]
    fn addresses_survive_a_restart_until_the_phone_is_unpaired() {
        let dir = tempfile::tempdir().unwrap();
        let mut cache = Cache::load(dir.path());
        cache.remember("phone".into(), "one".into(), sent(10), 0);
        cache.remember("tablet".into(), "two".into(), sent(10), 0);
        let mode = std::fs::metadata(dir.path().join(FILE_NAME))
            .unwrap()
            .mode();
        assert_eq!(mode & 0o777, 0o600);

        let mut restarted = Cache::load(dir.path());
        let kept = restarted.get("phone", "one", 5).unwrap();
        assert_eq!(kept.target.thread, "thread");
        assert!(kept.installation == InstallationId::new("fixture-installation").unwrap());
        assert!(restarted.get("phone", "one", 10).is_none());
        restarted.forget("phone");

        let restarted = Cache::load(dir.path());
        assert!(restarted.get("phone", "one", 5).is_none());
        assert!(restarted.get("tablet", "two", 5).is_some());
    }

    #[test]
    fn an_unreadable_file_starts_empty_and_is_replaced() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(FILE_NAME), "not json").unwrap();
        let mut cache = Cache::load(dir.path());
        assert!(cache.get("phone", "one", 0).is_none());
        cache.remember("phone".into(), "one".into(), sent(10), 0);
        assert!(Cache::load(dir.path()).get("phone", "one", 5).is_some());
    }
}
