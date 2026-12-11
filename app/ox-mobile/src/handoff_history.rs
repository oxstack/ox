//! Handoff history broker keys and receipts for OX Mobile.
//!
//! Mirrors OX Desktop's `platform/host_client/history.rs`: each paired host
//! gets its own 64-hex-char broker secret (protected on disk), and each
//! cross-host transfer initiated by this phone records a receipt binding the
//! source pairing, destination pairing, and scope so the phone only relays
//! `ReadHandoffPage` requests for transfers it initiated with those exact
//! pairings.

use ox_desk_core::{
    handoff::{HandoffStart, HandoffTransfer},
    host_protocol::Scope,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    fs,
    io::{self, Read as _, Seek as _, Write as _},
    path::{Path, PathBuf},
};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Pairing {
    pub host: String,
    pub device: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Receipt {
    pub sender: Pairing,
    /// Local credential store reference used to open `sender`.
    pub sender_pairing: String,
    pub recipient: Pairing,
    /// Local credential store reference used to open `recipient` so this phone
    /// can keep a history broker connected for it even after switching hosts.
    #[serde(default)]
    pub recipient_pairing: String,
    pub scope: Scope,
}

fn broker_file(dir: &Path, pairing_id: &str) -> PathBuf {
    dir.join("handoff-brokers")
        .join(format!("{:x}", Sha256::digest(pairing_id.as_bytes())))
}

fn receipt_file(dir: &Path, transfer_id: &str) -> io::Result<PathBuf> {
    let id = uuid::Uuid::parse_str(transfer_id).map_err(io::Error::other)?;
    Ok(dir.join("handoff-sources").join(format!("{id}.json")))
}

fn is_valid_key(key: &str) -> bool {
    key.len() == 64 && key.bytes().all(|b| b.is_ascii_hexdigit())
}

fn generate_key() -> String {
    let mut bytes = [0u8; 32];
    bytes[..16].copy_from_slice(uuid::Uuid::new_v4().as_bytes());
    bytes[16..].copy_from_slice(uuid::Uuid::new_v4().as_bytes());
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Read or create the per-pairing 64-hex-char secret used for
/// `Client::WatchHandoffReads` and `Client::ReadHandoffPage`.
pub(crate) fn broker_key(dir: &Path, pairing_id: &str) -> io::Result<String> {
    let file = broker_file(dir, pairing_id);
    if let Ok(key) = fs::read_to_string(&file) {
        let trimmed = key.trim();
        if is_valid_key(trimmed) {
            return Ok(trimmed.to_owned());
        }
    }
    let parent = file
        .parent()
        .ok_or_else(|| io::Error::other("Invalid handoff broker directory."))?;
    fs::create_dir_all(parent)?;
    let key = generate_key();
    let tmp = parent.join(format!(".broker-{}.tmp", uuid::Uuid::new_v4()));
    let write_result = (|| -> io::Result<()> {
        let mut handle = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)?;
        handle.write_all(key.as_bytes())?;
        handle.sync_all()?;
        Ok(())
    })();
    if let Err(err) = write_result {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }
    match fs::hard_link(&tmp, &file) {
        Ok(()) => {
            let _ = fs::remove_file(&tmp);
            Ok(key)
        }
        Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {
            let _ = fs::remove_file(&tmp);
            let existing = fs::read_to_string(&file)?;
            let trimmed = existing.trim();
            if is_valid_key(trimmed) {
                Ok(trimmed.to_owned())
            } else {
                Err(io::Error::other("Corrupt handoff broker key."))
            }
        }
        Err(_) => {
            // Fallback for filesystems without hard links.
            fs::rename(&tmp, &file)?;
            Ok(key)
        }
    }
}

/// The SHA-256 digest of `broker_key(dir, pairing_id)` placed into
/// `HandoffSource.history_broker` and matched by `ox-host`'s `Relays::watch`.
pub(crate) fn binding(dir: &Path, pairing_id: &str) -> io::Result<String> {
    Ok(format!(
        "{:x}",
        Sha256::digest(broker_key(dir, pairing_id)?.as_bytes())
    ))
}

/// Build the deterministic key identifying one exact cross-host handoff
/// request, matching Desktop's `PendingTransfer` key.
pub(crate) fn pending_transfer_key(
    source_device: &str,
    target_device: &str,
    source_scope: &Scope,
    start: &HandoffStart,
    target_host_id: &str,
    target_scope: &Scope,
) -> io::Result<String> {
    serde_json::to_string(&(
        source_device,
        target_device,
        source_scope,
        start,
        target_host_id,
        target_scope,
    ))
    .map_err(io::Error::other)
}

/// On-disk reservation of a cross-host handoff UUID, locked while an attempt is
/// running and kept across uncertain transport failures so retrying the same
/// request reconnects to the existing transfer via `InspectHandoffTarget`.
pub(crate) struct PendingTransfer {
    path: PathBuf,
    id: String,
    _lock: fs::File,
}

impl PendingTransfer {
    pub(crate) fn reserve(dir: &Path, key: &str) -> io::Result<Self> {
        #[cfg(unix)]
        use std::os::unix::fs::OpenOptionsExt as _;

        let pending_dir = dir.join("pending-handoffs");
        fs::create_dir_all(&pending_dir)?;
        let path = pending_dir.join(format!("{:x}", Sha256::digest(key.as_bytes())));
        let mut options = fs::File::options();
        options.create(true).truncate(false).read(true).write(true);
        #[cfg(unix)]
        options.mode(0o600);
        let mut file = options.open(&path)?;
        match file.try_lock() {
            Ok(()) => (),
            Err(fs::TryLockError::WouldBlock) => {
                return Err(io::Error::other("This handoff is already starting."));
            }
            Err(fs::TryLockError::Error(err)) => return Err(err),
        }
        let mut existing = String::new();
        file.read_to_string(&mut existing)?;
        let trimmed = existing.trim();
        let id = if uuid::Uuid::parse_str(trimmed).is_ok() {
            trimmed.to_owned()
        } else {
            let fresh = crate::handoff::new_transfer_id();
            file.rewind()?;
            file.set_len(0)?;
            file.write_all(fresh.as_bytes())?;
            file.sync_all()?;
            fresh
        };
        Ok(Self {
            path,
            id,
            _lock: file,
        })
    }

    pub(crate) fn id(&self) -> &str {
        &self.id
    }

    #[cfg_attr(not(any(target_os = "ios", target_os = "android")), allow(dead_code))]
    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    pub(crate) fn finish(self) -> io::Result<()> {
        match fs::remove_file(&self.path) {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(err) => Err(err),
        }
    }
}

/// Persist the receipt for a cross-host handoff initiated by this phone.
/// Retrying the exact same transfer validates that the existing receipt matches.
pub(crate) fn record(
    dir: &Path,
    sender_pairing: &str,
    sender_identity: &str,
    recipient_pairing: &str,
    recipient_identity: &str,
    expected_source_host: Option<&str>,
    packet: &HandoffTransfer,
) -> io::Result<PathBuf> {
    let src = packet
        .source
        .host
        .as_ref()
        .ok_or_else(|| io::Error::other("Missing source host."))?;
    if expected_source_host.is_some_and(|id| id != src.id) {
        return Err(io::Error::other("The source host identity changed."));
    }
    let receipt = Receipt {
        sender: Pairing {
            host: src.id.clone(),
            device: sender_identity.to_owned(),
        },
        sender_pairing: sender_pairing.to_owned(),
        recipient: Pairing {
            host: packet.target_host.clone(),
            device: recipient_identity.to_owned(),
        },
        recipient_pairing: recipient_pairing.to_owned(),
        scope: packet.source.scope.clone(),
    };
    let file = receipt_file(dir, &packet.id)?;
    match fs::File::open(&file) {
        Ok(old) => {
            let old: Receipt = serde_json::from_reader(io::BufReader::new(old))?;
            if old.sender != receipt.sender
                || old.recipient != receipt.recipient
                || old.scope != receipt.scope
            {
                return Err(io::Error::other(
                    "This handoff was started with another pairing or conversation.",
                ));
            }
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            ox_desk_core::state_file::write_json(&file, &receipt)?;
        }
        Err(err) => return Err(err),
    }
    Ok(file)
}

/// Load and verify the receipt for an incoming `Server::RelayHandoffRead`
/// before forwarding `Client::ReadHandoffPage` to the source host.
pub(crate) fn load_receipt(
    dir: &Path,
    transfer_id: &str,
    target_host: &str,
    recipient_identity: &str,
) -> io::Result<Receipt> {
    let file = fs::File::open(receipt_file(dir, transfer_id)?)?;
    let saved: Receipt = serde_json::from_reader(io::BufReader::new(file))?;
    if saved.recipient.host != target_host || saved.recipient.device != recipient_identity {
        return Err(io::Error::other("The receiving host pairing has changed."));
    }
    Ok(saved)
}

#[cfg_attr(not(any(target_os = "ios", target_os = "android")), allow(dead_code))]
pub(crate) fn broker_key_path(dir: &Path, pairing_id: &str) -> PathBuf {
    broker_file(dir, pairing_id)
}

/// Return every distinct local recipient pairing reference with an outstanding
/// handoff receipt on disk so the phone keeps their history brokers connected
/// even after switching to another paired host.
pub(crate) fn recipient_pairings(dir: &Path) -> BTreeSet<String> {
    let mut pairings = BTreeSet::new();
    let Ok(entries) = fs::read_dir(dir.join("handoff-sources")) else {
        return pairings;
    };
    for entry in entries.flatten() {
        let Ok(file) = fs::File::open(entry.path()) else {
            continue;
        };
        let Ok(receipt) = serde_json::from_reader::<_, Receipt>(io::BufReader::new(file)) else {
            continue;
        };
        if !receipt.recipient_pairing.is_empty() {
            pairings.insert(receipt.recipient_pairing);
        }
    }
    pairings
}

/// Delete stored receipts that reference `removed_pairing` as sender or
/// recipient so removing a host stops maintaining a history broker for it.
pub(crate) fn prune_for_pairing(dir: &Path, removed_pairing: &str) {
    let Ok(entries) = fs::read_dir(dir.join("handoff-sources")) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(file) = fs::File::open(entry.path()) else {
            continue;
        };
        let Ok(receipt) = serde_json::from_reader::<_, Receipt>(io::BufReader::new(file)) else {
            continue;
        };
        if receipt.sender_pairing == removed_pairing || receipt.recipient_pairing == removed_pairing
        {
            let _ = fs::remove_file(entry.path());
        }
    }
}

