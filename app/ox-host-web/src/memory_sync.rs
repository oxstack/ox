//! Authenticated memory synchronization between linked hosts (`/api/memory/sync`).
//!
//! Uses the same Ed25519 device proof as `linked_jobs`, plus a separate
//! receiver-side `may_sync_memory` grant. New links start with it on and the
//! receiving host can turn it off per link. `Sensitivity::LocalOnly` records
//! are never exported or accepted across hosts.

use crate::{
    paired_hosts::valid_id,
    server::{App, Proof, paired_identity},
};
use axum::{
    Json,
    extract::State as Extract,
    http::{HeaderMap, StatusCode},
};
use ox_memory::{MemoryEntry, MemoryStore, MergeStats};
use serde::{Deserialize, Serialize};
use std::{io, path::Path};

/// Maximum entries accepted in a single sync request.
pub const MAX_SYNC_ENTRIES: usize = 500;
/// Maximum HTTP body size for `/api/memory/sync` (512 KiB).
pub const MAX_SYNC_BODY_BYTES: usize = 512 * 1024;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SyncRequest {
    pub source: String,
    pub target: String,
    pub request_id: String,
    /// Monotonic local sequence cursor previously returned by `target`.
    #[serde(default)]
    pub since_seq: u64,
    /// Caller's non-`LocalOnly` delta to merge into `target`.
    #[serde(default)]
    pub entries: Vec<MemoryEntry>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct SyncResponse {
    pub latest_seq: u64,
    #[serde(default)]
    pub has_more: bool,
    pub entries: Vec<MemoryEntry>,
    pub stats: MergeStats,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Envelope {
    request: String,
    proof: Proof,
}

pub(crate) async fn handle(
    Extract(app): Extract<App>,
    headers: HeaderMap,
    Json(body): Json<Envelope>,
) -> Result<Json<SyncResponse>, StatusCode> {
    let device = paired_identity(&app, &headers)?;
    let request: SyncRequest =
        serde_json::from_str(&body.request).map_err(|_| StatusCode::BAD_REQUEST)?;
    if !valid_id(&request.request_id) || request.entries.len() > MAX_SYNC_ENTRIES {
        return Err(StatusCode::BAD_REQUEST);
    }

    let memory_path = {
        let mut state = app.state.lock().unwrap();
        // The `may_sync_memory` grant and the source binding are both
        // checked while holding the state lock, so a concurrent revoke or grant
        // edit is serialized with authorization.
        if !state.prove_worker(
            &device,
            &body.proof.nonce,
            &body.proof.signature,
            &body.request,
        ) || !sync_granted(state.worker_grant(&device), &request.source)
            || state
                .host_id()
                .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?
                != request.target
        {
            return Err(StatusCode::FORBIDDEN);
        }
        state.memory_path()
    };

    let slot = app
        .slots
        .try_acquire_owned()
        .map_err(|_| StatusCode::TOO_MANY_REQUESTS)?;

    let response = tokio::task::spawn_blocking(move || {
        let _slot = slot;
        apply_sync(&memory_path, &request)
    })
    .await
    .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;

    Ok(Json(response))
}

/// A worker link is consent to launch workers, not consent to exchange
/// memories. The receiving host must have granted memory sync for this exact
/// source host; links paired before the grant existed read as `false`.
fn sync_granted(grant: Option<&crate::admin::WorkerGrant>, source: &str) -> bool {
    grant.is_some_and(|g| g.may_sync_memory && g.source == source)
}

/// Apply an incoming sync request against `memory_path` and return the peer delta.
pub fn apply_sync(memory_path: &Path, request: &SyncRequest) -> Result<SyncResponse, String> {
    apply_sync_bounded(memory_path, request, MAX_SYNC_ENTRIES)
}

/// True when two memory records carry the exact same replicated state
/// (ignoring the store-local `seq`). Used to avoid echoing a peer's own
/// entries back to it while still returning newer LWW winners or raised
/// sensitivity levels.
fn same_synced_entry(a: &MemoryEntry, b: &MemoryEntry) -> bool {
    a.id == b.id
        && a.updated_at_ms == b.updated_at_ms
        && a.source_host == b.source_host
        && a.deleted == b.deleted
        && a.scope == b.scope
        && a.kind == b.kind
        && a.sensitivity == b.sensitivity
        && a.created_at_ms == b.created_at_ms
        && (a.deleted
            || (a.text == b.text
                && a.tags == b.tags
                && a.pin == b.pin
                && a.source_run == b.source_run
                && a.verified_at == b.verified_at
                && a.verified_host == b.verified_host
                && a.applies_to_capability == b.applies_to_capability
                && a.stale_reason == b.stale_reason
                && a.stale_since == b.stale_since
                && a.cleared_provenance == b.cleared_provenance
                && a.extra == b.extra))
}

fn apply_sync_bounded(
    memory_path: &Path,
    request: &SyncRequest,
    max_entries: usize,
) -> Result<SyncResponse, String> {
    let store = MemoryStore::open(memory_path);
    let stats = store
        .merge_remote(&request.entries)
        .map_err(|e| e.to_string())?;
    let (mut entries, store_seq) = store
        .export_peer_since(request.since_seq)
        .map_err(|e| e.to_string())?;
    if !request.entries.is_empty() && !entries.is_empty() {
        let mut incoming: std::collections::HashMap<&str, Vec<&MemoryEntry>> =
            std::collections::HashMap::with_capacity(request.entries.len());
        for entry in &request.entries {
            incoming.entry(entry.id.as_str()).or_default().push(entry);
        }
        entries.retain(|entry| {
            !incoming
                .get(entry.id.as_str())
                .is_some_and(|sent| sent.iter().any(|s| same_synced_entry(entry, s)))
        });
    }
    let has_more = entries.len() > max_entries;
    if has_more {
        entries.truncate(max_entries);
    }
    let latest_seq = if has_more {
        entries.last().map_or(request.since_seq, |e| e.seq)
    } else {
        store_seq
    };
    Ok(SyncResponse {
        latest_seq,
        has_more,
        entries,
        stats,
    })
}

/// Send a signed memory sync request to a paired worker host.
pub fn send(
    host: &crate::paired_hosts::SavedHost,
    request: &SyncRequest,
) -> io::Result<SyncResponse> {
    if request.target != host.id {
        return Err(io::Error::other(
            "The memory sync request belongs to another host.",
        ));
    }
    let client = host.client()?;
    crate::client::runtime()?.block_on(async {
        let payload = serde_json::to_string(request)?;
        let proof = client.proof("worker", Some(&payload)).await?;
        let result = client
            .post(
                "memory/sync",
                serde_json::json!({"request": payload, "proof": proof}),
                "Worker link was revoked or is no longer valid.",
                std::time::Duration::from_secs(30),
            )
            .await?;
        Ok(serde_json::from_value(result)?)
    })
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct SyncCursors {
    #[serde(default)]
    peers: std::collections::BTreeMap<String, PeerCursor>,
}

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize)]
struct PeerCursor {
    remote_seq: u64,
    local_seq: u64,
}

/// Bidirectionally sync non-`LocalOnly` memories with every paired worker host.
pub fn sync_all_peers(
    state_dir: &Path,
    local_host_id: &str,
) -> io::Result<Vec<(String, Result<MergeStats, String>)>> {
    let links = crate::paired_hosts::worker_links(&state_dir.join("worker-links.json"))?;
    let memory_path = ox_memory::store_path_for(state_dir);
    let cursors_path = state_dir.join("memory-sync-cursors.json");
    let mut cursors: SyncCursors = std::fs::read_to_string(&cursors_path)
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default();
    let store = MemoryStore::open(&memory_path);
    let mut outcomes = Vec::with_capacity(links.len());

    for host in &links {
        let mut cursor = cursors.peers.get(&host.id).copied().unwrap_or_default();
        let outcome = (|| -> Result<MergeStats, String> {
            let mut total = MergeStats::default();
            let mut outbound_cursor = cursor.local_seq;
            let mut received_from_peer: std::collections::HashMap<String, Vec<MemoryEntry>> =
                std::collections::HashMap::new();
            loop {
                let (mut all_outbound, store_local_seq) = store
                    .export_peer_since(outbound_cursor)
                    .map_err(|e| e.to_string())?;
                if !received_from_peer.is_empty() && !all_outbound.is_empty() {
                    all_outbound.retain(|entry| {
                        !received_from_peer
                            .get(&entry.id)
                            .is_some_and(|seen| seen.iter().any(|s| same_synced_entry(entry, s)))
                    });
                }
                let (batch, next_local_seq, outbound_has_more) = take_outbound_batch(
                    all_outbound,
                    outbound_cursor,
                    store_local_seq,
                    MAX_SYNC_ENTRIES,
                    MAX_OUTBOUND_BATCH_BYTES,
                );
                let req = SyncRequest {
                    source: local_host_id.to_string(),
                    target: host.id.clone(),
                    request_id: new_request_id().map_err(|e| e.to_string())?,
                    since_seq: cursor.remote_seq,
                    entries: batch,
                };
                let resp = send(host, &req).map_err(|e| e.to_string())?;
                let merged = store
                    .merge_remote(&resp.entries)
                    .map_err(|e| e.to_string())?;
                total.inserted += merged.inserted;
                total.updated += merged.updated;
                total.ignored += merged.ignored;
                total.rejected_local_only += merged.rejected_local_only;
                cursor.remote_seq = resp.latest_seq;
                outbound_cursor = next_local_seq;
                cursor.local_seq = outbound_cursor;
                if !outbound_has_more && !resp.has_more {
                    break;
                }
                for entry in resp.entries {
                    received_from_peer
                        .entry(entry.id.clone())
                        .or_default()
                        .push(entry);
                }
            }
            cursors.peers.insert(host.id.clone(), cursor);
            Ok(total)
        })();
        outcomes.push((host.name.clone(), outcome));
    }

    if let Ok(payload) = serde_json::to_vec_pretty(&cursors) {
        let _ = std::fs::write(&cursors_path, payload);
    }
    Ok(outcomes)
}

/// Conservative serialized JSON byte budget for an outbound `entries` array so the
/// signed `Envelope` (JSON-escaped request + proof) stays well below `MAX_SYNC_BODY_BYTES`.
const MAX_OUTBOUND_BATCH_BYTES: usize = 200 * 1024;

fn take_outbound_batch(
    all_outbound: Vec<MemoryEntry>,
    current_cursor: u64,
    store_seq: u64,
    max_entries: usize,
    max_bytes: usize,
) -> (Vec<MemoryEntry>, u64, bool) {
    if all_outbound.is_empty() {
        return (Vec::new(), store_seq, false);
    }
    let total = all_outbound.len();
    let mut batch = Vec::new();
    let mut used_bytes = 2usize; // "[]"
    for entry in all_outbound {
        if batch.len() >= max_entries {
            break;
        }
        let item_bytes = serde_json::to_vec(&entry).map_or(0, |v| v.len()) + 1;
        if !batch.is_empty() && used_bytes + item_bytes > max_bytes {
            break;
        }
        used_bytes += item_bytes;
        batch.push(entry);
    }
    let has_more = batch.len() < total;
    let next_cursor = if has_more {
        batch.last().map_or(current_cursor, |e| e.seq)
    } else {
        store_seq
    };
    (batch, next_cursor, has_more)
}

fn new_request_id() -> io::Result<String> {
    let mut b = [0u8; 16];
    getrandom::fill(&mut b).map_err(io::Error::other)?;
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    Ok(format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        b[0],
        b[1],
        b[2],
        b[3],
        b[4],
        b[5],
        b[6],
        b[7],
        b[8],
        b[9],
        b[10],
        b[11],
        b[12],
        b[13],
        b[14],
        b[15]
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ox_memory::{Kind, NewMemory, Scope, Sensitivity};

    #[test]
    fn sync_requires_an_explicit_receiver_grant_for_the_source_host() {
        let grant = |may_sync_memory| crate::admin::WorkerGrant {
            source: "host-a".into(),
            may_launch: true,
            may_sync_memory,
            may_manage_routines: false,
            may_accept_moves: false,
            may_run_commands: false,
            ceiling: ox_desk_core::modes::Level::Yolo,
        };
        assert!(!sync_granted(None, "host-a"));
        assert!(!sync_granted(Some(&grant(false)), "host-a"));
        assert!(
            !sync_granted(Some(&grant(true)), "host-b"),
            "the grant is bound to the source host"
        );
        assert!(sync_granted(Some(&grant(true)), "host-a"));
    }

    #[test]
    fn apply_sync_exchanges_deltas_and_never_leaks_local_only() {
        let dir = tempfile::tempdir().unwrap();
        let path_a = dir.path().join("host-a.json");
        let path_b = dir.path().join("host-b.json");
        let store_a = MemoryStore::open(&path_a);
        let store_b = MemoryStore::open(&path_b);

        store_a
            .upsert(NewMemory {
                id: None,
                scope: Scope::Global,
                kind: Kind::RoutingPolicy,
                sensitivity: Sensitivity::Private,
                text: "Use Claude subscription for confidential work.".into(),
                tags: vec!["routing".into()],
                pin: true,
                source_host: "host-a".into(),
            })
            .unwrap();
        store_a
            .upsert(NewMemory {
                id: None,
                scope: Scope::Host("host-a".into()),
                kind: Kind::Fact,
                sensitivity: Sensitivity::LocalOnly,
                text: "Host A local GPU note.".into(),
                tags: vec![],
                pin: true,
                source_host: "host-a".into(),
            })
            .unwrap();
        store_b
            .upsert(NewMemory {
                id: None,
                scope: Scope::Global,
                kind: Kind::Preference,
                sensitivity: Sensitivity::Public,
                text: "Keep PRs small and focused.".into(),
                tags: vec!["git".into()],
                pin: true,
                source_host: "host-b".into(),
            })
            .unwrap();

        let (delta_a, _seq_a) = store_a.export_peer_since(0).unwrap();
        assert_eq!(delta_a.len(), 1);

        let resp = apply_sync(
            &path_b,
            &SyncRequest {
                source: "host-a".into(),
                target: "host-b".into(),
                request_id: "ddcba183-5073-4e9a-9825-e8730784ce5e".into(),
                since_seq: 0,
                entries: delta_a,
            },
        )
        .unwrap();
        assert_eq!(resp.stats.inserted, 1);
        assert_eq!(resp.stats.rejected_local_only, 0);
        // Host B returns only its own delta without echoing Host A's entry back.
        assert_eq!(resp.entries.len(), 1);
        assert_eq!(resp.entries[0].source_host, "host-b");

        // A follow-up sync from latest_seq returns no echoed entries either.
        let follow_up = apply_sync(
            &path_b,
            &SyncRequest {
                source: "host-a".into(),
                target: "host-b".into(),
                request_id: "ddcba183-5073-4e9a-9825-e8730784ce5f".into(),
                since_seq: resp.latest_seq,
                entries: vec![],
            },
        )
        .unwrap();
        assert!(follow_up.entries.is_empty());

        // Merge host B's response back into host A
        let stats_a = store_a.merge_remote(&resp.entries).unwrap();
        assert_eq!(stats_a.inserted, 1);
        let all_b = store_b.list(None, None, Sensitivity::LocalOnly).unwrap();
        assert_eq!(all_b.len(), 2);
        assert!(
            all_b
                .iter()
                .all(|e| e.sensitivity != Sensitivity::LocalOnly)
        );
    }

    #[test]
    fn apply_sync_still_returns_peer_entry_when_receiver_wins_conflict_or_raises_sensitivity() {
        let dir = tempfile::tempdir().unwrap();
        let path_b = dir.path().join("b.json");
        let store_b = MemoryStore::open(&path_b);
        let entry_b = store_b
            .upsert(NewMemory {
                id: None,
                scope: Scope::Global,
                kind: Kind::Fact,
                sensitivity: Sensitivity::Private,
                text: "receiver newer version".into(),
                tags: vec![],
                pin: false,
                source_host: "host-b".into(),
            })
            .unwrap()
            .entry()
            .clone();
        let mut stale_from_a = entry_b.clone();
        stale_from_a.updated_at_ms = entry_b.updated_at_ms.saturating_sub(1000);
        stale_from_a.source_host = "host-a".into();
        stale_from_a.text = "sender older version".into();

        let resp = apply_sync(
            &path_b,
            &SyncRequest {
                source: "host-a".into(),
                target: "host-b".into(),
                request_id: "ddcba183-5073-4e9a-9825-e8730784ce60".into(),
                since_seq: 0,
                entries: vec![stale_from_a],
            },
        )
        .unwrap();
        assert_eq!(resp.entries.len(), 1);
        assert_eq!(resp.entries[0].text, "receiver newer version");
    }

    #[test]
    fn take_outbound_batch_splits_oversized_multibyte_entries_without_skipping() {
        let dir = tempfile::tempdir().unwrap();
        let store = MemoryStore::open(dir.path().join("big.json"));
        for i in 0..5 {
            store
                .upsert(NewMemory {
                    id: None,
                    scope: Scope::Global,
                    kind: Kind::Fact,
                    sensitivity: Sensitivity::Private,
                    text: format!("{i}:{}", "あ".repeat(300)),
                    tags: vec![],
                    pin: false,
                    source_host: "host-a".into(),
                })
                .unwrap();
        }
        let mut cursor = 0u64;
        let mut drained = Vec::new();
        let mut pages = 0usize;
        loop {
            let (all, store_seq) = store.export_peer_since(cursor).unwrap();
            let (batch, next_cursor, has_more) =
                take_outbound_batch(all, cursor, store_seq, 500, 2500);
            pages += 1;
            drained.extend(batch);
            cursor = next_cursor;
            if !has_more {
                break;
            }
        }
        assert!(
            pages >= 2,
            "expected multibyte entries to split into multiple pages"
        );
        assert_eq!(drained.len(), 5);
    }

    #[test]
    fn apply_sync_replicates_provenance_fields_and_accepts_legacy_peer_entries() {
        let dir = tempfile::tempdir().unwrap();
        let path_a = dir.path().join("a.json");
        let path_b = dir.path().join("b.json");
        let store_a = MemoryStore::open(&path_a);
        let store_b = MemoryStore::open(&path_b);

        let entry_a = store_a
            .upsert_with_provenance(
                NewMemory {
                    id: None,
                    scope: Scope::Project("github.com/oxstack/ox".into()),
                    kind: Kind::Fact,
                    sensitivity: Sensitivity::Private,
                    text: "Simulator checks use xcrun simctl.".into(),
                    tags: vec!["ios".into()],
                    pin: true,
                    source_host: "mac-a".into(),
                },
                ox_memory::MemoryProvenance {
                    source_run: Some("turn-9".into()),
                    verified_at: Some(1_700_000_123),
                    verified_host: Some("mac-a".into()),
                    applies_to_capability: Some("ios-simulator".into()),
                },
            )
            .unwrap()
            .entry()
            .clone();

        // Simulate an older peer JSON payload without provenance fields.
        let legacy_peer_entry: MemoryEntry = serde_json::from_value(serde_json::json!({
            "id": "legacy000001",
            "scope": {"type": "global"},
            "kind": "preference",
            "sensitivity": "public",
            "text": "Legacy peer preference without provenance fields.",
            "pin": false,
            "created_at_ms": 500,
            "updated_at_ms": 600,
            "source_host": "older-host",
            "seq": 1
        }))
        .unwrap();
        store_b.merge_remote(&[legacy_peer_entry]).unwrap();

        let (delta_a, _) = store_a.export_peer_since(0).unwrap();
        let resp = apply_sync(
            &path_b,
            &SyncRequest {
                source: "mac-a".into(),
                target: "host-b".into(),
                request_id: "ddcba183-5073-4e9a-9825-e8730784ce61".into(),
                since_seq: 0,
                entries: delta_a,
            },
        )
        .unwrap();
        assert_eq!(resp.stats.inserted, 1);
        assert_eq!(resp.entries.len(), 1);
        assert_eq!(resp.entries[0].id, "legacy000001");

        let synced_on_b = store_b
            .list(None, None, Sensitivity::LocalOnly)
            .unwrap()
            .into_iter()
            .find(|e| e.id == entry_a.id)
            .unwrap();
        assert_eq!(synced_on_b.source_run.as_deref(), Some("turn-9"));
        assert_eq!(synced_on_b.verified_at, Some(1_700_000_123));
        assert_eq!(synced_on_b.verified_host.as_deref(), Some("mac-a"));
        assert_eq!(
            synced_on_b.applies_to_capability.as_deref(),
            Some("ios-simulator")
        );
    }

    #[test]
    fn new_to_old_to_new_same_id_edit_round_trip_preserves_provenance_and_unknown_fields() {
        let dir = tempfile::tempdir().unwrap();
        let path_new_a = dir.path().join("new-a.json");
        let path_new_c = dir.path().join("new-c.json");
        let store_new_a = MemoryStore::open(&path_new_a);
        let store_new_c = MemoryStore::open(&path_new_c);

        // 1. New host A saves an entry with full provenance, staleness, and an unknown future field.
        let created = store_new_a
            .upsert_with_provenance(
                NewMemory {
                    id: None,
                    scope: Scope::Project("github.com/oxstack/ox".into()),
                    kind: Kind::Fact,
                    sensitivity: Sensitivity::Private,
                    text: "Run UI checks via Sway headless fixture.".into(),
                    tags: vec!["ui".into(), "linux".into()],
                    pin: true,
                    source_host: "host-a".into(),
                },
                ox_memory::MemoryProvenance {
                    source_run: Some("run-wave4-01".into()),
                    verified_at: Some(1_760_000_000),
                    verified_host: Some("host-a".into()),
                    applies_to_capability: Some("docker".into()),
                },
            )
            .unwrap()
            .entry()
            .clone();
        store_new_a
            .mark_stale(
                &created.id,
                "Command exited 1 on staging",
                1_760_000_500,
                "host-a",
            )
            .unwrap();

        // Inject an unknown future JSON field on disk on New host A.
        let mut raw_a: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path_new_a).unwrap()).unwrap();
        raw_a["entries"][0]["future_schema_v9"] =
            serde_json::json!({"confidence": 0.98, "artifact": "trace-7"});
        std::fs::write(&path_new_a, serde_json::to_vec_pretty(&raw_a).unwrap()).unwrap();

        // Export from New host A -> simulate Old host B (which strips unknown & provenance fields,
        // edits `text` & `tags` with a newer timestamp, and syncs back to New host A).
        let (outbound_from_a, _) = store_new_a.export_peer_since(0).unwrap();
        assert_eq!(outbound_from_a.len(), 1);
        assert_eq!(
            outbound_from_a[0].extra.get("future_schema_v9"),
            Some(&serde_json::json!({"confidence": 0.98, "artifact": "trace-7"}))
        );

        let old_peer_edited: MemoryEntry = serde_json::from_value(serde_json::json!({
            "id": created.id,
            "scope": {"type": "project", "value": "github.com/oxstack/ox"},
            "kind": "fact",
            "sensitivity": "private",
            "text": "Run UI checks via headless Sway with WAYLAND_DISPLAY=wayland-1.",
            "tags": ["ui", "linux", "wayland"],
            "pin": true,
            "created_at_ms": outbound_from_a[0].created_at_ms,
            "updated_at_ms": outbound_from_a[0].updated_at_ms + 5_000,
            "source_host": "legacy-host-b",
            "seq": 2
        }))
        .unwrap();

        // 2. Old host B syncs its edited revision back into New host A.
        let sync_back = apply_sync(
            &path_new_a,
            &SyncRequest {
                source: "legacy-host-b".into(),
                target: "host-a".into(),
                request_id: "ddcba183-5073-4e9a-9825-e8730784ce99".into(),
                since_seq: 0,
                entries: vec![old_peer_edited],
            },
        )
        .unwrap();
        assert_eq!(sync_back.stats.updated, 1);

        let merged_on_a = store_new_a
            .list(None, None, Sensitivity::LocalOnly)
            .unwrap()
            .into_iter()
            .find(|e| e.id == created.id)
            .unwrap();
        assert_eq!(
            merged_on_a.text,
            "Run UI checks via headless Sway with WAYLAND_DISPLAY=wayland-1."
        );
        assert_eq!(merged_on_a.tags, vec!["ui", "linux", "wayland"]);
        assert_eq!(merged_on_a.source_run.as_deref(), Some("run-wave4-01"));
        assert_eq!(merged_on_a.verified_at, Some(1_760_000_000));
        assert_eq!(merged_on_a.verified_host.as_deref(), Some("host-a"));
        assert_eq!(merged_on_a.applies_to_capability.as_deref(), Some("docker"));
        assert_eq!(
            merged_on_a.stale_reason.as_deref(),
            Some("Command exited 1 on staging")
        );
        assert_eq!(merged_on_a.stale_since, Some(1_760_000_500));
        assert_eq!(
            merged_on_a.extra.get("future_schema_v9"),
            Some(&serde_json::json!({"confidence": 0.98, "artifact": "trace-7"}))
        );

        // 3. Sync onward to New host C, and verify explicit staleness clearing via `keep_fresh`
        //    propagates cleanly back to New host A via `cleared_provenance`!
        let (delta_to_c, _) = store_new_a.export_peer_since(0).unwrap();
        apply_sync(
            &path_new_c,
            &SyncRequest {
                source: "host-a".into(),
                target: "host-c".into(),
                request_id: "ddcba183-5073-4e9a-9825-e8730784ce9a".into(),
                since_seq: 0,
                entries: delta_to_c,
            },
        )
        .unwrap();
        store_new_c.keep_fresh(&created.id, "host-c").unwrap();
        let (cleared_from_c, _) = store_new_c.export_peer_since(0).unwrap();
        apply_sync(
            &path_new_a,
            &SyncRequest {
                source: "host-c".into(),
                target: "host-a".into(),
                request_id: "ddcba183-5073-4e9a-9825-e8730784ce9b".into(),
                since_seq: 0,
                entries: cleared_from_c,
            },
        )
        .unwrap();
        let final_on_a = store_new_a
            .list(None, None, Sensitivity::LocalOnly)
            .unwrap()
            .into_iter()
            .find(|e| e.id == created.id)
            .unwrap();
        assert_eq!(final_on_a.stale_reason, None);
        assert_eq!(final_on_a.stale_since, None);
        assert_eq!(final_on_a.source_run.as_deref(), Some("run-wave4-01"));
        assert_eq!(
            final_on_a.extra.get("future_schema_v9"),
            Some(&serde_json::json!({"confidence": 0.98, "artifact": "trace-7"}))
        );
    }
}
