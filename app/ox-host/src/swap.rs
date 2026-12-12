//! Disk-backed swapping for idle thread transcripts inside live host scopes.
//!
//! When a loaded thread has no active turn, pending ask, or recent activity,
//! `Engine::reap_idle` writes its heavy `Transcript` entries, `TimelineItem`s,
//! and per-turn diff `reviews` to a private file under `<state_dir>/swap/` and
//! frees the in-memory payload. Lightweight session metadata stays resident so
//! snapshots and catalog views never touch disk; opening or acting on the
//! thread transparently restores its full state in ~1 ms.
use ox_desk_core::{
    host_protocol::{Scope, Timeline, TimelineItem, slim},
    transcript::SwappedTranscript,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    fs,
    io::{self, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

#[derive(Serialize, Deserialize)]
pub(crate) struct SwappedThread {
    pub(crate) store: Option<SwappedTranscript>,
    pub(crate) items: Vec<TimelineItem>,
    pub(crate) reviews: Option<Value>,
}

#[derive(Serialize)]
struct SwappedThreadRef<'a> {
    store: &'a Option<SwappedTranscript>,
    items: &'a [TimelineItem],
    reviews: &'a Option<Value>,
}

struct SwappedMeta {
    path: PathBuf,
    tail_bytes: usize,
}

pub(crate) struct TranscriptSwap {
    dir: PathBuf,
    entries: HashMap<(Scope, String), SwappedMeta>,
}

impl TranscriptSwap {
    pub(crate) fn open(state_dir: &Path) -> Self {
        let dir = state_dir.join("swap");
        // Discard any leftover swap files from a crashed host process.
        let _ = fs::remove_dir_all(&dir);
        Self {
            dir,
            entries: HashMap::new(),
        }
    }

    pub(crate) fn contains(&self, scope: &Scope, thread: &str) -> bool {
        self.entries
            .contains_key(&(scope.clone(), thread.to_owned()))
    }

    pub(crate) fn has_scope(&self, scope: &Scope) -> bool {
        self.entries.keys().any(|(s, _)| s == scope)
    }

    pub(crate) fn max_tail_bytes(&self, scope: &Scope) -> usize {
        self.entries
            .iter()
            .filter(|((s, _), _)| s == scope)
            .map(|(_, meta)| meta.tail_bytes)
            .max()
            .unwrap_or(0)
    }

    /// Persist `payload` for `(scope, thread)` atomically under `<state_dir>/swap/`.
    /// Items are slimmed before writing to minimize disk I/O and size. On write
    /// failure, returns the restored payload so callers never lose in-memory state.
    pub(crate) fn swap_out(
        &mut self,
        scope: &Scope,
        thread: &str,
        tail_bytes: usize,
        mut payload: SwappedThread,
    ) -> Result<(), Box<(io::Error, SwappedThread)>> {
        let mut slimmed = payload.items.clone();
        for item in &mut slimmed {
            item.slim();
        }
        let encoded = match serde_json::to_vec(&SwappedThreadRef {
            store: &payload.store,
            items: &slimmed,
            reviews: &payload.reviews,
        }) {
            Ok(bytes) => bytes,
            Err(err) => return Err(Box::new((io::Error::other(err), payload))),
        };
        let mut builder = fs::DirBuilder::new();
        builder.recursive(true).mode(0o700);
        if let Err(err) = builder.create(&self.dir) {
            return Err(Box::new((err, payload)));
        }

        let path = self.file_path(scope, thread);
        static TMP_SEQ: AtomicU64 = AtomicU64::new(1);
        let tmp = self.dir.join(format!(
            ".tmp-{}-{}",
            std::process::id(),
            TMP_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let write_result = (|| -> io::Result<()> {
            let mut file = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&tmp)?;
            file.write_all(&encoded)?;
            file.flush()?;
            fs::rename(&tmp, &path)?;
            Ok(())
        })();
        if let Err(err) = write_result {
            let _ = fs::remove_file(&tmp);
            for item in &mut payload.items {
                item.restore();
            }
            return Err(Box::new((err, payload)));
        }
        self.entries.insert(
            (scope.clone(), thread.to_owned()),
            SwappedMeta { path, tail_bytes },
        );
        Ok(())
    }

    /// Read and remove a previously swapped thread, restoring items to their
    /// full host representation.
    pub(crate) fn swap_in(
        &mut self,
        scope: &Scope,
        thread: &str,
    ) -> io::Result<Option<SwappedThread>> {
        let Some(meta) = self.entries.remove(&(scope.clone(), thread.to_owned())) else {
            return Ok(None);
        };
        let bytes = fs::read(&meta.path);
        let _ = fs::remove_file(&meta.path);
        let bytes = bytes?;
        let mut payload: SwappedThread = serde_json::from_slice(&bytes)?;
        for item in &mut payload.items {
            item.restore();
        }
        Ok(Some(payload))
    }

    /// Delete the swap file for one ended/retired thread without reading it.
    pub(crate) fn remove(&mut self, scope: &Scope, thread: &str) {
        if let Some(meta) = self.entries.remove(&(scope.clone(), thread.to_owned())) {
            let _ = fs::remove_file(&meta.path);
        }
    }

    /// Delete all swap files belonging to a reaped or replaced scope.
    pub(crate) fn remove_scope(&mut self, scope: &Scope) {
        let keys: Vec<(Scope, String)> = self
            .entries
            .keys()
            .filter(|(s, _)| s == scope)
            .cloned()
            .collect();
        for key in keys {
            if let Some(meta) = self.entries.remove(&key) {
                let _ = fs::remove_file(&meta.path);
            }
        }
    }

    /// Estimate the serialized tail size of `timeline` for replay-vs-snapshot sizing.
    pub(crate) fn timeline_tail_bytes(thread: &str, timeline: &Timeline) -> usize {
        serde_json::to_vec(&ox_desk_core::host_protocol::Change::Transcript {
            thread: thread.to_owned(),
            timeline: slim::tail(timeline),
        })
        .map_or(0, |bytes| bytes.len())
    }

    fn file_path(&self, scope: &Scope, thread: &str) -> PathBuf {
        let mut hasher = Sha256::new();
        hasher.update(scope.project.as_os_str().as_encoded_bytes());
        hasher.update([0]);
        if let Ok(route) = serde_json::to_vec(&scope.route) {
            hasher.update(&route);
        }
        hasher.update([0]);
        hasher.update(thread.as_bytes());
        let key = hex::encode(hasher.finalize());
        self.dir.join(format!("{key}.json"))
    }
}

impl Drop for TranscriptSwap {
    fn drop(&mut self) {
        for meta in self.entries.values() {
            let _ = fs::remove_file(&meta.path);
        }
        let _ = fs::remove_dir(&self.dir);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ox_desk_core::runtime::Route;
    use serde_json::json;

    #[test]
    fn swap_out_and_in_roundtrips_items_and_cleans_up_files() {
        let dir = tempfile::tempdir().unwrap();
        let scope = Scope {
            project: dir.path().join("proj"),
            route: Route::CODEX_SUBSCRIPTION,
        };
        let mut swap = TranscriptSwap::open(dir.path());
        let item = TimelineItem {
            turn: "t1".into(),
            id: "cmd-1".into(),
            role: "tool".into(),
            text: "cargo test\nok".into(),
            revision: 3,
            detail: json!({
                "item": {
                    "CommandExecution": {
                        "command": "cargo test",
                        "status": "completed",
                        "aggregated_output": "ok",
                        "exit_code": 0
                    }
                },
                "output": "ok",
                "status": "completed",
                "exit": 0
            }),
        };
        let reviews = json!({"turns": {"t1": {"plan_text": "step 1"}}});
        swap.swap_out(
            &scope,
            "thread-1",
            4096,
            SwappedThread {
                store: None,
                items: vec![item.clone()],
                reviews: Some(reviews.clone()),
            },
        )
        .map_err(|err| err.0)
        .unwrap();
        assert!(swap.contains(&scope, "thread-1"));
        assert_eq!(swap.max_tail_bytes(&scope), 4096);

        let restored = swap.swap_in(&scope, "thread-1").unwrap().unwrap();
        assert!(!swap.contains(&scope, "thread-1"));
        assert_eq!(restored.items, vec![item]);
        assert_eq!(restored.reviews, Some(reviews));
        assert_eq!(swap.max_tail_bytes(&scope), 0);
    }

    #[test]
    fn open_discards_stale_swap_files_from_prior_process() {
        let dir = tempfile::tempdir().unwrap();
        let stale = dir.path().join("swap").join("stale.json");
        fs::create_dir_all(stale.parent().unwrap()).unwrap();
        fs::write(&stale, b"{}").unwrap();
        assert!(stale.exists());

        let _swap = TranscriptSwap::open(dir.path());
        assert!(!stale.exists());
    }
}