/// Remove all stored handoff receipts, broker keys, and pending transfer locks
/// on a full pairing reset.
pub(crate) fn clear_all(dir: &Path) {
    for subdir in ["handoff-sources", "handoff-brokers", "pending-handoffs"] {
        let _ = fs::remove_dir_all(dir.join(subdir));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ox_desk_core::{
        handoff::{HandoffSource, HandoffStart, SelectionRefs, SourceHost},
        modes::{Decision, ModeRequest},
        runtime::Runtime,
    };
    use std::path::PathBuf;

    fn sample_packet(id: &str, target_host: &str) -> HandoffTransfer {
        let route = Runtime::Claude.route(None);
        let scope = Scope {
            project: PathBuf::from("/repo"),
            route: Runtime::Codex.route(None),
        };
        HandoffTransfer {
            id: id.into(),
            target_host: target_host.into(),
            repository: "git@example.test:org/repo".into(),
            start: HandoffStart {
                host: None,
                source: "thread-1".into(),
                runtime: route.runtime,
                model: None,
                mode: ModeRequest::Inherit,
                request: "continue".into(),
                yolo_confirmed: false,
            },
            source: HandoffSource {
                history_broker: None,
                host: Some(SourceHost {
                    id: "host-a".into(),
                    name: "Laptop".into(),
                }),
                scope,
                session: "thread-1".into(),
                native: None,
                title: "Fix bug".into(),
                runtime: Runtime::Codex,
                route: Runtime::Codex.route(None),
                source_access: None,
                source_level: None,
                decision: Decision::Inherited,
                selection: SelectionRefs::default(),
            },
            carried: Vec::new(),
            child_ceiling: None,
        }
    }

    #[test]
    fn broker_key_is_persistent_64_hex_and_binding_matches_host_sha256() {
        let dir = tempfile::tempdir().unwrap();
        let key_a = broker_key(dir.path(), "pair-a").unwrap();
        assert_eq!(key_a.len(), 64);
        assert!(key_a.bytes().all(|b| b.is_ascii_hexdigit()));
        assert_eq!(broker_key(dir.path(), "pair-a").unwrap(), key_a);

        let key_b = broker_key(dir.path(), "pair-b").unwrap();
        assert_ne!(key_a, key_b);

        let digest = binding(dir.path(), "pair-a").unwrap();
        assert_eq!(digest, format!("{:x}", Sha256::digest(key_a.as_bytes())));
    }

    #[test]
    fn receipt_records_allows_idempotent_retry_and_enforces_recipient_binding() {
        let dir = tempfile::tempdir().unwrap();
        let id = uuid::Uuid::new_v4().to_string();
        let packet = sample_packet(&id, "host-b");

        let path = record(
            dir.path(),
            "local-a",
            "dev-a",
            "local-b",
            "dev-b",
            Some("host-a"),
            &packet,
        )
        .unwrap();
        assert!(path.exists());

        // Retrying the exact same transfer succeeds idempotently.
        assert!(
            record(
                dir.path(),
                "local-a",
                "dev-a",
                "local-b",
                "dev-b",
                Some("host-a"),
                &packet,
            )
            .is_ok()
        );

        // Source host identity mismatch is refused.
        assert!(
            record(
                dir.path(),
                "local-a",
                "dev-a",
                "local-b",
                "dev-b",
                Some("host-other"),
                &packet,
            )
            .is_err()
        );

        // Reusing the transfer id for a different target or sender is refused.
        assert!(
            record(
                dir.path(),
                "local-a",
                "dev-other",
                "local-b",
                "dev-b",
                Some("host-a"),
                &packet,
            )
            .is_err()
        );

        let loaded = load_receipt(dir.path(), &id, "host-b", "dev-b").unwrap();
        assert_eq!(loaded.sender_pairing, "local-a");
        assert_eq!(loaded.recipient_pairing, "local-b");
        assert_eq!(loaded.sender.host, "host-a");
        assert_eq!(loaded.sender.device, "dev-a");
        assert_eq!(loaded.recipient.host, "host-b");
        assert_eq!(loaded.recipient.device, "dev-b");

        // Wrong recipient host or device identity is rejected.
        assert!(load_receipt(dir.path(), &id, "host-other", "dev-b").is_err());
        assert!(load_receipt(dir.path(), &id, "host-b", "dev-other").is_err());
        // Non-UUID transfer id is rejected.
        assert!(load_receipt(dir.path(), "../escape", "host-b", "dev-b").is_err());
    }

    #[test]
    fn pending_transfer_reuses_id_across_uncertain_failure_locks_concurrent_and_clears_on_finish() {
        let dir = tempfile::tempdir().unwrap();
        let source_scope = Scope {
            project: PathBuf::from("/repo"),
            route: Runtime::Codex.route(None),
        };
        let target_scope = Scope {
            project: PathBuf::from("/remote/repo"),
            route: Runtime::Claude.route(None),
        };
        let start = HandoffStart {
            host: None,
            source: "thread-1".into(),
            runtime: Runtime::Claude,
            model: None,
            mode: ModeRequest::Inherit,
            request: "ship it".into(),
            yolo_confirmed: false,
        };
        let key = pending_transfer_key(
            "dev-a",
            "dev-b",
            &source_scope,
            &start,
            "host-b",
            &target_scope,
        )
        .unwrap();

        let first = PendingTransfer::reserve(dir.path(), &key).unwrap();
        let id1 = first.id().to_owned();
        assert!(uuid::Uuid::parse_str(&id1).is_ok());

        // Concurrent attempt for the same request is rejected while locked.
        assert!(PendingTransfer::reserve(dir.path(), &key).is_err());

        // Dropping without finish (e.g. uncertain network drop) preserves the same UUID.
        drop(first);
        let retry = PendingTransfer::reserve(dir.path(), &key).unwrap();
        assert_eq!(retry.id(), id1);

        // Changing the request produces a distinct key and fresh UUID.
        let mut changed_start = start.clone();
        changed_start.request = "different request".into();
        let changed_key = pending_transfer_key(
            "dev-a",
            "dev-b",
            &source_scope,
            &changed_start,
            "host-b",
            &target_scope,
        )
        .unwrap();
        assert_ne!(changed_key, key);
        let other = PendingTransfer::reserve(dir.path(), &changed_key).unwrap();
        assert_ne!(other.id(), id1);
        other.finish().unwrap();

        // Finishing clears the reservation so a later identical handoff gets a fresh UUID.
        retry.finish().unwrap();
        let after_finish = PendingTransfer::reserve(dir.path(), &key).unwrap();
        assert_ne!(after_finish.id(), id1);
        after_finish.finish().unwrap();
    }

    #[test]
    fn recipient_pairings_tracks_outstanding_receipts_and_prunes_removed_hosts() {
        let dir = tempfile::tempdir().unwrap();
        assert!(recipient_pairings(dir.path()).is_empty());

        let id1 = uuid::Uuid::new_v4().to_string();
        let id2 = uuid::Uuid::new_v4().to_string();
        let p1 = sample_packet(&id1, "host-b");
        let p2 = sample_packet(&id2, "host-c");
        record(
            dir.path(),
            "local-a",
            "dev-a",
            "local-b",
            "dev-b",
            Some("host-a"),
            &p1,
        )
        .unwrap();
        record(
            dir.path(),
            "local-a",
            "dev-a",
            "local-c",
            "dev-c",
            Some("host-a"),
            &p2,
        )
        .unwrap();

        let recipients = recipient_pairings(dir.path());
        assert_eq!(
            recipients,
            BTreeSet::from(["local-b".to_owned(), "local-c".to_owned()])
        );

        // Removing local-b prunes only its receipt; local-c stays active.
        prune_for_pairing(dir.path(), "local-b");
        assert_eq!(
            recipient_pairings(dir.path()),
            BTreeSet::from(["local-c".to_owned()])
        );

        // Removing the sender local-a also prunes receipts originating from it.
        prune_for_pairing(dir.path(), "local-a");
        assert!(recipient_pairings(dir.path()).is_empty());

        // Full reset clears receipts, broker keys, and pending reservations.
        let _ = broker_key(dir.path(), "dev-a").unwrap();
        record(
            dir.path(),
            "local-a",
            "dev-a",
            "local-b",
            "dev-b",
            Some("host-a"),
            &p1,
        )
        .unwrap();
        clear_all(dir.path());
        assert!(recipient_pairings(dir.path()).is_empty());
        assert!(!dir.path().join("handoff-brokers").exists());
    }
}
