//! Disposable, pure-Rust hybrid Trigram + BM25 full-text transcript search index.
//!
//! Stored strictly inside `ox-host`'s cache directory (`transcript-index-v2.json`).
//! Native `~/.codex`, `~/.claude`, Antigravity, Oxa, and hosted OpenCode files remain
//! 100% authoritative: corrupting, deleting, oversizing, or bumping the version of this
//! cache index transparently rebuilds it from disk with mtime + size incremental change
//! detection.
use ox_desk_core::{
    host_protocol::Scope,
    runtime::{Billing, Route, Runtime},
    transcript_search::{TranscriptHighlightSpan, TranscriptSearchHit, TranscriptSearchQuery},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::{HashMap, HashSet},
    fs::{self, File, OpenOptions},
    io::{self, BufRead, BufReader, Read, Seek, SeekFrom},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicU64, AtomicUsize, Ordering},
    },
};

const INDEX_FILE: &str = "transcript-index-v2.json";
const LEGACY_INDEX_FILE: &str = "transcript-index-v1.json";
const INDEX_VERSION: u32 = 7;

const MAX_DISCOVERED_CANDIDATES: usize = 16_384;
const MAX_INDEXED_DOCS: usize = 2048;
const MAX_HEAD_READ_BYTES: u64 = 32 * 1024;
const MAX_TAIL_READ_BYTES: u64 = 64 * 1024;
const MAX_TEXT_PER_DOC: usize = 48 * 1024;
const MAX_CORPUS_BYTES: usize = 24 * 1024 * 1024;
const MAX_CACHE_FILE_BYTES: u64 = 32 * 1024 * 1024;
const MAX_META_FILE_BYTES: u64 = 4 * 1024 * 1024;
const MAX_SCAN_DEPTH: usize = 6;
const SNIPPET_WINDOW_CHARS: usize = 140;
const MAX_IN_FLIGHT_SEARCHES: usize = 16;

#[derive(Clone, Debug)]
pub(crate) struct TranscriptSources {
    pub cache_dir: PathBuf,
    pub state_dir: PathBuf,
    pub desktop_dir: PathBuf,
    pub home: Option<PathBuf>,
    pub codex_home: Option<PathBuf>,
}

/// Live in-memory session overlay so active or unsaved turns (including OpenCode) are searchable immediately.
#[derive(Clone, Debug)]
pub(crate) struct LiveSessionOverlay {
    pub scope: Scope,
    pub thread_id: String,
    pub parent_thread_id: Option<String>,
    pub worker: bool,
    pub title: String,
    pub updated_at: i64,
    pub text: String,
}

/// Durable session metadata known to `ox-host`'s ledger and worker registry.
/// Enriches saved sessions across all harnesses (including Oxa & OpenCode) with
/// canonical scope, worker role, parent lineage, and operator-visible title.
#[derive(Clone, Debug)]
pub(crate) struct DurableSessionMeta {
    pub scope: Scope,
    pub thread_id: String,
    pub parent_thread_id: Option<String>,
    pub worker: bool,
    pub title: String,
    pub updated_at: i64,
}

/// Serializes index cache refreshes across concurrent search requests, coalesces
/// superseded rapid-typeahead queries from the same client, and bounds concurrent
/// worker threads.
#[derive(Default)]
pub(crate) struct TranscriptSearchCoordinator {
    refresh_lock: Mutex<()>,
    in_flight: AtomicUsize,
    next_seq: AtomicU64,
    latest_by_client: Mutex<HashMap<u64, u64>>,
}

pub(crate) struct SearchTicket {
    coordinator: Arc<TranscriptSearchCoordinator>,
    client_id: u64,
    seq: u64,
}

impl TranscriptSearchCoordinator {
    pub(crate) fn begin(self: &Arc<Self>, client_id: u64) -> Option<SearchTicket> {
        let mut cur = self.in_flight.load(Ordering::Relaxed);
        loop {
            if cur >= MAX_IN_FLIGHT_SEARCHES {
                return None;
            }
            match self.in_flight.compare_exchange_weak(
                cur,
                cur + 1,
                Ordering::AcqRel,
                Ordering::Relaxed,
            ) {
                Ok(_) => break,
                Err(actual) => cur = actual,
            }
        }
        let seq = self.next_seq.fetch_add(1, Ordering::Relaxed) + 1;
        if let Ok(mut map) = self.latest_by_client.lock() {
            map.insert(client_id, seq);
        }
        Some(SearchTicket {
            coordinator: self.clone(),
            client_id,
            seq,
        })
    }

    pub(crate) fn forget_client(&self, client_id: u64) {
        if let Ok(mut map) = self.latest_by_client.lock() {
            map.remove(&client_id);
        }
    }
}

impl SearchTicket {
    pub(crate) fn is_superseded(&self) -> bool {
        self.coordinator
            .latest_by_client
            .lock()
            .ok()
            .and_then(|map| map.get(&self.client_id).copied())
            .is_some_and(|latest| latest > self.seq)
    }

    pub(crate) fn lock_refresh(&self) -> MutexGuard<'_, ()> {
        self.coordinator
            .refresh_lock
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }
}

impl Drop for SearchTicket {
    fn drop(&mut self) {
        self.coordinator.in_flight.fetch_sub(1, Ordering::AcqRel);
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct CachedIndexOnDisk {
    version: u32,
    docs: Vec<IndexedDoc>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct IndexedDoc {
    source_key: String,
    source_path: Option<PathBuf>,
    mtime_sec: i64,
    mtime_nsec: i64,
    file_size: u64,
    project: PathBuf,
    route: Route,
    thread_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    parent_thread_id: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    worker: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    model_hints: Vec<String>,
    title: String,
    updated_at: i64,
    text: String,
}

struct InvertedIndex {
    docs: Vec<IndexedDoc>,
    doc_lens: Vec<u32>,
    avg_doc_len: f64,
    /// `token -> Vec<(doc_idx, term_freq)>`
    token_postings: HashMap<String, Vec<(u32, u16)>>,
    /// `3-byte lowercase ASCII/UTF-8 trigram -> sorted Vec<doc_idx>`
    trigram_postings: HashMap<[u8; 3], Vec<u32>>,
}

/// Refresh the cache index incrementally and execute a workspace-scoped query.
#[cfg(test)]
pub(crate) fn search(
    sources: &TranscriptSources,
    overlays: &[LiveSessionOverlay],
    query: &TranscriptSearchQuery,
    allowed_roots: Option<&[PathBuf]>,
    known_host_roots: &[PathBuf],
) -> Vec<TranscriptSearchHit> {
    search_with_durable(
        sources,
        overlays,
        &[],
        query,
        allowed_roots,
        known_host_roots,
    )
}

pub(crate) fn search_with_durable(
    sources: &TranscriptSources,
    overlays: &[LiveSessionOverlay],
    durable: &[DurableSessionMeta],
    query: &TranscriptSearchQuery,
    allowed_roots: Option<&[PathBuf]>,
    known_host_roots: &[PathBuf],
) -> Vec<TranscriptSearchHit> {
    if !query.is_valid() || known_host_roots.is_empty() {
        return Vec::new();
    }
    let needle = query.query.trim();
    if needle.is_empty() {
        return Vec::new();
    }

    let canon_known_roots: Vec<PathBuf> = known_host_roots
        .iter()
        .map(|r| r.canonicalize().unwrap_or_else(|_| r.clone()))
        .collect();

    let docs = load_and_refresh_docs(sources, overlays, durable, MAX_CACHE_FILE_BYTES);
    let canonical_scope_filter = query.scope.as_ref().map(|s| Scope {
        project: s
            .project
            .canonicalize()
            .unwrap_or_else(|_| s.project.clone()),
        route: s.route.clone(),
    });
    let canonical_allowed_roots: Option<Vec<PathBuf>> = allowed_roots.map(|roots| {
        roots
            .iter()
            .map(|r| r.canonicalize().unwrap_or_else(|_| r.clone()))
            .collect()
    });

    let filtered_docs: Vec<IndexedDoc> = docs
        .into_iter()
        .filter(|doc| {
            // Every returned transcript must belong to a known project registered on this host.
            let on_known_host = canon_known_roots
                .iter()
                .any(|root| ox_desk_core::projects::contains(root, &doc.project));
            if !on_known_host {
                return false;
            }
            if let Some(req_scope) = &canonical_scope_filter {
                return doc.route == req_scope.route
                    && ox_desk_core::projects::contains(&req_scope.project, &doc.project);
            }
            if let Some(roots) = &canonical_allowed_roots {
                return roots
                    .iter()
                    .any(|root| ox_desk_core::projects::contains(root, &doc.project));
            }
            query.include_all_projects
        })
        .collect();

    if filtered_docs.is_empty() {
        return Vec::new();
    }

    let index = InvertedIndex::build(filtered_docs);
    index.query(needle, query.normalized_limit())
}

fn read_bounded_regular(path: &Path, max_bytes: u64) -> io::Result<Vec<u8>> {
    let file = open_nonblocking_regular(path)?;
    let meta = file.metadata()?;
    if meta.len() > max_bytes {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "file exceeds maximum bounded read size",
        ));
    }
    let mut buf = Vec::with_capacity((meta.len() as usize).min(64 * 1024));
    file.take(max_bytes + 1).read_to_end(&mut buf)?;
    if buf.len() as u64 > max_bytes {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "file grew past maximum bounded read size",
        ));
    }
    Ok(buf)
}

fn load_and_refresh_docs(
    sources: &TranscriptSources,
    overlays: &[LiveSessionOverlay],
    durable: &[DurableSessionMeta],
    max_cache_bytes: u64,
) -> Vec<IndexedDoc> {
    let cache_path = sources.cache_dir.join(INDEX_FILE);
    let legacy_path = sources.cache_dir.join(LEGACY_INDEX_FILE);
    if legacy_path.exists() {
        let _ = fs::remove_file(&legacy_path);
    }

    let mut dirty = false;
    let mut cached_by_key: HashMap<String, IndexedDoc> =
        match read_bounded_regular(&cache_path, max_cache_bytes) {
            Ok(bytes) => match serde_json::from_slice::<CachedIndexOnDisk>(&bytes) {
                Ok(disk) if disk.version == INDEX_VERSION => disk
                    .docs
                    .into_iter()
                    .map(|mut d| {
                        if d.text.len() > MAX_TEXT_PER_DOC {
                            d.text = cap_utf8_slice(&d.text, MAX_TEXT_PER_DOC).to_owned();
                            dirty = true;
                        }
                        (d.source_key.clone(), d)
                    })
                    .collect(),
                _ => {
                    dirty = true;
                    HashMap::new()
                }
            },
            Err(err) if err.kind() == io::ErrorKind::NotFound => HashMap::new(),
            Err(_) => {
                // Corrupt, symlinked, or oversized cache file -> ignore and rebuild!
                dirty = true;
                HashMap::new()
            }
        };

    // Index durable metadata by `(Runtime, thread_id)` so Oxa / OpenCode / worker records enrich cleanly.
    let mut durable_by_runtime_id: HashMap<(Runtime, String), &DurableSessionMeta> =
        HashMap::with_capacity(durable.len());
    for meta in durable {
        let key = (meta.scope.route.runtime, meta.thread_id.clone());
        match durable_by_runtime_id.get(&key) {
            Some(existing) if existing.updated_at >= meta.updated_at => {}
            _ => {
                durable_by_runtime_id.insert(key, meta);
            }
        }
    }

    // Sort and cap discovered candidates BEFORE reading/parsing any files (`P1-13`).
    let mut discovered = discover_transcript_files(sources, &durable_by_runtime_id);
    discovered.sort_by(|a, b| {
        b.mtime_sec
            .cmp(&a.mtime_sec)
            .then_with(|| b.mtime_nsec.cmp(&a.mtime_nsec))
            .then_with(|| a.path.cmp(&b.path))
    });
    if discovered.len() > MAX_INDEXED_DOCS {
        discovered.truncate(MAX_INDEXED_DOCS);
    }

    let api_resolver = ApiRouteResolver::new(sources, durable, &durable_by_runtime_id, overlays);
    let mut next_docs = Vec::with_capacity(discovered.len());
    let mut ephemeral_docs = Vec::new();
    let agy_meta = load_antigravity_catalog(&sources.desktop_dir);
    let titles_map = load_custom_titles(&sources.desktop_dir);
    let mut running_corpus_bytes = 0usize;

    for candidate in discovered {
        if running_corpus_bytes >= MAX_CORPUS_BYTES {
            dirty = true;
            break;
        }
        let key = candidate.key();
        let is_api_candidate = candidate.kind.is_api_profile();
        let doc_opt = if let Some(mut existing) = cached_by_key.remove(&key)
            && existing.mtime_sec == candidate.mtime_sec
            && existing.mtime_nsec == candidate.mtime_nsec
            && existing.file_size == candidate.fingerprint_size
        {
            if is_api_candidate {
                let effective_parent = existing.parent_thread_id.as_deref().or_else(|| {
                    durable_by_runtime_id
                        .get(&(existing.route.runtime, existing.thread_id.clone()))
                        .and_then(|m| m.parent_thread_id.as_deref())
                });
                match api_resolver.resolve_for_candidate(
                    existing.route.runtime,
                    &existing.project,
                    &existing.thread_id,
                    effective_parent,
                    &existing.model_hints,
                ) {
                    Some((resolved_route, cacheable)) => {
                        if existing.route != resolved_route || !cacheable {
                            existing.route = resolved_route;
                            dirty = true;
                        }
                        Some((existing, cacheable))
                    }
                    None => {
                        dirty = true;
                        None
                    }
                }
            } else if matches!(candidate.kind, CandidateKind::OpenCodeLedgerEntry { .. }) {
                if let Some(dmeta) =
                    durable_by_runtime_id.get(&(Runtime::OpenCode, existing.thread_id.clone()))
                {
                    if existing.route != dmeta.scope.route {
                        existing.route = dmeta.scope.route.clone();
                        dirty = true;
                    }
                    Some((existing, true))
                } else {
                    dirty = true;
                    None
                }
            } else {
                Some((existing, true))
            }
        } else if let Some((parsed, cacheable)) =
            parse_candidate(&candidate, &agy_meta, &durable_by_runtime_id, &api_resolver)
        {
            if cacheable {
                dirty = true;
            }
            Some((parsed, cacheable))
        } else {
            None
        };

        if let Some((mut doc, cacheable)) = doc_opt {
            if let Some(dmeta) =
                durable_by_runtime_id.get(&(doc.route.runtime, doc.thread_id.clone()))
            {
                if dmeta.worker && !doc.worker {
                    doc.worker = true;
                    if cacheable {
                        dirty = true;
                    }
                }
                if doc.parent_thread_id.is_none() && dmeta.parent_thread_id.is_some() {
                    doc.parent_thread_id.clone_from(&dmeta.parent_thread_id);
                    if cacheable {
                        dirty = true;
                    }
                }
                if (doc.title == "Untitled thread" || doc.title.trim().is_empty())
                    && !dmeta.title.trim().is_empty()
                {
                    doc.title.clone_from(&dmeta.title);
                    if cacheable {
                        dirty = true;
                    }
                }
            }
            if let Some(custom) = titles_map.get(&doc.thread_id)
                && !custom.trim().is_empty()
                && doc.title != *custom
            {
                doc.title.clone_from(custom);
                if cacheable {
                    dirty = true;
                }
            }
            let doc_bytes = doc.text.len() + doc.title.len();
            if running_corpus_bytes + doc_bytes > MAX_CORPUS_BYTES
                && (!next_docs.is_empty() || !ephemeral_docs.is_empty())
            {
                if cacheable {
                    dirty = true;
                }
                continue;
            }
            running_corpus_bytes += doc_bytes;
            if cacheable {
                next_docs.push(doc);
            } else {
                ephemeral_docs.push(doc);
            }
        }
    }

    if !cached_by_key.is_empty() {
        dirty = true;
    }

    next_docs.sort_by(|a, b| {
        b.updated_at
            .cmp(&a.updated_at)
            .then_with(|| a.source_key.cmp(&b.source_key))
    });

    if dirty {
        let _ = persist_cache(&sources.cache_dir, &cache_path, &next_docs);
    }

    // Merge live session overlays in memory without writing live unsaved state to cache.
    let mut by_session: HashMap<(PathBuf, Route, String), IndexedDoc> =
        HashMap::with_capacity(next_docs.len() + ephemeral_docs.len() + overlays.len());
    for doc in next_docs.into_iter().chain(ephemeral_docs) {
        by_session.insert(
            (
                doc.project.clone(),
                doc.route.clone(),
                doc.thread_id.clone(),
            ),
            doc,
        );
    }
    for ov in overlays {
        let canon_proj = ov
            .scope
            .project
            .canonicalize()
            .unwrap_or_else(|_| ov.scope.project.clone());
        let key = (
            canon_proj.clone(),
            ov.scope.route.clone(),
            ov.thread_id.clone(),
        );
        let capped_slice = cap_utf8_slice(&ov.text, MAX_TEXT_PER_DOC);
        match by_session.get_mut(&key) {
            Some(existing) => {
                if !ov.title.trim().is_empty() {
                    existing.title.clone_from(&ov.title);
                }
                if ov.parent_thread_id.is_some() {
                    existing.parent_thread_id.clone_from(&ov.parent_thread_id);
                }
                if ov.worker {
                    existing.worker = true;
                }
                existing.updated_at = existing.updated_at.max(ov.updated_at);
                if !capped_slice.is_empty() && !existing.text.contains(capped_slice) {
                    let mut combined =
                        String::with_capacity(existing.text.len() + 1 + capped_slice.len());
                    combined.push_str(&existing.text);
                    combined.push('\n');
                    combined.push_str(capped_slice);
                    existing.text = cap_utf8_tail(&combined, MAX_TEXT_PER_DOC);
                }
            }
            None => {
                by_session.insert(
                    key,
                    IndexedDoc {
                        source_key: format!("live:{}:{}", ov.scope.route.label(), ov.thread_id),
                        source_path: None,
                        mtime_sec: ov.updated_at,
                        mtime_nsec: 0,
                        file_size: capped_slice.len() as u64,
                        project: canon_proj,
                        route: ov.scope.route.clone(),
                        thread_id: ov.thread_id.clone(),
                        parent_thread_id: ov.parent_thread_id.clone(),
                        worker: ov.worker,
                        model_hints: Vec::new(),
                        title: if ov.title.trim().is_empty() {
                            "Untitled thread".into()
                        } else {
                            ov.title.clone()
                        },
                        updated_at: ov.updated_at,
                        text: capped_slice.to_owned(),
                    },
                );
            }
        }
    }

    by_session.into_values().collect()
}

fn persist_cache(cache_dir: &Path, cache_path: &Path, docs: &[IndexedDoc]) -> io::Result<()> {
    use std::os::unix::fs::DirBuilderExt as _;
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(cache_dir)?;
    let payload = CachedIndexOnDisk {
        version: INDEX_VERSION,
        docs: docs.to_vec(),
    };
    ox_desk_core::state_file::write_json(cache_path, &payload)
}

#[derive(Clone, Debug)]
struct ClaudeSubagentMeta {
    root_session: String,
    tool_use_id: String,
    parent_tool_use_id: Option<String>,
    description: Option<String>,
    parent_cwd: Option<PathBuf>,
    parent_model_hints: Vec<String>,
}

#[derive(Clone, Debug)]
enum CandidateKind {
    Codex {
        api_profile: bool,
    },
    Claude {
        api_profile: bool,
        subagent: Option<ClaudeSubagentMeta>,
    },
    Antigravity {
        session_id: String,
    },
    /// Real `oxa-host` JSONL session file (`<route_dir>/sessions/<--cwd-->/<ts>_<id>.jsonl`).
    OxaJsonl {
        route_dir: PathBuf,
    },
    /// Saved Oxa session metadata `<route_dir>/<id>.json` when no `.jsonl` exists yet (or legacy single-JSON fixture).
    OxaSavedJson {
        route_dir: PathBuf,
        session_id: String,
    },
    /// Hosted OpenCode session transcript snapshot (`<profile>/state/ox-transcripts/<id>.json`).
    OpenCodeSnapshot {
        profile_root: PathBuf,
    },
    /// Hosted OpenCode session ledger record (`<profile>/state/ox-host-sessions-v1.json` entry) when no snapshot exists yet.
    OpenCodeLedgerEntry {
        profile_root: PathBuf,
        session_id: String,
        native_id: String,
        title: String,
        updated_at: i64,
    },
}

impl CandidateKind {
    fn is_api_profile(&self) -> bool {
        match self {
            Self::Codex { api_profile } | Self::Claude { api_profile, .. } => *api_profile,
            _ => false,
        }
    }
}

#[derive(Clone, Debug)]
struct CandidateFile {
    kind: CandidateKind,
    path: PathBuf,
    key_override: Option<String>,
    mtime_sec: i64,
    mtime_nsec: i64,
    /// Actual on-disk byte length (`metadata.len()`) of `path` itself.
    file_size: u64,
    /// Composite cache-invalidation size (`file_size` plus any folded parent/sidecar sizes).
    fingerprint_size: u64,
}

impl CandidateFile {
    fn key(&self) -> String {
        self.key_override
            .clone()
            .unwrap_or_else(|| self.path.to_string_lossy().into_owned())
    }
}

/// Verify `dir` is a real directory (NOT a symlink!) and return its canonical path.
fn canonical_real_root_dir(dir: &Path) -> Option<PathBuf> {
    let meta = fs::symlink_metadata(dir).ok()?;
    if !meta.file_type().is_dir() {
        return None;
    }
    dir.canonicalize().ok()
}

/// Verify `dir` is a real directory (NOT a symlink!) contained within `canonical_root`.
fn is_real_dir_within(dir: &Path, canonical_root: &Path) -> bool {
    let Ok(meta) = fs::symlink_metadata(dir) else {
        return false;
    };
    if !meta.file_type().is_dir() {
        return false;
    }
    dir.canonicalize()
        .is_ok_and(|canon| canon.starts_with(canonical_root))
}

/// Verify `path` is a non-empty regular file (NOT a symlink!) contained within `canonical_root`.
fn stat_regular_within(path: &Path, canonical_root: &Path) -> Option<(i64, i64, u64)> {
    let meta = fs::symlink_metadata(path).ok()?;
    if !meta.file_type().is_file() || meta.len() == 0 {
        return None;
    }
    let canon = path.canonicalize().ok()?;
    if !canon.starts_with(canonical_root) {
        return None;
    }
    Some((meta.mtime(), meta.mtime_nsec(), meta.len()))
}

fn fold_aux_stat(base: (i64, i64, u64), aux_path: &Path, canonical_root: &Path) -> (i64, i64, u64) {
    let Some((ms, mn, sz)) = stat_regular_within(aux_path, canonical_root) else {
        return base;
    };
    let (b_ms, b_mn, b_sz) = base;
    let (max_ms, max_mn) = if (ms, mn) > (b_ms, b_mn) {
        (ms, mn)
    } else {
        (b_ms, b_mn)
    };
    (max_ms, max_mn, b_sz.saturating_add(sz))
}

fn discover_transcript_files(
    sources: &TranscriptSources,
    durable: &HashMap<(Runtime, String), &DurableSessionMeta>,
) -> Vec<CandidateFile> {
    let mut out = Vec::new();

    // 1. Codex (`<codex_home>/sessions/**/*.jsonl` + `<codex_home>/ox-clients/codex/sessions/**/*.jsonl`)
    if let Some(codex_home) = &sources.codex_home {
        for (api_profile, rel) in [(false, "sessions"), (true, "ox-clients/codex/sessions")] {
            let root = codex_home.join(rel);
            if let Some(canon_root) = canonical_real_root_dir(&root) {
                collect_jsonl_recursive(
                    &root,
                    &canon_root,
                    0,
                    &mut out,
                    &mut |path, mtime_sec, mtime_nsec, file_size| CandidateFile {
                        kind: CandidateKind::Codex { api_profile },
                        path,
                        key_override: None,
                        mtime_sec,
                        mtime_nsec,
                        file_size,
                        fingerprint_size: file_size,
                    },
                );
            }
        }
    }

    // 2. Claude Code (`<home>/.claude/projects` + `<codex_home>/ox-clients/claude/projects`)
    let mut claude_roots = Vec::new();
    if let Some(home) = &sources.home {
        claude_roots.push((false, home.join(".claude/projects")));
    }
    if let Some(codex_home) = &sources.codex_home {
        claude_roots.push((true, codex_home.join("ox-clients/claude/projects")));
    }
    for (api_profile, projects_dir) in claude_roots {
        collect_claude_projects(&projects_dir, api_profile, &mut out);
    }

    // 3. Antigravity (`<home>/.gemini/antigravity-cli/brain/<id>/.system_generated/logs/transcript.jsonl`)
    if let Some(home) = &sources.home {
        let brain = home.join(".gemini/antigravity-cli/brain");
        if let Some(canon_brain) = canonical_real_root_dir(&brain)
            && let Ok(entries) = fs::read_dir(&brain)
        {
            for entry in entries.flatten() {
                if out.len() >= MAX_DISCOVERED_CANDIDATES {
                    break;
                }
                let id = entry.file_name().to_string_lossy().into_owned();
                if id.is_empty() || id.starts_with('.') {
                    continue;
                }
                let sdir = entry.path();
                let sys_dir = sdir.join(".system_generated");
                let logs_dir = sys_dir.join("logs");
                if !is_real_dir_within(&sdir, &canon_brain)
                    || !is_real_dir_within(&sys_dir, &canon_brain)
                    || !is_real_dir_within(&logs_dir, &canon_brain)
                {
                    continue;
                }
                let tpath = logs_dir.join("transcript.jsonl");
                if let Some((mtime_sec, mtime_nsec, file_size)) =
                    stat_regular_within(&tpath, &canon_brain)
                {
                    out.push(CandidateFile {
                        kind: CandidateKind::Antigravity { session_id: id },
                        path: tpath,
                        key_override: None,
                        mtime_sec,
                        mtime_nsec,
                        file_size,
                        fingerprint_size: file_size,
                    });
                }
            }
        }
    }

    // 4. Oxa (`<state_dir>/oxa/<route_key>/` and `<state_dir>/session-generations/secondary/oxa/<route_key>/`)
    for oxa_root in [
        sources.state_dir.join("oxa"),
        sources.state_dir.join("session-generations/secondary/oxa"),
    ] {
        collect_oxa_files(&oxa_root, &mut out);
    }

    // 5. OpenCode (`<state_dir>/opencode/<profile_key>/` and `<state_dir>/session-generations/secondary/opencode/<profile_key>/`)
    for opencode_root in [
        sources.state_dir.join("opencode"),
        sources
            .state_dir
            .join("session-generations/secondary/opencode"),
    ] {
        collect_opencode_files(&opencode_root, durable, &mut out);
    }

    out
}

fn collect_jsonl_recursive(
    dir: &Path,
    canon_root: &Path,
    depth: usize,
    out: &mut Vec<CandidateFile>,
    make: &mut impl FnMut(PathBuf, i64, i64, u64) -> CandidateFile,
) {
    if depth > MAX_SCAN_DEPTH || out.len() >= MAX_DISCOVERED_CANDIDATES {
        return;
    }
    if !is_real_dir_within(dir, canon_root) {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        if out.len() >= MAX_DISCOVERED_CANDIDATES {
            break;
        }
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_dir() {
            collect_jsonl_recursive(&path, canon_root, depth + 1, out, make);
        } else if meta.file_type().is_file()
            && path.extension().and_then(|e| e.to_str()) == Some("jsonl")
            && let Some((ms, mn, sz)) = stat_regular_within(&path, canon_root)
        {
            out.push(make(path, ms, mn, sz));
        }
    }
}

fn valid_claude_agent_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 96 && id.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
}

fn extract_claude_agent_calls(row: &Value) -> Vec<(String, Option<String>)> {
    let mut out = Vec::new();
    if row["type"] == "assistant"
        && let Some(blocks) = row["message"]["content"].as_array()
    {
        for block in blocks {
            if block["type"] == "tool_use"
                && matches!(block["name"].as_str(), Some("Agent" | "Task"))
                && let Some(id) = block["id"].as_str().filter(|id| !id.is_empty())
            {
                let desc = block["input"]["description"]
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned);
                out.push((id.to_owned(), desc));
            }
        }
    } else if row["type"] == "stream_event" {
        let cb = &row["event"]["content_block"];
        if cb["type"] == "tool_use"
            && matches!(cb["name"].as_str(), Some("Agent" | "Task"))
            && let Some(id) = cb["id"].as_str().filter(|id| !id.is_empty())
        {
            out.push((id.to_owned(), None));
        }
    }
    out
}

fn extract_claude_spawned_child(row: &Value) -> Option<(String, String, Option<String>)> {
    if let Some(tur) = row
        .get("toolUseResult")
        .or_else(|| row.get("tool_use_result"))
        && let Some(agent_id) = tur["agentId"]
            .as_str()
            .filter(|id| valid_claude_agent_id(id))
        && let Some(tool_id) = row["message"]["content"].as_array().and_then(|blocks| {
            blocks
                .iter()
                .find_map(|b| b["tool_use_id"].as_str().filter(|s| !s.is_empty()))
        })
    {
        let desc = tur["description"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        return Some((agent_id.to_owned(), tool_id.to_owned(), desc));
    }
    if row["type"] == "system"
        && row["subtype"] == "task_started"
        && let Some(agent_id) = row["task_id"]
            .as_str()
            .filter(|id| valid_claude_agent_id(id))
        && let Some(tool_id) = row["tool_use_id"].as_str().filter(|s| !s.is_empty())
    {
        let desc = row["description"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        return Some((agent_id.to_owned(), tool_id.to_owned(), desc));
    }
    None
}

fn stream_jsonl_bounded(
    path: &Path,
    max_bytes: u64,
    mut on_row: impl FnMut(Value),
) -> io::Result<bool> {
    let file = open_nonblocking_regular(path)?;
    let file_len = file.metadata()?.len();
    let truncated = file_len > max_bytes;
    let mut reader = BufReader::new(file.take(max_bytes));
    let mut line = Vec::new();
    loop {
        line.clear();
        let n = reader.read_until(b'\n', &mut line)?;
        if n == 0 {
            break;
        }
        if truncated && line.last() != Some(&b'\n') {
            break;
        }
        if let Ok(row) = serde_json::from_slice::<Value>(&line) {
            on_row(row);
        }
    }
    Ok(truncated)
}

/// Resolve `subagents/agent-<id>.jsonl` files under `<proj_path>/<parent_session>/subagents`
/// to their actual `<owner>/<tool_use_id>` child identities through the parent/enclosing
/// journals and `agent-<id>.meta.json` sidecars (matching `store/claude.rs` and
/// `claude/catalog/history.rs`). Unresolved `agent-*.jsonl` files are skipped so search
/// never synthesizes non-addressable top-level `claude:*:agent-*` sessions.
fn resolve_claude_subagents_for_session(
    proj_path: &Path,
    parent_session: &str,
    subagents_dir: &Path,
    canon_root: &Path,
) -> HashMap<String, (ClaudeSubagentMeta, Option<PathBuf>)> {
    const MAX_LINK_SCAN_BYTES: u64 = 8 * 1024 * 1024;
    const MAX_CHILD_LINK_SCAN_BYTES: u64 = 2 * 1024 * 1024;
    const MAX_SIDECAR_BYTES: u64 = 64 * 1024;

    let parent_journal = proj_path.join(format!("{parent_session}.jsonl"));
    let parent_journal_exists = stat_regular_within(&parent_journal, canon_root).is_some();
    let mut parent_truncated = false;
    let mut parent_cwd: Option<PathBuf> = None;
    let mut parent_saw_assistant = false;
    let mut parent_req_model: Option<String> = None;
    let mut parent_native_model: Option<String> = None;

    struct RawClaudeSubagentLink {
        tool_use_id: String,
        parent_tool_use_id: Option<String>,
        description: Option<String>,
        enclosing_journal: Option<PathBuf>,
    }

    // `tool_use_id -> (enclosing_tool_use_id, optional_description)`
    let mut pending_tools: HashMap<String, (Option<String>, Option<String>)> = HashMap::new();
    let mut resolved_tools: HashSet<String> = HashSet::new();
    let mut resolved_raw: HashMap<String, RawClaudeSubagentLink> = HashMap::new();

    if parent_journal_exists {
        parent_truncated = stream_jsonl_bounded(&parent_journal, MAX_LINK_SCAN_BYTES, |row| {
            let row_sid = row
                .get("sessionId")
                .or_else(|| row.get("session_id"))
                .and_then(Value::as_str);
            if row_sid.is_some_and(|sid| sid != parent_session) {
                return;
            }
            let is_sidechain = row["isSidechain"] == true;
            let rtype = row["type"].as_str().unwrap_or_default();
            if !is_sidechain && matches!(rtype, "user" | "assistant") {
                if parent_cwd.is_none()
                    && let Some(dir) = row["cwd"]
                        .as_str()
                        .map(PathBuf::from)
                        .filter(|p| p.is_absolute())
                {
                    parent_cwd = Some(dir);
                }
                if rtype == "assistant"
                    && row["message"]["model"] != "<synthetic>"
                    && !parent_saw_assistant
                {
                    parent_saw_assistant = true;
                    if let Some(req) = row["requestedModel"].as_str().filter(|s| !s.is_empty()) {
                        parent_req_model = Some(req.to_owned());
                    }
                    if let Some(m) = row["message"]["model"].as_str().filter(|s| !s.is_empty()) {
                        parent_native_model = Some(m.to_owned());
                    }
                }
            }
            if !is_sidechain {
                for (tool_id, desc) in extract_claude_agent_calls(&row) {
                    if !resolved_tools.contains(&tool_id) {
                        pending_tools.entry(tool_id).or_insert((None, desc));
                    }
                }
                if let Some((agent_id, tool_id, desc)) = extract_claude_spawned_child(&row) {
                    let prev = pending_tools.remove(&tool_id);
                    let merged_desc = desc.or_else(|| prev.and_then(|(_, d)| d));
                    resolved_tools.insert(tool_id.clone());
                    resolved_raw
                        .entry(agent_id)
                        .or_insert(RawClaudeSubagentLink {
                            tool_use_id: tool_id,
                            parent_tool_use_id: None,
                            description: merged_desc,
                            enclosing_journal: None,
                        });
                }
            }
        })
        .unwrap_or(false);
    }

    // Discover `agent-<id>.meta.json` sidecars (`{"toolUseId": "..."}`), rejecting symlinks
    // and duplicate/ambiguous claims on the same `toolUseId` (matching `sidecars.rs`).
    let mut sidecar_by_agent: HashMap<String, String> = HashMap::new();
    let mut claims_by_tool: HashMap<String, usize> = HashMap::new();
    if let Ok(entries) = fs::read_dir(subagents_dir) {
        for entry in entries.flatten() {
            let fname = entry.file_name();
            let Some(agent_id) = fname
                .to_str()
                .and_then(|s| s.strip_prefix("agent-"))
                .and_then(|s| s.strip_suffix(".meta.json"))
                .filter(|id| valid_claude_agent_id(id))
            else {
                continue;
            };
            let mpath = entry.path();
            if stat_regular_within(&mpath, canon_root).is_none() {
                continue;
            }
            let Ok(bytes) = read_bounded_regular(&mpath, MAX_SIDECAR_BYTES) else {
                continue;
            };
            let Ok(val) = serde_json::from_slice::<Value>(&bytes) else {
                continue;
            };
            if let Some(tool_id) = val["toolUseId"].as_str().filter(|s| !s.is_empty()) {
                *claims_by_tool.entry(tool_id.to_owned()).or_insert(0) += 1;
                sidecar_by_agent.insert(agent_id.to_owned(), tool_id.to_owned());
            }
        }
    }

    let mut scanned_children: HashSet<String> = HashSet::new();
    for _round in 0..8 {
        let mut progressed = false;

        for (agent_id, tool_id) in &sidecar_by_agent {
            if resolved_raw.contains_key(agent_id) || resolved_tools.contains(tool_id) {
                continue;
            }
            if claims_by_tool.get(tool_id).copied() != Some(1) {
                continue;
            }
            if let Some((enclosing_tool, desc)) = pending_tools.remove(tool_id) {
                let enc_path = enclosing_tool.as_ref().and_then(|et| {
                    resolved_raw.iter().find_map(|(aid, link)| {
                        (link.tool_use_id == *et)
                            .then(|| subagents_dir.join(format!("agent-{aid}.jsonl")))
                    })
                });
                resolved_tools.insert(tool_id.clone());
                resolved_raw.insert(
                    agent_id.clone(),
                    RawClaudeSubagentLink {
                        tool_use_id: tool_id.clone(),
                        parent_tool_use_id: enclosing_tool,
                        description: desc,
                        enclosing_journal: enc_path,
                    },
                );
                progressed = true;
            } else if !parent_journal_exists || parent_truncated {
                // Parent journal was not written yet or exceeded `MAX_LINK_SCAN_BYTES`:
                // allow an unambiguous `.meta.json` sidecar to resolve directly.
                resolved_tools.insert(tool_id.clone());
                resolved_raw.insert(
                    agent_id.clone(),
                    RawClaudeSubagentLink {
                        tool_use_id: tool_id.clone(),
                        parent_tool_use_id: None,
                        description: None,
                        enclosing_journal: None,
                    },
                );
                progressed = true;
            }
        }

        let current_agents: Vec<(String, String)> = resolved_raw
            .iter()
            .filter(|(aid, _)| !scanned_children.contains(*aid))
            .map(|(aid, link)| (aid.clone(), link.tool_use_id.clone()))
            .collect();

        for (aid, enclosing_tid) in current_agents {
            scanned_children.insert(aid.clone());
            let cpath = subagents_dir.join(format!("agent-{aid}.jsonl"));
            if stat_regular_within(&cpath, canon_root).is_none() {
                continue;
            }
            let _ = stream_jsonl_bounded(&cpath, MAX_CHILD_LINK_SCAN_BYTES, |row| {
                for (nested_tool, desc) in extract_claude_agent_calls(&row) {
                    if !resolved_tools.contains(&nested_tool) {
                        pending_tools
                            .entry(nested_tool)
                            .or_insert((Some(enclosing_tid.clone()), desc));
                        progressed = true;
                    }
                }
                if let Some((nested_agent, nested_tool, desc)) = extract_claude_spawned_child(&row)
                {
                    let prev = pending_tools.remove(&nested_tool);
                    let merged_desc = desc.or_else(|| prev.and_then(|(_, d)| d));
                    resolved_tools.insert(nested_tool.clone());
                    if let std::collections::hash_map::Entry::Vacant(e) =
                        resolved_raw.entry(nested_agent)
                    {
                        e.insert(RawClaudeSubagentLink {
                            tool_use_id: nested_tool,
                            parent_tool_use_id: Some(enclosing_tid.clone()),
                            description: merged_desc,
                            enclosing_journal: Some(cpath.clone()),
                        });
                        progressed = true;
                    }
                }
            });
        }

        if !progressed {
            break;
        }
    }

    let mut parent_model_hints = Vec::new();
    for m in [parent_req_model, parent_native_model]
        .into_iter()
        .flatten()
    {
        if !parent_model_hints.contains(&m) {
            parent_model_hints.push(m);
        }
    }

    resolved_raw
        .into_iter()
        .map(|(aid, link)| {
            (
                aid,
                (
                    ClaudeSubagentMeta {
                        root_session: parent_session.to_owned(),
                        tool_use_id: link.tool_use_id,
                        parent_tool_use_id: link.parent_tool_use_id,
                        description: link.description,
                        parent_cwd: parent_cwd.clone(),
                        parent_model_hints: parent_model_hints.clone(),
                    },
                    link.enclosing_journal,
                ),
            )
        })
        .collect()
}

fn collect_claude_projects(projects_dir: &Path, api_profile: bool, out: &mut Vec<CandidateFile>) {
    let Some(canon_root) = canonical_real_root_dir(projects_dir) else {
        return;
    };
    let Ok(proj_entries) = fs::read_dir(projects_dir) else {
        return;
    };
    for proj_entry in proj_entries.flatten() {
        if out.len() >= MAX_DISCOVERED_CANDIDATES {
            break;
        }
        let proj_path = proj_entry.path();
        if !is_real_dir_within(&proj_path, &canon_root) {
            continue;
        }
        let Ok(files) = fs::read_dir(&proj_path) else {
            continue;
        };
        for item in files.flatten() {
            if out.len() >= MAX_DISCOVERED_CANDIDATES {
                break;
            }
            let path = item.path();
            let Ok(meta) = fs::symlink_metadata(&path) else {
                continue;
            };
            if meta.file_type().is_file()
                && path.extension().and_then(|e| e.to_str()) == Some("jsonl")
                && let Some((ms, mn, sz)) = stat_regular_within(&path, &canon_root)
            {
                out.push(CandidateFile {
                    kind: CandidateKind::Claude {
                        api_profile,
                        subagent: None,
                    },
                    path,
                    key_override: None,
                    mtime_sec: ms,
                    mtime_nsec: mn,
                    file_size: sz,
                    fingerprint_size: sz,
                });
            } else if meta.file_type().is_dir() && is_real_dir_within(&path, &canon_root) {
                let parent_session = item.file_name().to_string_lossy().into_owned();
                let subagents = path.join("subagents");
                if is_real_dir_within(&subagents, &canon_root)
                    && let Ok(subs) = fs::read_dir(&subagents)
                {
                    let resolved_map = resolve_claude_subagents_for_session(
                        &proj_path,
                        &parent_session,
                        &subagents,
                        &canon_root,
                    );
                    let parent_journal = proj_path.join(format!("{parent_session}.jsonl"));
                    for sub in subs.flatten() {
                        if out.len() >= MAX_DISCOVERED_CANDIDATES {
                            break;
                        }
                        let spath = sub.path();
                        if spath.extension().and_then(|e| e.to_str()) != Some("jsonl") {
                            continue;
                        }
                        let Some(agent_id) = spath
                            .file_stem()
                            .and_then(|s| s.to_str())
                            .and_then(|s| s.strip_prefix("agent-"))
                            .filter(|id| valid_claude_agent_id(id))
                        else {
                            continue;
                        };
                        let Some((sub_meta, enc_path)) = resolved_map.get(agent_id) else {
                            continue;
                        };
                        let Some(child_stat) = stat_regular_within(&spath, &canon_root) else {
                            continue;
                        };
                        let child_file_size = child_stat.2;
                        let mut stat = fold_aux_stat(child_stat, &parent_journal, &canon_root);
                        stat = fold_aux_stat(
                            stat,
                            &subagents.join(format!("agent-{agent_id}.meta.json")),
                            &canon_root,
                        );
                        if let Some(enc) = enc_path {
                            stat = fold_aux_stat(stat, enc, &canon_root);
                        }
                        out.push(CandidateFile {
                            kind: CandidateKind::Claude {
                                api_profile,
                                subagent: Some(sub_meta.clone()),
                            },
                            path: spath,
                            key_override: None,
                            mtime_sec: stat.0,
                            mtime_nsec: stat.1,
                            file_size: child_file_size,
                            fingerprint_size: stat.2,
                        });
                    }
                }
            }
        }
    }
}

fn oxa_id_from_jsonl_filename(path: &Path) -> Option<String> {
    let stem = path.file_stem()?.to_str()?;
    let id = stem.rsplit_once('_').map_or(stem, |(_, suffix)| suffix);
    (!id.is_empty()).then(|| id.to_owned())
}

fn collect_oxa_files(oxa_root: &Path, out: &mut Vec<CandidateFile>) {
    let Some(canon_root) = canonical_real_root_dir(oxa_root) else {
        return;
    };
    let Ok(route_dirs) = fs::read_dir(oxa_root) else {
        return;
    };
    for rdir_entry in route_dirs.flatten() {
        if out.len() >= MAX_DISCOVERED_CANDIDATES {
            break;
        }
        let route_dir = rdir_entry.path();
        if !is_real_dir_within(&route_dir, &canon_root) {
            continue;
        }
        let mut seen_jsonl_ids = HashSet::new();
        let sessions_dir = route_dir.join("sessions");
        if is_real_dir_within(&sessions_dir, &canon_root)
            && let Ok(cwd_dirs) = fs::read_dir(&sessions_dir)
        {
            for cwd_entry in cwd_dirs.flatten() {
                if out.len() >= MAX_DISCOVERED_CANDIDATES {
                    break;
                }
                let cwd_path = cwd_entry.path();
                if !is_real_dir_within(&cwd_path, &canon_root) {
                    continue;
                }
                let Ok(jfiles) = fs::read_dir(&cwd_path) else {
                    continue;
                };
                for jentry in jfiles.flatten() {
                    if out.len() >= MAX_DISCOVERED_CANDIDATES {
                        break;
                    }
                    let jpath = jentry.path();
                    if jpath.extension().and_then(|e| e.to_str()) != Some("jsonl") {
                        continue;
                    }
                    let Some(own_stat) = stat_regular_within(&jpath, &canon_root) else {
                        continue;
                    };
                    let own_file_size = own_stat.2;
                    let mut stat = own_stat;
                    if let Some(id) = oxa_id_from_jsonl_filename(&jpath) {
                        stat =
                            fold_aux_stat(stat, &route_dir.join(format!("{id}.json")), &canon_root);
                        stat = fold_aux_stat(
                            stat,
                            &route_dir.join(format!("route-{id}.json")),
                            &canon_root,
                        );
                        seen_jsonl_ids.insert(id);
                    }
                    out.push(CandidateFile {
                        kind: CandidateKind::OxaJsonl {
                            route_dir: route_dir.clone(),
                        },
                        path: jpath,
                        key_override: None,
                        mtime_sec: stat.0,
                        mtime_nsec: stat.1,
                        file_size: own_file_size,
                        fingerprint_size: stat.2,
                    });
                }
            }
        }

        // Fallback: `<route_dir>/<id>.json` without a `.jsonl` yet (never `route-*.json`!).
        let Ok(files) = fs::read_dir(&route_dir) else {
            continue;
        };
        for file in files.flatten() {
            if out.len() >= MAX_DISCOVERED_CANDIDATES {
                break;
            }
            let path = file.path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            if stem.is_empty() || stem.starts_with("route-") || seen_jsonl_ids.contains(stem) {
                continue;
            }
            let Some(own_stat) = stat_regular_within(&path, &canon_root) else {
                continue;
            };
            let own_file_size = own_stat.2;
            let stat = fold_aux_stat(
                own_stat,
                &route_dir.join(format!("route-{stem}.json")),
                &canon_root,
            );
            out.push(CandidateFile {
                kind: CandidateKind::OxaSavedJson {
                    route_dir: route_dir.clone(),
                    session_id: stem.to_owned(),
                },
                path,
                key_override: None,
                mtime_sec: stat.0,
                mtime_nsec: stat.1,
                file_size: own_file_size,
                fingerprint_size: stat.2,
            });
        }
    }
}

fn collect_opencode_files(
    opencode_root: &Path,
    durable: &HashMap<(Runtime, String), &DurableSessionMeta>,
    out: &mut Vec<CandidateFile>,
) {
    let Some(canon_root) = canonical_real_root_dir(opencode_root) else {
        return;
    };
    let Ok(profile_dirs) = fs::read_dir(opencode_root) else {
        return;
    };
    for pentry in profile_dirs.flatten() {
        if out.len() >= MAX_DISCOVERED_CANDIDATES {
            break;
        }
        let profile_root = pentry.path();
        if !is_real_dir_within(&profile_root, &canon_root) {
            continue;
        }
        let state_home = profile_root.join("state");
        if !is_real_dir_within(&state_home, &canon_root) {
            continue;
        }

        let mut seen_snapshot_ids = HashSet::new();
        let snapshots_dir = state_home.join("ox-transcripts");
        if is_real_dir_within(&snapshots_dir, &canon_root)
            && let Ok(snaps) = fs::read_dir(&snapshots_dir)
        {
            for sentry in snaps.flatten() {
                if out.len() >= MAX_DISCOVERED_CANDIDATES {
                    break;
                }
                let spath = sentry.path();
                if spath.extension().and_then(|e| e.to_str()) != Some("json") {
                    continue;
                }
                let Some((ms, mn, sz)) = stat_regular_within(&spath, &canon_root) else {
                    continue;
                };
                if let Some(stem) = spath.file_stem().and_then(|s| s.to_str()) {
                    seen_snapshot_ids.insert(stem.to_owned());
                }
                out.push(CandidateFile {
                    kind: CandidateKind::OpenCodeSnapshot {
                        profile_root: profile_root.clone(),
                    },
                    path: spath,
                    key_override: None,
                    mtime_sec: ms,
                    mtime_nsec: mn,
                    file_size: sz,
                    fingerprint_size: sz,
                });
            }
        }

        // Also inspect `<profile>/state/ox-host-sessions-v1.json` for hosted OpenCode sessions
        // that predate `ox-transcripts` snapshots (resolvable via durable host ledger or OpenCode 1.x JSON storage).
        let ledger_path = state_home.join("ox-host-sessions-v1.json");
        let Some((lms, lmn, lsz)) = stat_regular_within(&ledger_path, &canon_root) else {
            continue;
        };
        let Ok(bytes) = read_bounded_regular(&ledger_path, MAX_META_FILE_BYTES) else {
            continue;
        };
        let Ok(ledger_json) = serde_json::from_slice::<Value>(&bytes) else {
            continue;
        };
        let Some(sessions_obj) = ledger_json["sessions"].as_object() else {
            continue;
        };
        for (sid, rec) in sessions_obj {
            if out.len() >= MAX_DISCOVERED_CANDIDATES {
                break;
            }
            if seen_snapshot_ids.contains(sid) {
                continue;
            }
            if !durable.contains_key(&(Runtime::OpenCode, sid.clone())) {
                // Check if OpenCode 1.x JSON session metadata exists on disk with a directory
                let data_ses = profile_root.join("data/opencode/storage/session");
                if !is_real_dir_within(&data_ses, &canon_root) {
                    continue;
                }
            }
            let native_id = rec["native"].as_str().unwrap_or_default().to_owned();
            let title = rec["title"].as_str().unwrap_or_default().to_owned();
            let updated_at = rec["updated_at"].as_i64().unwrap_or(lms);
            out.push(CandidateFile {
                kind: CandidateKind::OpenCodeLedgerEntry {
                    profile_root: profile_root.clone(),
                    session_id: sid.clone(),
                    native_id,
                    title,
                    updated_at,
                },
                path: ledger_path.clone(),
                key_override: Some(format!("{}#{sid}", ledger_path.display())),
                mtime_sec: lms,
                mtime_nsec: lmn,
                file_size: lsz,
                fingerprint_size: lsz,
            });
        }
    }
}

#[derive(Clone, Debug)]
struct AgyCatalogMeta {
    cwd: PathBuf,
    title: Option<String>,
    parent_id: Option<String>,
}

fn load_antigravity_catalog(desktop_dir: &Path) -> HashMap<String, AgyCatalogMeta> {
    let mut map = HashMap::new();
    let Ok(bytes) = read_bounded_regular(
        &desktop_dir.join("antigravity-sessions.json"),
        MAX_META_FILE_BYTES,
    ) else {
        return map;
    };
    let Ok(val) = serde_json::from_slice::<Value>(&bytes) else {
        return map;
    };
    let rows = val
        .as_array()
        .or_else(|| val["sessions"].as_array())
        .cloned()
        .unwrap_or_default();
    for row in rows {
        let Some(id) = row["id"].as_str() else {
            continue;
        };
        let Some(cwd) = row["cwd"]
            .as_str()
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
        else {
            continue;
        };
        let canon = cwd.canonicalize().unwrap_or(cwd);
        let title = row["name"]
            .as_str()
            .or_else(|| row["title"].as_str())
            .or_else(|| row["preview"].as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let parent_id = row["parent_thread_id"]
            .as_str()
            .or_else(|| row["parentThreadId"].as_str())
            .map(str::to_owned);
        map.insert(
            id.to_owned(),
            AgyCatalogMeta {
                cwd: canon,
                title,
                parent_id,
            },
        );
    }
    map
}

fn load_custom_titles(desktop_dir: &Path) -> HashMap<String, String> {
    let mut out = HashMap::new();
    let Ok(bytes) = read_bounded_regular(&desktop_dir.join("titles"), MAX_META_FILE_BYTES) else {
        return out;
    };
    if let Ok(val) = serde_json::from_slice::<Value>(&bytes)
        && let Some(obj) = val.as_object()
    {
        for (k, v) in obj {
            if let Some(title) = v.as_str().or_else(|| v["title"].as_str()) {
                out.insert(k.clone(), title.to_owned());
            }
        }
    }
    out
}

fn open_nonblocking_regular(path: &Path) -> io::Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::other("not a regular file"));
    }
    Ok(file)
}

fn push_decoded_jsonl_line(lines: &mut Vec<String>, raw_line: &[u8]) {
    let raw_line = raw_line.strip_suffix(b"\r").unwrap_or(raw_line);
    match std::str::from_utf8(raw_line) {
        Ok(s) => {
            let trimmed = s.trim_end();
            if !trimmed.trim().is_empty() {
                lines.push(trimmed.to_owned());
            }
        }
        Err(_) => {
            let lossy = String::from_utf8_lossy(raw_line);
            let trimmed = lossy.trim_end();
            if !trimmed.trim().is_empty() {
                lines.push(trimmed.to_owned());
            }
        }
    }
}

/// Read bounded head + tail lines of a large `.jsonl` without loading multi-MB files into memory.
fn read_bounded_jsonl_lines(path: &Path, total_size: u64) -> io::Result<Vec<String>> {
    let mut file = open_nonblocking_regular(path)?;
    let total_size = total_size.min(file.metadata()?.len());
    let mut lines = Vec::new();
    let max_combined = MAX_HEAD_READ_BYTES + MAX_TAIL_READ_BYTES;
    if total_size <= max_combined {
        let mut raw = Vec::with_capacity(total_size as usize);
        (&mut file).take(max_combined).read_to_end(&mut raw)?;
        let slice = if (raw.len() as u64) == max_combined
            && file.metadata().is_ok_and(|m| m.len() > max_combined)
        {
            match raw.iter().rposition(|&b| b == b'\n') {
                Some(last_nl) => &raw[..last_nl],
                None => &[][..],
            }
        } else {
            &raw[..]
        };
        for raw_line in slice.split(|&b| b == b'\n') {
            push_decoded_jsonl_line(&mut lines, raw_line);
        }
        return Ok(lines);
    }

    // Read head chunk as raw bytes and discard the trailing incomplete line after the final `\n`
    // so a multibyte UTF-8 character split at `MAX_HEAD_READ_BYTES` never fails with `InvalidData`.
    {
        let mut head_raw = Vec::with_capacity(MAX_HEAD_READ_BYTES as usize);
        (&mut file)
            .take(MAX_HEAD_READ_BYTES)
            .read_to_end(&mut head_raw)?;
        if let Some(last_nl) = head_raw.iter().rposition(|&b| b == b'\n') {
            for raw_line in head_raw[..last_nl].split(|&b| b == b'\n') {
                push_decoded_jsonl_line(&mut lines, raw_line);
            }
        }
    }

    // Seek 1 byte before `tail_start` so we can detect whether `tail_start` already sits on a
    // record boundary (`\n`), preserving aligned tail records while still discarding mid-line
    // fragments (and any multibyte UTF-8 split at `tail_start`).
    let tail_start = total_size.saturating_sub(MAX_TAIL_READ_BYTES);
    let check_start = tail_start.saturating_sub(1);
    let prefix_bytes = tail_start - check_start;
    file.seek(SeekFrom::Start(check_start))?;
    let mut tail_raw = Vec::with_capacity((MAX_TAIL_READ_BYTES + prefix_bytes) as usize);
    file.take(MAX_TAIL_READ_BYTES + prefix_bytes)
        .read_to_end(&mut tail_raw)?;
    let tail_slice = if prefix_bytes == 1 {
        if tail_raw.first() == Some(&b'\n') {
            &tail_raw[1..]
        } else if let Some(first_nl) = tail_raw.iter().position(|&b| b == b'\n') {
            &tail_raw[first_nl + 1..]
        } else {
            &[][..]
        }
    } else {
        &tail_raw[..]
    };
    for raw_line in tail_slice.split(|&b| b == b'\n') {
        push_decoded_jsonl_line(&mut lines, raw_line);
    }
    Ok(lines)
}

fn load_claude_api_aliases(sources: &TranscriptSources) -> HashMap<(PathBuf, String), String> {
    let Some(codex_home) = &sources.codex_home else {
        return HashMap::new();
    };
    let routes_path = sources.desktop_dir.join("claude-routes.json");
    let Ok(file) = open_nonblocking_regular(&routes_path) else {
        return HashMap::new();
    };
    if !file
        .metadata()
        .is_ok_and(|meta| meta.len() <= MAX_META_FILE_BYTES)
    {
        return HashMap::new();
    }
    drop(file);
    let relay_profile = codex_home.join("ox-clients/claude");
    ox_desk_core::claude::catalog::Bindings::new(routes_path)
        .aliases(&relay_profile)
        .unwrap_or_default()
}

#[derive(Default)]
struct ConfiguredApiAliases {
    known_aliases: HashSet<String>,
    discovery_vendor_prefixes: HashSet<String>,
    vendor_upstream_to_alias: HashMap<(String, String), String>,
    upstream_to_alias: HashMap<String, Option<String>>,
}

impl ConfiguredApiAliases {
    fn load(codex_home: Option<&Path>) -> Self {
        let Some(dir) = codex_home else {
            return Self::default();
        };
        let Ok(bytes) = read_bounded_regular(&dir.join("codeox.toml"), MAX_META_FILE_BYTES) else {
            return Self::default();
        };
        let Ok(text) = String::from_utf8(bytes) else {
            return Self::default();
        };
        let Ok(doc) = toml_edit::Document::parse(text) else {
            return Self::default();
        };
        let mut out = Self::default();
        let Some(providers) = doc
            .get("providers")
            .and_then(toml_edit::Item::as_table_like)
        else {
            return out;
        };
        for (vendor_key, vendor_item) in providers.iter() {
            if vendor_key.trim().is_empty() {
                continue;
            }
            let Some(vendor_tbl) = vendor_item.as_table_like() else {
                continue;
            };
            let discovery = vendor_tbl
                .get("discovery")
                .and_then(toml_edit::Item::as_bool)
                .unwrap_or(true);
            if discovery {
                out.discovery_vendor_prefixes.insert(vendor_key.to_owned());
            }
            let iter_models: Vec<&dyn toml_edit::TableLike> = match vendor_tbl.get("models") {
                Some(toml_edit::Item::ArrayOfTables(aot)) => {
                    aot.iter().map(|t| t as &dyn toml_edit::TableLike).collect()
                }
                Some(toml_edit::Item::Value(toml_edit::Value::Array(arr))) => arr
                    .iter()
                    .filter_map(|v| {
                        if let toml_edit::Value::InlineTable(it) = v {
                            Some(it as &dyn toml_edit::TableLike)
                        } else {
                            None
                        }
                    })
                    .collect(),
                _ => Vec::new(),
            };
            for model_tbl in iter_models {
                let Some(id) = model_tbl
                    .get("id")
                    .and_then(toml_edit::Item::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                else {
                    continue;
                };
                let explicit = model_tbl
                    .get("alias")
                    .and_then(toml_edit::Item::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                let alias = explicit
                    .map(str::to_owned)
                    .unwrap_or_else(|| format!("{vendor_key}/{id}"));
                out.known_aliases.insert(alias.clone());
                out.vendor_upstream_to_alias
                    .insert((vendor_key.to_owned(), id.to_owned()), alias.clone());
                match out.upstream_to_alias.entry(id.to_owned()) {
                    std::collections::hash_map::Entry::Vacant(e) => {
                        e.insert(Some(alias));
                    }
                    std::collections::hash_map::Entry::Occupied(mut e) => {
                        if e.get().as_deref() != Some(alias.as_str()) {
                            e.insert(None);
                        }
                    }
                }
            }
        }
        out
    }

    fn resolve_static(&self, model: &str) -> Option<String> {
        let trimmed = model.trim();
        if trimmed.is_empty() || trimmed == "<synthetic>" {
            return None;
        }
        if self.known_aliases.contains(trimmed) {
            return Some(trimmed.to_owned());
        }
        if let Some((prefix, rest)) = trimmed.split_once('/')
            && !rest.is_empty()
            && let Some(alias) = self
                .vendor_upstream_to_alias
                .get(&(prefix.to_owned(), rest.to_owned()))
        {
            return Some(alias.clone());
        }
        self.upstream_to_alias.get(trimmed).and_then(Clone::clone)
    }

    fn resolve_discovered_prefix(&self, model: &str) -> Option<String> {
        let trimmed = model.trim();
        if trimmed.is_empty() || trimmed == "<synthetic>" {
            return None;
        }
        if let Some((prefix, rest)) = trimmed.split_once('/')
            && !rest.is_empty()
            && self.discovery_vendor_prefixes.contains(prefix)
        {
            return Some(trimmed.to_owned());
        }
        None
    }

    fn resolve_hints(&self, hints: &[String]) -> Option<String> {
        for hint in hints {
            if let Some(alias) = self.resolve_static(hint) {
                return Some(alias);
            }
        }
        for hint in hints {
            if let Some(alias) = self.resolve_discovered_prefix(hint) {
                return Some(alias);
            }
        }
        None
    }
}

fn non_empty_api_route(route: &Route, expected_runtime: Runtime) -> Option<Route> {
    if route.runtime != expected_runtime {
        return None;
    }
    match &route.billing {
        Billing::Api(alias) if !alias.trim().is_empty() => Some(route.clone()),
        _ => None,
    }
}

struct ApiRouteResolver<'a> {
    claude_bindings: HashMap<(PathBuf, String), String>,
    configured: ConfiguredApiAliases,
    durable_by_scope_id: HashMap<(PathBuf, Runtime, String), Route>,
    durable_by_runtime_id: &'a HashMap<(Runtime, String), &'a DurableSessionMeta>,
    overlay_by_scope_id: HashMap<(PathBuf, Runtime, String), Route>,
    overlay_by_runtime_id: HashMap<(Runtime, String), (PathBuf, Route)>,
}

impl<'a> ApiRouteResolver<'a> {
    fn new(
        sources: &TranscriptSources,
        durable: &'a [DurableSessionMeta],
        durable_by_runtime_id: &'a HashMap<(Runtime, String), &'a DurableSessionMeta>,
        overlays: &[LiveSessionOverlay],
    ) -> Self {
        let mut durable_by_scope_id = HashMap::new();
        for meta in durable {
            if let Some(route) = non_empty_api_route(&meta.scope.route, meta.scope.route.runtime) {
                let canon = meta
                    .scope
                    .project
                    .canonicalize()
                    .unwrap_or_else(|_| meta.scope.project.clone());
                durable_by_scope_id
                    .entry((canon, route.runtime, meta.thread_id.clone()))
                    .or_insert(route);
            }
        }
        let mut overlay_by_scope_id = HashMap::new();
        let mut overlay_by_runtime_id = HashMap::new();
        for ov in overlays {
            if let Some(route) = non_empty_api_route(&ov.scope.route, ov.scope.route.runtime) {
                let canon = ov
                    .scope
                    .project
                    .canonicalize()
                    .unwrap_or_else(|_| ov.scope.project.clone());
                overlay_by_scope_id
                    .entry((canon.clone(), route.runtime, ov.thread_id.clone()))
                    .or_insert_with(|| route.clone());
                overlay_by_runtime_id
                    .entry((route.runtime, ov.thread_id.clone()))
                    .or_insert((canon, route));
            }
        }
        Self {
            claude_bindings: load_claude_api_aliases(sources),
            configured: ConfiguredApiAliases::load(sources.codex_home.as_deref()),
            durable_by_scope_id,
            durable_by_runtime_id,
            overlay_by_scope_id,
            overlay_by_runtime_id,
        }
    }

    fn durable_api_route(&self, runtime: Runtime, project: &Path, id: &str) -> Option<Route> {
        if let Some(r) =
            self.durable_by_scope_id
                .get(&(project.to_path_buf(), runtime, id.to_owned()))
        {
            return Some(r.clone());
        }
        let dmeta = self.durable_by_runtime_id.get(&(runtime, id.to_owned()))?;
        let canon = dmeta
            .scope
            .project
            .canonicalize()
            .unwrap_or_else(|_| dmeta.scope.project.clone());
        if ox_desk_core::projects::contains(&canon, project)
            || ox_desk_core::projects::contains(project, &canon)
        {
            return non_empty_api_route(&dmeta.scope.route, runtime);
        }
        None
    }

    fn overlay_api_route(&self, runtime: Runtime, project: &Path, id: &str) -> Option<Route> {
        if let Some(r) =
            self.overlay_by_scope_id
                .get(&(project.to_path_buf(), runtime, id.to_owned()))
        {
            return Some(r.clone());
        }
        let (canon, route) = self.overlay_by_runtime_id.get(&(runtime, id.to_owned()))?;
        if ox_desk_core::projects::contains(canon, project)
            || ox_desk_core::projects::contains(project, canon)
        {
            return Some(route.clone());
        }
        None
    }

    fn resolve_authoritative(
        &self,
        runtime: Runtime,
        project: &Path,
        thread_id: &str,
        parent_thread_id: Option<&str>,
    ) -> Option<Route> {
        if runtime == Runtime::Claude {
            fn strip_claude_prefix(id: &str) -> &str {
                id.strip_prefix("claude:api:")
                    .or_else(|| id.strip_prefix("claude:subscription:"))
                    .unwrap_or(id)
            }
            fn root_claude_uuid(id: &str) -> &str {
                let stripped = strip_claude_prefix(id);
                stripped.split('/').next().unwrap_or(stripped)
            }
            let raw_id = root_claude_uuid(thread_id);
            if let Some(alias) = self
                .claude_bindings
                .get(&(project.to_path_buf(), raw_id.to_owned()))
                .filter(|a| !a.trim().is_empty())
            {
                return Some(Runtime::Claude.route(Some(alias.clone())));
            }
            if let Some(parent) = parent_thread_id
                && let Some(alias) = self
                    .claude_bindings
                    .get(&(project.to_path_buf(), root_claude_uuid(parent).to_owned()))
                    .filter(|a| !a.trim().is_empty())
            {
                return Some(Runtime::Claude.route(Some(alias.clone())));
            }
        }
        if let Some(route) = self.durable_api_route(runtime, project, thread_id) {
            return Some(route);
        }
        if let Some(parent) = parent_thread_id
            && let Some(route) = self.durable_api_route(runtime, project, parent)
        {
            return Some(route);
        }
        if runtime == Runtime::Claude
            && let Some((root_owner, _)) = thread_id.split_once('/')
            && let Some(route) = self.durable_api_route(runtime, project, root_owner)
        {
            return Some(route);
        }
        None
    }

    /// Resolve `(Route, cacheable)` for an API transcript without ever treating an
    /// unbound native model string or literal `"api"` as a billing route alias.
    fn resolve_for_candidate(
        &self,
        runtime: Runtime,
        project: &Path,
        thread_id: &str,
        parent_thread_id: Option<&str>,
        model_hints: &[String],
    ) -> Option<(Route, bool)> {
        if let Some(route) =
            self.resolve_authoritative(runtime, project, thread_id, parent_thread_id)
        {
            return Some((route, true));
        }
        if let Some(alias) = self.configured.resolve_hints(model_hints) {
            return Some((runtime.route(Some(alias)), true));
        }
        if let Some(route) = self.overlay_api_route(runtime, project, thread_id) {
            return Some((route, false));
        }
        if let Some(parent) = parent_thread_id
            && let Some(route) = self.overlay_api_route(runtime, project, parent)
        {
            return Some((route, false));
        }
        if runtime == Runtime::Claude
            && let Some((root_owner, _)) = thread_id.split_once('/')
            && let Some(route) = self.overlay_api_route(runtime, project, root_owner)
        {
            return Some((route, false));
        }
        None
    }
}

fn parse_candidate(
    candidate: &CandidateFile,
    agy_catalog: &HashMap<String, AgyCatalogMeta>,
    durable: &HashMap<(Runtime, String), &DurableSessionMeta>,
    api_resolver: &ApiRouteResolver<'_>,
) -> Option<(IndexedDoc, bool)> {
    match &candidate.kind {
        CandidateKind::Codex { api_profile } => {
            parse_codex_jsonl(candidate, *api_profile, api_resolver)
        }
        CandidateKind::Claude {
            api_profile,
            subagent,
        } => parse_claude_jsonl(candidate, *api_profile, subagent.as_ref(), api_resolver),
        CandidateKind::Antigravity { session_id } => {
            parse_antigravity_jsonl(candidate, session_id, agy_catalog.get(session_id))
                .map(|d| (d, true))
        }
        CandidateKind::OxaJsonl { route_dir } => {
            parse_oxa_jsonl(candidate, route_dir, durable).map(|d| (d, true))
        }
        CandidateKind::OxaSavedJson {
            route_dir,
            session_id,
        } => parse_oxa_saved_json(candidate, route_dir, session_id, durable).map(|d| (d, true)),
        CandidateKind::OpenCodeSnapshot { profile_root } => {
            parse_opencode_snapshot(candidate, profile_root, durable).map(|d| (d, true))
        }
        CandidateKind::OpenCodeLedgerEntry {
            profile_root,
            session_id,
            native_id,
            title,
            updated_at,
        } => parse_opencode_ledger_entry(
            candidate,
            profile_root,
            session_id,
            native_id,
            title,
            *updated_at,
            durable,
        )
        .map(|d| (d, true)),
    }
}

fn append_clean_text(buf: &mut String, piece: &str) {
    let trimmed = piece.trim();
    if trimmed.is_empty() || buf.len() >= MAX_TEXT_PER_DOC {
        return;
    }
    if !buf.is_empty() {
        buf.push('\n');
    }
    let remain = MAX_TEXT_PER_DOC.saturating_sub(buf.len());
    buf.push_str(cap_utf8_slice(trimmed, remain));
}

fn extract_json_strings(val: &Value, buf: &mut String) {
    if buf.len() >= MAX_TEXT_PER_DOC {
        return;
    }
    match val {
        Value::String(s) => append_clean_text(buf, s),
        Value::Array(arr) => {
            for item in arr {
                if buf.len() >= MAX_TEXT_PER_DOC {
                    break;
                }
                extract_json_strings(item, buf);
            }
        }
        Value::Object(map) => {
            for key in [
                "text",
                "message",
                "command",
                "output",
                "aggregated_output",
                "content",
                "summary",
                "input",
                "query",
                "path",
            ] {
                if buf.len() >= MAX_TEXT_PER_DOC {
                    break;
                }
                if let Some(v) = map.get(key) {
                    extract_json_strings(v, buf);
                }
            }
        }
        _ => {}
    }
}

fn strip_ox_context(text: &str) -> &str {
    text.split("\n\n<ox-context>\n").next().unwrap_or(text)
}

fn codex_field<'a>(value: &'a Value, camel: &str, snake: &str) -> &'a Value {
    value
        .get(camel)
        .filter(|v| !v.is_null())
        .unwrap_or(&value[snake])
}

fn codex_subagent_source(source: &Value) -> Option<&Value> {
    let subagent = codex_field(source, "subAgent", "subagent");
    (!subagent.is_null()).then_some(subagent)
}

fn codex_guardian_source(source: Option<&str>) -> bool {
    matches!(source, Some("guardian_review" | "guardianReview"))
}

fn codex_spawn_parent(source: &Value) -> Option<&str> {
    let spawn = codex_field(
        codex_subagent_source(source)?,
        "threadSpawn",
        "thread_spawn",
    );
    codex_field(spawn, "parentThreadId", "parent_thread_id")
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn codex_header_parent(payload: &Value) -> Option<String> {
    codex_field(payload, "parentThreadId", "parent_thread_id")
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| codex_spawn_parent(&payload["source"]))
        .map(str::to_owned)
}

fn codex_header_is_subagent(payload: &Value) -> bool {
    codex_subagent_source(&payload["source"]).is_some()
        || codex_guardian_source(codex_field(payload, "threadSource", "thread_source").as_str())
}

fn parse_codex_jsonl(
    candidate: &CandidateFile,
    api_profile: bool,
    api_resolver: &ApiRouteResolver<'_>,
) -> Option<(IndexedDoc, bool)> {
    let lines = read_bounded_jsonl_lines(&candidate.path, candidate.file_size).ok()?;
    let mut saw_header = false;
    let mut thread_id: Option<String> = None;
    let mut cwd: Option<PathBuf> = None;
    let mut meta_model: Option<String> = None;
    let mut turn_model: Option<String> = None;
    let mut parent_id: Option<String> = None;
    let mut is_subagent = false;
    let mut explicit_title: Option<String> = None;
    let mut agent_nickname: Option<String> = None;
    let mut first_user_title: Option<String> = None;
    let mut text = String::new();

    for line in &lines {
        let Ok(row) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let payload = row.get("payload").unwrap_or(&row);
        if !saw_header
            && (row["type"] == "session_meta"
                || (payload.get("cwd").is_some() && thread_id.is_none()))
        {
            saw_header = true;
            if let Some(id) = payload["id"].as_str().filter(|s| !s.is_empty()) {
                thread_id = Some(id.to_owned());
            }
            if let Some(dir) = payload["cwd"]
                .as_str()
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
            {
                cwd = Some(dir);
            }
            if meta_model.is_none()
                && let Some(m) = payload["model"].as_str().filter(|s| !s.is_empty())
            {
                meta_model = Some(m.to_owned());
            }
            parent_id = codex_header_parent(payload);
            is_subagent = codex_header_is_subagent(payload);
            if let Some(name) = payload["name"].as_str().filter(|s| !s.trim().is_empty()) {
                explicit_title = Some(name.trim().to_owned());
            }
            if let Some(nick) = codex_field(payload, "agentNickname", "agent_nickname")
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                agent_nickname = Some(nick.to_owned());
            }
        } else if row["type"] == "turn_context" && turn_model.is_none() {
            if cwd.is_none()
                && let Some(dir) = payload["cwd"]
                    .as_str()
                    .map(PathBuf::from)
                    .filter(|p| p.is_absolute())
            {
                cwd = Some(dir);
            }
            if let Some(m) = payload["model"].as_str().filter(|s| !s.is_empty()) {
                turn_model = Some(m.to_owned());
            }
        }
        if explicit_title.is_none()
            && first_user_title.is_none()
            && (payload["role"] == "user" || row["type"] == "user_message")
        {
            let mut first = String::new();
            extract_json_strings(payload, &mut first);
            let cleaned = strip_ox_context(&first);
            if let Some(line1) = cleaned.lines().map(str::trim).find(|l| !l.is_empty()) {
                first_user_title = Some(line1.chars().take(120).collect());
            }
        }
        extract_json_strings(payload, &mut text);
    }

    let raw_cwd = cwd?;
    let project = raw_cwd.canonicalize().unwrap_or(raw_cwd);
    let id = thread_id.or_else(|| {
        candidate
            .path
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
    })?;
    let parent_id = parent_id.filter(|p| p != &id);
    let mut model_hints = Vec::new();
    if api_profile {
        for m in [turn_model, meta_model].into_iter().flatten() {
            if !model_hints.contains(&m) {
                model_hints.push(m);
            }
        }
    }
    let (route, cacheable) = if api_profile {
        api_resolver.resolve_for_candidate(
            Runtime::Codex,
            &project,
            &id,
            parent_id.as_deref(),
            &model_hints,
        )?
    } else {
        (Route::CODEX_SUBSCRIPTION, true)
    };
    // Match `ox_desk_core::codex::history::catalog_row`: subagents with a resolved
    // `parent_thread_id` classify as subordinate subagents via `parent_thread_id`,
    // while parentless subagents (e.g. parentless Guardian reviews / orphan subagent
    // markers) set `worker = true` so they group as workers instead of independent leads.
    let worker = parent_id.is_none() && is_subagent;
    let title = explicit_title
        .or(agent_nickname)
        .or(first_user_title)
        .unwrap_or_else(|| "Untitled thread".into());
    Some((
        IndexedDoc {
            source_key: candidate.key(),
            source_path: Some(candidate.path.clone()),
            mtime_sec: candidate.mtime_sec,
            mtime_nsec: candidate.mtime_nsec,
            file_size: candidate.fingerprint_size,
            project,
            route,
            thread_id: id,
            parent_thread_id: parent_id,
            worker,
            model_hints,
            title,
            updated_at: candidate.mtime_sec,
            text,
        },
        cacheable,
    ))
}

fn parse_claude_jsonl(
    candidate: &CandidateFile,
    api_profile: bool,
    subagent: Option<&ClaudeSubagentMeta>,
    api_resolver: &ApiRouteResolver<'_>,
) -> Option<(IndexedDoc, bool)> {
    let lines = read_bounded_jsonl_lines(&candidate.path, candidate.file_size).ok()?;
    let stem = candidate.path.file_stem()?.to_string_lossy().into_owned();
    let mut session_id = stem;
    let mut cwd: Option<PathBuf> = None;
    let mut requested_model: Option<String> = None;
    let mut native_model: Option<String> = None;
    let mut saw_assistant = false;
    let mut title: Option<String> = None;
    let mut first_user: Option<String> = None;
    let mut text = String::new();

    for line in &lines {
        let Ok(row) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if subagent.is_none()
            && let Some(sid) = row["sessionId"].as_str().filter(|s| !s.is_empty())
        {
            session_id = sid.to_owned();
        }
        if cwd.is_none()
            && let Some(dir) = row["cwd"]
                .as_str()
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
        {
            cwd = Some(dir);
        }
        if let Some(custom) = row["customTitle"]
            .as_str()
            .or_else(|| row["aiTitle"].as_str())
            .or_else(|| row["summary"].as_str())
            .filter(|s| !s.trim().is_empty())
        {
            title = Some(custom.trim().chars().take(120).collect());
        }
        let rtype = row["type"].as_str().unwrap_or_default();
        if rtype == "assistant" && row["message"]["model"] != "<synthetic>" && !saw_assistant {
            saw_assistant = true;
            if let Some(req) = row["requestedModel"].as_str().filter(|s| !s.is_empty()) {
                requested_model = Some(req.to_owned());
            }
            if let Some(m) = row["message"]["model"].as_str().filter(|s| !s.is_empty()) {
                native_model = Some(m.to_owned());
            }
        }
        if matches!(rtype, "user" | "assistant") {
            let content = &row["message"]["content"];
            let mut msg_buf = String::new();
            extract_json_strings(content, &mut msg_buf);
            let cleaned = if rtype == "user" {
                strip_ox_context(&msg_buf)
            } else {
                msg_buf.as_str()
            };
            if rtype == "user"
                && row["isMeta"] != true
                && first_user.is_none()
                && let Some(l1) = cleaned.lines().map(str::trim).find(|l| !l.is_empty())
            {
                first_user = Some(l1.chars().take(120).collect());
            }
            append_clean_text(&mut text, cleaned);
        }
    }

    let raw_cwd = subagent.and_then(|s| s.parent_cwd.clone()).or(cwd)?;
    let project = raw_cwd.canonicalize().unwrap_or(raw_cwd);
    let scope_tag = if api_profile { "api" } else { "subscription" };
    let (thread_id, parent_thread_id, worker, sub_desc) = match subagent {
        Some(sub) => {
            let owner = if sub.root_session.starts_with("claude:") {
                sub.root_session.clone()
            } else {
                format!("claude:{scope_tag}:{}", sub.root_session)
            };
            let child_id = format!("{owner}/{}", sub.tool_use_id);
            let parent_id = match &sub.parent_tool_use_id {
                Some(pt) => format!("{owner}/{pt}"),
                None => owner,
            };
            (child_id, Some(parent_id), true, sub.description.clone())
        }
        None => {
            let tid = if session_id.starts_with("claude:") {
                session_id
            } else {
                format!("claude:{scope_tag}:{session_id}")
            };
            (tid, None, false, None)
        }
    };
    let mut model_hints = Vec::new();
    if api_profile {
        for m in [requested_model, native_model].into_iter().flatten().chain(
            subagent
                .into_iter()
                .flat_map(|s| s.parent_model_hints.iter().cloned()),
        ) {
            if !model_hints.contains(&m) {
                model_hints.push(m);
            }
        }
    }
    let (route, cacheable) = if api_profile {
        api_resolver.resolve_for_candidate(
            Runtime::Claude,
            &project,
            &thread_id,
            parent_thread_id.as_deref(),
            &model_hints,
        )?
    } else {
        (Runtime::Claude.route(None), true)
    };
    let resolved_title = title.or(sub_desc).or(first_user).unwrap_or_else(|| {
        if worker {
            "Claude agent".into()
        } else {
            "Untitled thread".into()
        }
    });
    Some((
        IndexedDoc {
            source_key: candidate.key(),
            source_path: Some(candidate.path.clone()),
            mtime_sec: candidate.mtime_sec,
            mtime_nsec: candidate.mtime_nsec,
            file_size: candidate.fingerprint_size,
            project,
            route,
            thread_id,
            parent_thread_id,
            worker,
            model_hints,
            title: resolved_title,
            updated_at: candidate.mtime_sec,
            text,
        },
        cacheable,
    ))
}

fn parse_antigravity_jsonl(
    candidate: &CandidateFile,
    session_id: &str,
    catalog_meta: Option<&AgyCatalogMeta>,
) -> Option<IndexedDoc> {
    let lines = read_bounded_jsonl_lines(&candidate.path, candidate.file_size).ok()?;
    let mut inferred_cwd: Option<PathBuf> = catalog_meta.map(|m| m.cwd.clone());
    let mut first_user: Option<String> = None;
    let mut text = String::new();

    for line in &lines {
        let Ok(row) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if inferred_cwd.is_none()
            && let Some(uris) = row
                .pointer("/workspaceUris")
                .or_else(|| row.pointer("/metadata/workspaceUris"))
                .and_then(Value::as_array)
        {
            for uri in uris {
                if let Some(p) = uri
                    .as_str()
                    .and_then(|u| u.strip_prefix("file://"))
                    .map(PathBuf::from)
                    .filter(|p| p.is_absolute())
                {
                    inferred_cwd = Some(p.canonicalize().unwrap_or(p));
                    break;
                }
            }
        }
        let mut chunk = String::new();
        extract_json_strings(&row, &mut chunk);
        if first_user.is_none()
            && (row["type"] == "USER_INPUT" || row["role"] == "user")
            && let Some(l1) = strip_ox_context(&chunk)
                .lines()
                .map(str::trim)
                .find(|l| !l.is_empty())
        {
            first_user = Some(l1.chars().take(120).collect());
        }
        append_clean_text(&mut text, &chunk);
    }

    let project = inferred_cwd?;
    let parent_thread_id = catalog_meta.and_then(|m| m.parent_id.clone());
    let worker = parent_thread_id.is_some();
    let title = catalog_meta
        .and_then(|m| m.title.clone())
        .or(first_user)
        .unwrap_or_else(|| "Untitled thread".into());
    Some(IndexedDoc {
        source_key: candidate.key(),
        source_path: Some(candidate.path.clone()),
        mtime_sec: candidate.mtime_sec,
        mtime_nsec: candidate.mtime_nsec,
        file_size: candidate.fingerprint_size,
        project,
        route: Runtime::Antigravity.route(None),
        thread_id: session_id.to_owned(),
        parent_thread_id,
        worker,
        model_hints: Vec::new(),
        title,
        updated_at: candidate.mtime_sec,
        text,
    })
}

fn read_oxa_sidecars(
    route_dir: &Path,
    session_id: &str,
) -> (Option<PathBuf>, Option<String>, Option<String>, Option<i64>) {
    let mut project = None;
    let mut alias = None;
    let mut saved_title = None;
    let mut saved_updated = None;

    if let Ok(bytes) = read_bounded_regular(
        &route_dir.join(format!("route-{session_id}.json")),
        64 * 1024,
    ) && let Ok(route_json) = serde_json::from_slice::<Value>(&bytes)
    {
        if let Some(p) = route_json["project"]
            .as_str()
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
        {
            project = Some(p.canonicalize().unwrap_or(p));
        }
        if let Some(a) = route_json["alias"].as_str().filter(|s| !s.is_empty()) {
            alias = Some(a.to_owned());
        }
    }

    if let Ok(bytes) =
        read_bounded_regular(&route_dir.join(format!("{session_id}.json")), 64 * 1024)
        && let Ok(saved_json) = serde_json::from_slice::<Value>(&bytes)
    {
        if let Some(t) = saved_json["title"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            saved_title = Some(t.to_owned());
        }
        if let Some(ts) = saved_json["updated_at"].as_i64() {
            saved_updated = Some(ts);
        }
    }

    (project, alias, saved_title, saved_updated)
}

/// Parse real `oxa-host` (`oxa_session::FsStore` v3) JSONL files (`sessions/<--cwd-->/<ts>_<id>.jsonl`)
/// joined with `<route_dir>/route-<id>.json`, `<route_dir>/<id>.json`, and host durable metadata.
fn parse_oxa_jsonl(
    candidate: &CandidateFile,
    route_dir: &Path,
    durable: &HashMap<(Runtime, String), &DurableSessionMeta>,
) -> Option<IndexedDoc> {
    let lines = read_bounded_jsonl_lines(&candidate.path, candidate.file_size).ok()?;
    let mut session_id = oxa_id_from_jsonl_filename(&candidate.path);
    let mut cwd: Option<PathBuf> = None;
    let mut parent_id: Option<String> = None;
    let mut first_user: Option<String> = None;
    let mut text = String::new();

    for line in &lines {
        let Ok(row) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        match row["type"].as_str().unwrap_or_default() {
            "session" => {
                if let Some(id) = row["id"].as_str().filter(|s| !s.is_empty()) {
                    session_id = Some(id.to_owned());
                }
                if let Some(dir) = row["cwd"]
                    .as_str()
                    .map(PathBuf::from)
                    .filter(|p| p.is_absolute())
                {
                    cwd = Some(dir.canonicalize().unwrap_or(dir));
                }
                if let Some(p) = row["parentSession"]
                    .as_str()
                    .or_else(|| row["parent"].as_str())
                    .filter(|s| !s.is_empty())
                {
                    parent_id = Some(p.to_owned());
                }
            }
            "message" => {
                let msg = &row["message"];
                let role = msg["role"].as_str().unwrap_or_default();
                if role == "system" {
                    continue;
                }
                let mut msg_buf = String::new();
                extract_json_strings(&msg["content"], &mut msg_buf);
                for key in ["command", "output"] {
                    if let Some(v) = msg.get(key) {
                        extract_json_strings(v, &mut msg_buf);
                    }
                }
                let cleaned = if role == "user" {
                    strip_ox_context(&msg_buf)
                } else {
                    msg_buf.as_str()
                };
                if role == "user"
                    && first_user.is_none()
                    && let Some(l1) = cleaned.lines().map(str::trim).find(|l| !l.is_empty())
                {
                    first_user = Some(l1.chars().take(120).collect());
                }
                append_clean_text(&mut text, cleaned);
            }
            "compaction" | "branch_summary" => {
                if let Some(summary) = row["summary"].as_str() {
                    append_clean_text(&mut text, summary);
                }
            }
            "shown" => {
                if let Some(shown) = row["text"].as_str() {
                    append_clean_text(&mut text, shown);
                }
            }
            _ => {}
        }
    }

    let id = session_id?;
    let (sidecar_proj, sidecar_alias, saved_title, saved_updated) =
        read_oxa_sidecars(route_dir, &id);
    let dmeta = durable.get(&(Runtime::Oxa, id.clone())).copied();

    let project = cwd.or(sidecar_proj).or_else(|| {
        dmeta.map(|m| {
            m.scope
                .project
                .canonicalize()
                .unwrap_or_else(|_| m.scope.project.clone())
        })
    })?;
    let route = if let Some(alias) = sidecar_alias {
        Runtime::Oxa.route(Some(alias))
    } else if let Some(m) = dmeta {
        m.scope.route.clone()
    } else {
        Runtime::Oxa.route(Some("api".into()))
    };
    let parent_thread_id = parent_id.or_else(|| dmeta.and_then(|m| m.parent_thread_id.clone()));
    let worker = dmeta.is_some_and(|m| m.worker) || parent_thread_id.is_some();
    let title = saved_title
        .or_else(|| {
            dmeta
                .map(|m| m.title.trim())
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        })
        .or(first_user)
        .unwrap_or_else(|| "Untitled thread".into());
    let updated_at = saved_updated
        .or_else(|| dmeta.map(|m| m.updated_at))
        .unwrap_or(candidate.mtime_sec);

    Some(IndexedDoc {
        source_key: candidate.key(),
        source_path: Some(candidate.path.clone()),
        mtime_sec: candidate.mtime_sec,
        mtime_nsec: candidate.mtime_nsec,
        file_size: candidate.fingerprint_size,
        project,
        route,
        thread_id: id,
        parent_thread_id,
        worker,
        model_hints: Vec::new(),
        title,
        updated_at,
        text,
    })
}

fn parse_oxa_saved_json(
    candidate: &CandidateFile,
    route_dir: &Path,
    session_id: &str,
    durable: &HashMap<(Runtime, String), &DurableSessionMeta>,
) -> Option<IndexedDoc> {
    let raw =
        read_bounded_regular(&candidate.path, MAX_HEAD_READ_BYTES + MAX_TAIL_READ_BYTES).ok()?;
    let doc: Value = serde_json::from_slice(&raw).ok()?;

    let id = doc["id"]
        .as_str()
        .filter(|s| !s.is_empty())
        .unwrap_or(session_id)
        .to_owned();
    let (sidecar_proj, sidecar_alias, _, _) = read_oxa_sidecars(route_dir, &id);
    let dmeta = durable.get(&(Runtime::Oxa, id.clone())).copied();

    let project = doc["cwd"]
        .as_str()
        .or_else(|| doc["project"].as_str())
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .map(|p| p.canonicalize().unwrap_or(p))
        .or(sidecar_proj)
        .or_else(|| {
            dmeta.map(|m| {
                m.scope
                    .project
                    .canonicalize()
                    .unwrap_or_else(|_| m.scope.project.clone())
            })
        })?;
    let route = if let Some(alias) = doc["alias"]
        .as_str()
        .or_else(|| doc["model"].as_str())
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or(sidecar_alias)
    {
        Runtime::Oxa.route(Some(alias))
    } else if let Some(m) = dmeta {
        m.scope.route.clone()
    } else {
        Runtime::Oxa.route(Some("api".into()))
    };

    let mut title = doc["title"]
        .as_str()
        .or_else(|| doc["name"].as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| {
            dmeta
                .map(|m| m.title.trim())
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        });

    let mut text = String::new();
    for msg in doc["messages"].as_array().into_iter().flatten() {
        if msg["role"] == "system" {
            continue;
        }
        let mut chunk = String::new();
        extract_json_strings(&msg["content"], &mut chunk);
        let cleaned = if msg["role"] == "user" {
            strip_ox_context(&chunk)
        } else {
            chunk.as_str()
        };
        if title.is_none()
            && msg["role"] == "user"
            && let Some(l1) = cleaned.lines().map(str::trim).find(|l| !l.is_empty())
        {
            title = Some(l1.chars().take(120).collect());
        }
        append_clean_text(&mut text, cleaned);
    }

    let parent_thread_id = doc["parent"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| dmeta.and_then(|m| m.parent_thread_id.clone()));
    let worker = dmeta.is_some_and(|m| m.worker) || parent_thread_id.is_some();
    let updated_at = doc["updated_at"]
        .as_i64()
        .or_else(|| dmeta.map(|m| m.updated_at))
        .unwrap_or(candidate.mtime_sec);

    Some(IndexedDoc {
        source_key: candidate.key(),
        source_path: Some(candidate.path.clone()),
        mtime_sec: candidate.mtime_sec,
        mtime_nsec: candidate.mtime_nsec,
        file_size: candidate.fingerprint_size,
        project,
        route,
        thread_id: id,
        parent_thread_id,
        worker,
        model_hints: Vec::new(),
        title: title.unwrap_or_else(|| "Untitled thread".into()),
        updated_at,
        text,
    })
}

fn parse_opencode_snapshot(
    candidate: &CandidateFile,
    _profile_root: &Path,
    durable: &HashMap<(Runtime, String), &DurableSessionMeta>,
) -> Option<IndexedDoc> {
    let raw =
        read_bounded_regular(&candidate.path, MAX_HEAD_READ_BYTES + MAX_TAIL_READ_BYTES).ok()?;
    let doc: Value = serde_json::from_slice(&raw).ok()?;
    let id = doc["id"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| {
            candidate
                .path
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
        })?;
    let dmeta = durable.get(&(Runtime::OpenCode, id.clone())).copied();
    let project = doc["project"]
        .as_str()
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .map(|p| p.canonicalize().unwrap_or(p))
        .or_else(|| {
            dmeta.map(|m| {
                m.scope
                    .project
                    .canonicalize()
                    .unwrap_or_else(|_| m.scope.project.clone())
            })
        })?;
    let route = if let Some(alias) = doc["alias"].as_str().filter(|s| !s.is_empty()) {
        Runtime::OpenCode.route(Some(alias.to_owned()))
    } else {
        dmeta?.scope.route.clone()
    };
    let parent_thread_id = doc["parent"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| dmeta.and_then(|m| m.parent_thread_id.clone()));
    let worker = dmeta.is_some_and(|m| m.worker) || parent_thread_id.is_some();
    let title = doc["title"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| {
            dmeta
                .map(|m| m.title.trim())
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        })
        .unwrap_or_else(|| "Untitled thread".into());
    let updated_at = doc["updated_at"]
        .as_i64()
        .or_else(|| dmeta.map(|m| m.updated_at))
        .unwrap_or(candidate.mtime_sec);
    let mut text = String::new();
    if let Some(body) = doc["text"].as_str() {
        append_clean_text(&mut text, body);
    }

    Some(IndexedDoc {
        source_key: candidate.key(),
        source_path: Some(candidate.path.clone()),
        mtime_sec: candidate.mtime_sec,
        mtime_nsec: candidate.mtime_nsec,
        file_size: candidate.fingerprint_size,
        project,
        route,
        thread_id: id,
        parent_thread_id,
        worker,
        model_hints: Vec::new(),
        title,
        updated_at,
        text,
    })
}

fn parse_opencode_ledger_entry(
    candidate: &CandidateFile,
    profile_root: &Path,
    session_id: &str,
    native_id: &str,
    ledger_title: &str,
    updated_at: i64,
    durable: &HashMap<(Runtime, String), &DurableSessionMeta>,
) -> Option<IndexedDoc> {
    let dmeta = durable
        .get(&(Runtime::OpenCode, session_id.to_owned()))
        .copied()?;
    let project = dmeta
        .scope
        .project
        .canonicalize()
        .unwrap_or_else(|_| dmeta.scope.project.clone());
    let route = dmeta.scope.route.clone();

    // If OpenCode 1.x JSON part storage exists under `<profile_root>/data/opencode/storage/part/<native_id>/`,
    // extract bounded text parts while rejecting symlinks.
    let mut text = String::new();
    if !native_id.is_empty()
        && let Some(canon_profile) = canonical_real_root_dir(profile_root)
    {
        let part_dir = profile_root
            .join("data/opencode/storage/part")
            .join(native_id);
        if is_real_dir_within(&part_dir, &canon_profile)
            && let Ok(entries) = fs::read_dir(&part_dir)
        {
            let mut part_paths: Vec<PathBuf> = entries
                .flatten()
                .map(|e| e.path())
                .filter(|p| {
                    p.extension().and_then(|e| e.to_str()) == Some("json")
                        && stat_regular_within(p, &canon_profile).is_some()
                })
                .collect();
            part_paths.sort();
            for ppath in part_paths.into_iter().take(128) {
                if text.len() >= MAX_TEXT_PER_DOC {
                    break;
                }
                if let Ok(raw) = read_bounded_regular(&ppath, 64 * 1024)
                    && let Ok(part) = serde_json::from_slice::<Value>(&raw)
                {
                    extract_json_strings(&part, &mut text);
                }
            }
        }
    }

    let title = if !ledger_title.trim().is_empty() {
        ledger_title.trim().to_owned()
    } else if !dmeta.title.trim().is_empty() {
        dmeta.title.trim().to_owned()
    } else {
        "Untitled thread".into()
    };

    Some(IndexedDoc {
        source_key: candidate.key(),
        source_path: Some(candidate.path.clone()),
        mtime_sec: candidate.mtime_sec,
        mtime_nsec: candidate.mtime_nsec,
        file_size: candidate.fingerprint_size,
        project,
        route,
        thread_id: session_id.to_owned(),
        parent_thread_id: dmeta.parent_thread_id.clone(),
        worker: dmeta.worker,
        model_hints: Vec::new(),
        title,
        updated_at: updated_at.max(dmeta.updated_at),
        text,
    })
}

fn cap_utf8_slice(text: &str, max_bytes: usize) -> &str {
    if text.len() <= max_bytes {
        return text;
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

fn cap_utf8_tail(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_owned();
    }
    let mut start = text.len() - max_bytes;
    while start < text.len() && !text.is_char_boundary(start) {
        start += 1;
    }
    text[start..].to_owned()
}

fn is_token_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_' || c == '-'
}

fn tokenize_with_compounds(text: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let lower = text.to_lowercase();
    for compound in lower.split(|c: char| !is_token_char(c)) {
        if compound.len() >= 2 && compound.len() <= 64 {
            tokens.push(compound.to_owned());
        }
        if compound.contains(['_', '-']) {
            for part in compound.split(['_', '-']) {
                if part.len() >= 2 && part.len() <= 48 && part != compound {
                    tokens.push(part.to_owned());
                }
            }
        }
    }
    tokens
}

/// Tokenize search queries consistently with [`tokenize_with_compounds`] (splitting at `/`, `.`,
/// `:` and whitespace so multi-segment file paths like `app/ox-host/src/engine` and
/// `src/transcript_index.rs` match indexed tokens and trigrams cleanly).
fn query_terms(query: &str) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    let lower = query.to_lowercase();
    for word in lower.split(|c: char| !is_token_char(c)) {
        let trimmed = word.trim_matches(['_', '-']);
        if trimmed.len() >= 2 && trimmed.len() <= 64 {
            if seen.insert(trimmed.to_owned()) {
                out.push(trimmed.to_owned());
            }
        } else if trimmed.len() > 64 && trimmed.contains(['_', '-']) {
            for part in trimmed.split(['_', '-']) {
                if part.len() >= 2 && part.len() <= 48 && seen.insert(part.to_owned()) {
                    out.push(part.to_owned());
                }
            }
        }
    }
    out
}

/// Extract contiguous multi-segment path / dotted / multi-word phrases from `raw_query`
/// so transcripts containing the literal path (`app/ox-host/src/engine` or
/// `src/transcript_index.rs`) rank highest, center snippets on the path, and highlight
/// the full contiguous path cleanly.
fn query_contiguous_phrases(raw_query: &str, terms_count: usize) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut phrases = Vec::new();
    let lower = raw_query.trim().to_lowercase();
    if lower.len() >= 3 && (terms_count > 1 || lower.contains(['/', '.'])) {
        seen.insert(lower.clone());
        phrases.push(lower.clone());
    }
    for chunk in lower.split_whitespace() {
        let cleaned = chunk.trim_matches([
            '\'', '"', '`', '(', ')', '[', ']', '{', '}', '<', '>', ',', ';',
        ]);
        if cleaned.len() >= 3 && cleaned.contains(['/', '.']) {
            if seen.insert(cleaned.to_owned()) {
                phrases.push(cleaned.to_owned());
            }
            if let Some((before_colon, _)) = cleaned.split_once(':')
                && before_colon.len() >= 3
                && before_colon.contains(['/', '.'])
                && seen.insert(before_colon.to_owned())
            {
                phrases.push(before_colon.to_owned());
            }
        }
    }
    phrases.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
    phrases
}

fn trigrams_of(word: &str) -> Vec<[u8; 3]> {
    let bytes = word.as_bytes();
    if bytes.len() < 3 {
        return Vec::new();
    }
    let mut set = Vec::with_capacity(bytes.len() - 2);
    for win in bytes.windows(3) {
        let tri = [win[0], win[1], win[2]];
        if !set.contains(&tri) {
            set.push(tri);
        }
    }
    set
}

impl InvertedIndex {
    fn build(docs: Vec<IndexedDoc>) -> Self {
        let mut token_postings: HashMap<String, Vec<(u32, u16)>> = HashMap::new();
        let mut trigram_postings: HashMap<[u8; 3], Vec<u32>> = HashMap::new();
        let mut doc_lens = Vec::with_capacity(docs.len());
        let mut total_len = 0u64;

        for (idx, doc) in docs.iter().enumerate() {
            let doc_id = idx as u32;
            let mut tf_map: HashMap<String, u32> = HashMap::new();
            let mut doc_tris: HashSet<[u8; 3]> = HashSet::new();

            // Title tokens weighted 3x for BM25 ranking
            let title_tokens = tokenize_with_compounds(&doc.title);
            for tok in &title_tokens {
                *tf_map.entry(tok.clone()).or_insert(0) += 3;
                for tri in trigrams_of(tok) {
                    doc_tris.insert(tri);
                }
            }

            let body_tokens = tokenize_with_compounds(&doc.text);
            for tok in &body_tokens {
                *tf_map.entry(tok.clone()).or_insert(0) += 1;
                for tri in trigrams_of(tok) {
                    doc_tris.insert(tri);
                }
            }

            let dlen = (title_tokens.len() * 3 + body_tokens.len()).max(1) as u32;
            doc_lens.push(dlen);
            total_len += u64::from(dlen);

            for (tok, tf) in tf_map {
                let capped_tf = tf.min(u32::from(u16::MAX)) as u16;
                token_postings
                    .entry(tok)
                    .or_default()
                    .push((doc_id, capped_tf));
            }
            for tri in doc_tris {
                trigram_postings.entry(tri).or_default().push(doc_id);
            }
        }

        let avg_doc_len = if docs.is_empty() {
            1.0
        } else {
            (total_len as f64 / docs.len() as f64).max(1.0)
        };

        Self {
            docs,
            doc_lens,
            avg_doc_len,
            token_postings,
            trigram_postings,
        }
    }

    fn intersect_trigrams(&self, term: &str) -> Vec<u32> {
        let tris = trigrams_of(term);
        if tris.is_empty() {
            return Vec::new();
        }
        let mut lists: Vec<&[u32]> = Vec::with_capacity(tris.len());
        for tri in &tris {
            let Some(list) = self.trigram_postings.get(tri) else {
                return Vec::new();
            };
            lists.push(list.as_slice());
        }
        lists.sort_by_key(|l| l.len());
        let mut acc = lists[0].to_vec();
        for other in &lists[1..] {
            acc.retain(|doc_id| other.binary_search(doc_id).is_ok());
            if acc.is_empty() {
                break;
            }
        }
        acc
    }

    fn query(&self, raw_query: &str, limit: usize) -> Vec<TranscriptSearchHit> {
        let terms = query_terms(raw_query);
        if terms.is_empty() {
            return Vec::new();
        }
        let term_to_idx: HashMap<&str, usize> = terms
            .iter()
            .enumerate()
            .map(|(idx, t)| (t.as_str(), idx))
            .collect();
        let query_groups: Vec<Vec<usize>> = raw_query
            .split_whitespace()
            .filter_map(|chunk| {
                let idxs: Vec<usize> = query_terms(chunk)
                    .into_iter()
                    .filter_map(|t| term_to_idx.get(t.as_str()).copied())
                    .collect();
                (!idxs.is_empty()).then_some(idxs)
            })
            .collect();

        let n = self.docs.len() as f64;
        let k1 = 1.2_f64;
        let b = 0.75_f64;

        let mut scores: HashMap<u32, f64> = HashMap::new();
        let mut matched_term_idxs: HashMap<u32, HashSet<usize>> = HashMap::new();

        for (term_idx, term) in terms.iter().enumerate() {
            let mut term_scored_docs: HashSet<u32> = HashSet::new();

            // 1. Exact token BM25 postings
            if let Some(postings) = self.token_postings.get(term) {
                let df = postings.len() as f64;
                let idf = ((n - df + 0.5) / (df + 0.5) + 1.0).ln();
                for &(doc_id, tf_u16) in postings {
                    let tf = f64::from(tf_u16);
                    let dl = f64::from(self.doc_lens[doc_id as usize]);
                    let bm25 =
                        idf * (tf * (k1 + 1.0)) / (tf + k1 * (1.0 - b + b * dl / self.avg_doc_len));
                    *scores.entry(doc_id).or_insert(0.0) += bm25;
                    term_scored_docs.insert(doc_id);
                }
            }

            // 2. Trigram inverted-index candidate intersection for substring / mid-identifier matches
            if term.len() >= 3 {
                let candidates = self.intersect_trigrams(term);
                if !candidates.is_empty() {
                    let mut substr_hits = Vec::new();
                    for doc_id in candidates {
                        if term_scored_docs.contains(&doc_id) {
                            continue;
                        }
                        let doc = &self.docs[doc_id as usize];
                        let title_matches = count_case_insensitive(&doc.title, term);
                        let body_matches = count_case_insensitive(&doc.text, term);
                        let pseudo_tf = title_matches * 3 + body_matches;
                        if pseudo_tf > 0 {
                            substr_hits.push((doc_id, pseudo_tf));
                        }
                    }
                    if !substr_hits.is_empty() {
                        let df = (substr_hits.len()
                            + self.token_postings.get(term).map_or(0, Vec::len))
                            as f64;
                        let idf = ((n - df + 0.5) / (df + 0.5) + 1.0).ln();
                        for (doc_id, ptf) in substr_hits {
                            let tf = ptf as f64 * 0.85;
                            let dl = f64::from(self.doc_lens[doc_id as usize]);
                            let bm25 = idf * (tf * (k1 + 1.0))
                                / (tf + k1 * (1.0 - b + b * dl / self.avg_doc_len));
                            *scores.entry(doc_id).or_insert(0.0) += bm25;
                            term_scored_docs.insert(doc_id);
                        }
                    }
                }
            }

            for doc_id in term_scored_docs {
                matched_term_idxs
                    .entry(doc_id)
                    .or_default()
                    .insert(term_idx);
            }
        }

        // Every contiguous path/dotted query token (e.g. `src/transcript_index.rs` or
        // `app/ox-host/src/engine`) forms one whitespace-delimited group whose sub-segments
        // must all match so generic tokens like `src` or `rs` alone do not match unrelated docs.
        if !query_groups.is_empty() {
            scores.retain(|doc_id, _| {
                let Some(doc_terms) = matched_term_idxs.get(doc_id) else {
                    return false;
                };
                query_groups
                    .iter()
                    .any(|group| group.iter().all(|idx| doc_terms.contains(idx)))
            });
        }

        // Exact phrase / contiguous multi-segment path bonus
        let phrases = query_contiguous_phrases(raw_query, terms.len());
        if !phrases.is_empty() {
            for (&doc_id, score) in &mut scores {
                let doc = &self.docs[doc_id as usize];
                for phrase in &phrases {
                    if contains_case_insensitive(&doc.title, phrase) {
                        *score += 2.5;
                        break;
                    } else if contains_case_insensitive(&doc.text, phrase) {
                        *score += 1.5;
                        break;
                    }
                }
            }
        }

        // Multi-term coverage boost so documents matching ALL query words rank first.
        for (&doc_id, score) in &mut scores {
            let covered = matched_term_idxs.get(&doc_id).map_or(0, HashSet::len);
            if covered == terms.len() && terms.len() > 1 {
                *score *= 1.35;
            }
        }

        let mut ranked: Vec<(u32, f64)> = scores.into_iter().filter(|(_, s)| *s > 0.0).collect();
        ranked.sort_by(|(id_a, score_a), (id_b, score_b)| {
            score_b
                .total_cmp(score_a)
                .then_with(|| {
                    self.docs[*id_b as usize]
                        .updated_at
                        .cmp(&self.docs[*id_a as usize].updated_at)
                })
                .then_with(|| id_a.cmp(id_b))
        });
        ranked.truncate(limit);

        ranked
            .into_iter()
            .map(|(doc_id, score)| {
                let doc = &self.docs[doc_id as usize];
                let (snippet, highlights) =
                    build_highlighted_snippet(&doc.text, &doc.title, &terms, &phrases);
                TranscriptSearchHit {
                    scope: Scope {
                        project: doc.project.clone(),
                        route: doc.route.clone(),
                    },
                    thread_id: doc.thread_id.clone(),
                    parent_thread_id: doc.parent_thread_id.clone(),
                    worker: doc.worker,
                    title: doc.title.clone(),
                    snippet,
                    highlights,
                    updated_at: doc.updated_at,
                    score_millis: (score * 1000.0).round().clamp(1.0, u32::MAX as f64) as u32,
                }
            })
            .collect()
    }
}

fn contains_case_insensitive(haystack: &str, needle_lower: &str) -> bool {
    !needle_lower.is_empty() && haystack.to_lowercase().contains(needle_lower)
}

fn count_case_insensitive(haystack: &str, needle_lower: &str) -> usize {
    if needle_lower.is_empty() {
        return 0;
    }
    let lower = haystack.to_lowercase();
    lower.matches(needle_lower).count().min(64)
}

fn build_highlighted_snippet(
    body: &str,
    title: &str,
    terms: &[String],
    phrases: &[String],
) -> (String, Vec<TranscriptHighlightSpan>) {
    let clean_body = body.split_whitespace().collect::<Vec<_>>().join(" ");
    let source = if clean_body.is_empty() {
        title
    } else {
        clean_body.as_str()
    };
    if source.is_empty() {
        return (String::new(), Vec::new());
    }

    let chars: Vec<(usize, char)> = source.char_indices().collect();
    let total_chars = chars.len();

    let lower_source = source.to_lowercase();
    let mut best_char_pos = None;
    for phrase in phrases {
        if let Some(byte_idx) = lower_source.find(phrase.as_str()) {
            best_char_pos = Some(lower_source[..byte_idx].chars().count());
            break;
        }
    }
    if best_char_pos.is_none() {
        let mut terms_by_specificity: Vec<&String> = terms.iter().collect();
        terms_by_specificity.sort_by_key(|t| std::cmp::Reverse(t.len()));
        for term in terms_by_specificity {
            if let Some(byte_idx) = lower_source.find(term.as_str()) {
                best_char_pos = Some(lower_source[..byte_idx].chars().count());
                break;
            }
        }
    }
    let best_char_pos = best_char_pos.unwrap_or(0);

    let half = SNIPPET_WINDOW_CHARS / 2;
    let start_char = best_char_pos.saturating_sub(half / 2);
    let end_char = (start_char + SNIPPET_WINDOW_CHARS).min(total_chars);
    let start_char = if end_char == total_chars {
        total_chars.saturating_sub(SNIPPET_WINDOW_CHARS)
    } else {
        start_char
    };

    let start_byte = chars.get(start_char).map_or(0, |&(b, _)| b);
    let end_byte = chars.get(end_char).map_or(source.len(), |&(b, _)| b);
    let window = &source[start_byte..end_byte];

    let mut snippet = String::new();
    if start_char > 0 {
        snippet.push('…');
    }
    snippet.push_str(window.trim());
    if end_char < total_chars {
        snippet.push('…');
    }

    let mut highlight_terms: Vec<String> = Vec::with_capacity(phrases.len() + terms.len());
    highlight_terms.extend(phrases.iter().cloned());
    highlight_terms.extend(terms.iter().cloned());
    let highlights = compute_utf8_highlights(&snippet, &highlight_terms);
    (snippet, highlights)
}

fn compute_utf8_highlights(snippet: &str, terms: &[String]) -> Vec<TranscriptHighlightSpan> {
    if snippet.is_empty() || terms.is_empty() {
        return Vec::new();
    }
    let orig_chars: Vec<(usize, char)> = snippet.char_indices().collect();
    let mut lower_str = String::with_capacity(snippet.len());
    let mut lower_byte_to_orig_char: Vec<usize> = Vec::with_capacity(snippet.len());

    for (orig_idx, &(_, ch)) in orig_chars.iter().enumerate() {
        for lc in ch.to_lowercase() {
            let before = lower_str.len();
            lower_str.push(lc);
            for _ in before..lower_str.len() {
                lower_byte_to_orig_char.push(orig_idx);
            }
        }
    }

    let mut raw_spans: Vec<(usize, usize)> = Vec::new();
    for term in terms {
        let mut from = 0usize;
        while let Some(rel) = lower_str[from..].find(term.as_str()) {
            let match_start_lb = from + rel;
            let match_end_lb = match_start_lb + term.len();
            if let (Some(&start_ci), Some(&last_ci)) = (
                lower_byte_to_orig_char.get(match_start_lb),
                lower_byte_to_orig_char.get(match_end_lb.saturating_sub(1)),
            ) {
                let orig_start_byte = orig_chars[start_ci].0;
                let orig_end_byte = orig_chars
                    .get(last_ci + 1)
                    .map_or(snippet.len(), |&(b, _)| b);
                if orig_start_byte < orig_end_byte
                    && snippet.is_char_boundary(orig_start_byte)
                    && snippet.is_char_boundary(orig_end_byte)
                {
                    raw_spans.push((orig_start_byte, orig_end_byte));
                }
            }
            from = match_start_lb + term.chars().next().map_or(1, char::len_utf8);
        }
    }

    raw_spans.sort_by_key(|&(s, e)| (s, e));
    let mut merged: Vec<TranscriptHighlightSpan> = Vec::new();
    for (s, e) in raw_spans {
        if let Some(last) = merged.last_mut()
            && s <= last.end
        {
            last.end = last.end.max(e);
        } else {
            merged.push(TranscriptHighlightSpan { start: s, end: e });
        }
    }
    merged
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::os::unix::fs::symlink;

    #[test]
    fn indexes_native_oxa_and_opencode_transcripts_and_prevents_cross_project_leaks() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let cache_dir = root.join("cache");
        let state_dir = root.join("state");
        let desktop_dir = root.join("desktop");
        let home = root.join("home");
        let codex_home = home.join(".codex");
        let proj_a = root.join("proj-a");
        let proj_b = root.join("proj-b");
        for dir in [
            &cache_dir,
            &state_dir,
            &desktop_dir,
            &home,
            &codex_home,
            &proj_a,
            &proj_b,
        ] {
            fs::create_dir_all(dir).unwrap();
        }

        // 1. Seed a Codex rollout in proj_a
        let codex_sessions = codex_home.join("sessions/2026/12/31");
        fs::create_dir_all(&codex_sessions).unwrap();
        fs::write(
            codex_sessions.join("rollout-a.jsonl"),
            format!(
                "{}\n{}\n",
                json!({"type": "session_meta", "payload": {"id": "codex-t1", "cwd": proj_a, "name": "Fix killpg race"}}),
                json!({"type": "message", "payload": {"role": "assistant", "text": "Implemented WNOWAIT process group reaping with killpg_cleanup_guard."}})
            ),
        )
        .unwrap();

        // 2. Seed a Claude transcript in proj_b (must NEVER leak into proj_a queries!)
        let claude_proj = home.join(".claude/projects/-proj-b");
        fs::create_dir_all(&claude_proj).unwrap();
        fs::write(
            claude_proj.join("11111111-2222-3333-4444-555555555555.jsonl"),
            format!(
                "{}\n",
                json!({
                    "sessionId": "11111111-2222-3333-4444-555555555555",
                    "cwd": proj_b,
                    "type": "user",
                    "message": {"content": "Secret token architecture in project B with killpg_cleanup_guard"}
                })
            ),
        )
        .unwrap();

        // 3. Seed a REAL `oxa-host` (`oxa_session::FsStore` v3) session in proj_a:
        //    - `<route_dir>/oxa-uuid-1.json` (`engine/oxa.rs` Saved)
        //    - `<route_dir>/route-oxa-uuid-1.json` (`src/oxa_host.rs` SessionRoute)
        //    - `<route_dir>/sessions/--proj-a--/1700000000_oxa-uuid-1.jsonl` (`FsStore` v3 JSONL)
        let oxa_route_dir = state_dir.join("oxa/route-hash-1");
        let oxa_sessions_dir = oxa_route_dir.join("sessions/--proj-a--");
        fs::create_dir_all(&oxa_sessions_dir).unwrap();
        fs::write(
            oxa_route_dir.join("oxa-uuid-1.json"),
            serde_json::to_vec(&json!({
                "title": "Oxa Trigram Search Lead",
                "access": "workspace",
                "updated_at": 1_700_000_500,
                "result": null
            }))
            .unwrap(),
        )
        .unwrap();
        fs::write(
            oxa_route_dir.join("route-oxa-uuid-1.json"),
            serde_json::to_vec(&json!({
                "project": proj_a,
                "alias": "fast-oxa",
                "provider": "openai",
                "endpoint": "https://api.example.test/v1",
                "wire": "responses",
                "model": "gpt-5"
            }))
            .unwrap(),
        )
        .unwrap();
        fs::write(
            oxa_sessions_dir.join("2026-12-31T00-00-00Z_oxa-uuid-1.jsonl"),
            format!(
                "{}\n{}\n{}\n{}\n",
                json!({
                    "type": "session",
                    "version": 3,
                    "id": "oxa-uuid-1",
                    "timestamp": "2026-12-31T00:00:00Z",
                    "cwd": proj_a.to_string_lossy()
                }),
                json!({
                    "type": "message",
                    "id": "m0",
                    "parentId": null,
                    "timestamp": "2026-12-31T00:00:01Z",
                    "message": {
                        "role": "system",
                        "content": "INTERNAL_SYSTEM_PROMPT_DO_NOT_INDEX_SENTINEL"
                    }
                }),
                json!({
                    "type": "message",
                    "id": "m1",
                    "parentId": "m0",
                    "timestamp": "2026-12-31T00:00:02Z",
                    "message": {
                        "role": "user",
                        "content": "Build pure-Rust trigram_inverted_postings index\n\n<ox-context>\nSECRET_INJECTED_OX_CONTEXT_SENTINEL\n</ox-context>"
                    }
                }),
                json!({
                    "type": "compaction",
                    "id": "c1",
                    "parentId": "m1",
                    "timestamp": "2026-12-31T00:00:03Z",
                    "summary": "Compacted Oxa session summary with oxa_compaction_marker"
                })
            ),
        )
        .unwrap();

        // 4. Seed a hosted OpenCode persisted transcript snapshot + durable worker lineage in proj_a
        let oc_state = state_dir.join("opencode/profile-hash-1/state");
        let oc_snaps = oc_state.join("ox-transcripts");
        fs::create_dir_all(&oc_snaps).unwrap();
        fs::write(
            oc_snaps.join("oc-worker-1.json"),
            serde_json::to_vec(&json!({
                "version": 1,
                "id": "oc-worker-1",
                "project": proj_a,
                "alias": "openrouter/fast",
                "title": "OpenCode Worker Subtask",
                "parent": "codex-t1",
                "updated_at": 1_700_000_900,
                "text": "Verified opencode_saved_snapshot_marker across restarts"
            }))
            .unwrap(),
        )
        .unwrap();

        let durable = vec![DurableSessionMeta {
            scope: Scope {
                project: proj_a.clone(),
                route: Runtime::OpenCode.route(Some("openrouter/fast".into())),
            },
            thread_id: "oc-worker-1".into(),
            parent_thread_id: Some("codex-t1".into()),
            worker: true,
            title: "OpenCode Worker Subtask".into(),
            updated_at: 1_700_000_900,
        }];

        let sources = TranscriptSources {
            cache_dir: cache_dir.clone(),
            state_dir: state_dir.clone(),
            desktop_dir,
            home: Some(home),
            codex_home: Some(codex_home),
        };

        // Query scoped strictly to proj_a: finds codex-t1 via mid-identifier trigram match ("cleanup_gua")
        // and NEVER leaks proj_b's Claude session!
        let q = TranscriptSearchQuery {
            query: "cleanup_gua".into(),
            project: Some(proj_a.clone()),
            scope: None,
            include_all_projects: false,
            limit: Some(10),
        };
        let hits = search_with_durable(
            &sources,
            &[],
            &durable,
            &q,
            Some(std::slice::from_ref(&proj_a)),
            &[proj_a.clone(), proj_b.clone()],
        );
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].thread_id, "codex-t1");
        assert_eq!(hits[0].scope.project, proj_a);
        assert!(!hits[0].highlights.is_empty());

        // Real Oxa JSONL + Saved + SessionRoute hit:
        let oxa_hits = search_with_durable(
            &sources,
            &[],
            &durable,
            &TranscriptSearchQuery {
                query: "inverted_postings".into(),
                project: Some(proj_a.clone()),
                scope: None,
                include_all_projects: false,
                limit: Some(10),
            },
            Some(std::slice::from_ref(&proj_a)),
            &[proj_a.clone(), proj_b.clone()],
        );
        assert_eq!(oxa_hits.len(), 1);
        assert_eq!(oxa_hits[0].thread_id, "oxa-uuid-1");
        assert_eq!(oxa_hits[0].title, "Oxa Trigram Search Lead");
        assert_eq!(
            oxa_hits[0].scope.route,
            Runtime::Oxa.route(Some("fast-oxa".into()))
        );

        // Oxa system prompts and `<ox-context>` blocks must NOT be indexed, and `route-*.json`
        // must NEVER produce a bogus `route-oxa-uuid-1` thread!
        for forbidden in [
            "INTERNAL_SYSTEM_PROMPT_DO_NOT_INDEX_SENTINEL",
            "SECRET_INJECTED_OX_CONTEXT_SENTINEL",
        ] {
            let none = search_with_durable(
                &sources,
                &[],
                &durable,
                &TranscriptSearchQuery {
                    query: forbidden.into(),
                    include_all_projects: true,
                    ..Default::default()
                },
                None,
                &[proj_a.clone(), proj_b.clone()],
            );
            assert!(none.is_empty(), "must not index {forbidden}");
        }

        // Saved OpenCode snapshot hit preserves worker role and parent_thread_id:
        let oc_hits = search_with_durable(
            &sources,
            &[],
            &durable,
            &TranscriptSearchQuery {
                query: "opencode_saved_snapshot_marker".into(),
                include_all_projects: true,
                limit: Some(10),
                ..Default::default()
            },
            None,
            &[proj_a.clone(), proj_b.clone()],
        );
        assert_eq!(oc_hits.len(), 1);
        assert_eq!(oc_hits[0].thread_id, "oc-worker-1");
        assert!(oc_hits[0].worker);
        assert_eq!(oc_hits[0].parent_thread_id.as_deref(), Some("codex-t1"));

        // Corrupt OR oversized cache file transparently rebuilds!
        assert!(cache_dir.join(INDEX_FILE).is_file());
        let rebuilt = load_and_refresh_docs(&sources, &[], &durable, 8);
        assert!(
            rebuilt.iter().any(|d| d.thread_id == "oxa-uuid-1"),
            "oversized cache threshold must trigger clean rebuild"
        );
    }

    #[test]
    fn empty_known_roots_unauthorized_project_and_symlinks_never_leak_transcripts() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let cache_dir = root.join("cache");
        let state_dir = root.join("state");
        let desktop_dir = root.join("desktop");
        let home = root.join("home");
        let codex_home = home.join(".codex");
        let proj_known = root.join("known-proj");
        let proj_secret = root.join("secret-proj");
        let outside_dir = root.join("outside-transcripts");
        for dir in [
            &cache_dir,
            &state_dir,
            &desktop_dir,
            &home,
            &codex_home,
            &proj_known,
            &proj_secret,
            &outside_dir,
        ] {
            fs::create_dir_all(dir).unwrap();
        }

        let codex_sessions = codex_home.join("sessions/2026");
        fs::create_dir_all(&codex_sessions).unwrap();
        fs::write(
            codex_sessions.join("known.jsonl"),
            format!(
                "{}\n",
                json!({"type": "session_meta", "payload": {"id": "k1", "cwd": proj_known, "text": "legitimate_project_token"}})
            ),
        )
        .unwrap();
        fs::write(
            codex_sessions.join("secret.jsonl"),
            format!(
                "{}\n",
                json!({"type": "session_meta", "payload": {"id": "s1", "cwd": proj_secret, "text": "unregistered_project_secret"}})
            ),
        )
        .unwrap();

        // Plant symlink attacks:
        // 1) Symlinked JSONL inside codex sessions pointing outside `codex_home`
        let outside_jsonl = outside_dir.join("escaped.jsonl");
        fs::write(
            &outside_jsonl,
            format!(
                "{}\n",
                json!({"type": "session_meta", "payload": {"id": "sym1", "cwd": proj_known, "text": "symlink_file_escape_token"}})
            ),
        )
        .unwrap();
        symlink(&outside_jsonl, codex_sessions.join("symlinked.jsonl")).unwrap();

        // 2) Symlinked Antigravity `<brain>/<id>` directory pointing outside `brain`
        let brain = home.join(".gemini/antigravity-cli/brain");
        fs::create_dir_all(&brain).unwrap();
        let fake_agy = outside_dir.join("fake-agy/.system_generated/logs");
        fs::create_dir_all(&fake_agy).unwrap();
        fs::write(
            fake_agy.join("transcript.jsonl"),
            format!(
                "{}\n",
                json!({"type": "USER_INPUT", "workspaceUris": [format!("file://{}", proj_known.display())], "text": "symlink_dir_escape_token"})
            ),
        )
        .unwrap();
        symlink(outside_dir.join("fake-agy"), brain.join("agy-escaped")).unwrap();

        let sources = TranscriptSources {
            cache_dir,
            state_dir,
            desktop_dir,
            home: Some(home),
            codex_home: Some(codex_home),
        };

        // A. Empty `known_host_roots` MUST return 0 results (fixes empty-roots leak!)
        assert!(
            search(
                &sources,
                &[],
                &TranscriptSearchQuery {
                    query: "legitimate_project_token".into(),
                    include_all_projects: true,
                    ..Default::default()
                },
                None,
                &[],
            )
            .is_empty()
        );

        // B. Requesting `proj_secret` when only `proj_known` is in `known_host_roots` MUST return 0 results!
        assert!(
            search(
                &sources,
                &[],
                &TranscriptSearchQuery {
                    query: "unregistered_project_secret".into(),
                    project: Some(proj_secret.clone()),
                    ..Default::default()
                },
                Some(std::slice::from_ref(&proj_secret)),
                std::slice::from_ref(&proj_known),
            )
            .is_empty()
        );

        // C. Symlinked files and symlinked directories MUST be rejected!
        for escaped in ["symlink_file_escape_token", "symlink_dir_escape_token"] {
            assert!(
                search(
                    &sources,
                    &[],
                    &TranscriptSearchQuery {
                        query: escaped.into(),
                        include_all_projects: true,
                        ..Default::default()
                    },
                    None,
                    std::slice::from_ref(&proj_known),
                )
                .is_empty(),
                "symlink escape {escaped} must be rejected"
            );
        }

        // D. Legitimate regular file inside `proj_known` succeeds!
        let ok_hits = search(
            &sources,
            &[],
            &TranscriptSearchQuery {
                query: "legitimate_project_token".into(),
                include_all_projects: true,
                ..Default::default()
            },
            None,
            std::slice::from_ref(&proj_known),
        );
        assert_eq!(ok_hits.len(), 1);
        assert_eq!(ok_hits[0].thread_id, "k1");
    }

    #[test]
    fn caps_discovered_candidates_before_reading_older_files() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let cache_dir = root.join("cache");
        let state_dir = root.join("state");
        let desktop_dir = root.join("desktop");
        let codex_home = root.join("codex");
        let proj = root.join("proj");
        let sessions = codex_home.join("sessions/2026");
        for dir in [&cache_dir, &state_dir, &desktop_dir, &sessions, &proj] {
            fs::create_dir_all(dir).unwrap();
        }

        // Create oldest file (`mtime = 1_000_000`) containing `ancient_evicted_sentinel`
        let oldest = sessions.join("0000-ancient.jsonl");
        fs::write(
            &oldest,
            format!(
                "{}\n",
                json!({"type": "session_meta", "payload": {"id": "ancient", "cwd": proj, "text": "ancient_evicted_sentinel"}})
            ),
        )
        .unwrap();
        let old_times = [
            libc::timespec {
                tv_sec: 1_000_000,
                tv_nsec: 0,
            },
            libc::timespec {
                tv_sec: 1_000_000,
                tv_nsec: 0,
            },
        ];
        let c_oldest = std::ffi::CString::new(oldest.to_str().unwrap()).unwrap();
        unsafe {
            libc::utimensat(libc::AT_FDCWD, c_oldest.as_ptr(), old_times.as_ptr(), 0);
        }

        // Create `MAX_INDEXED_DOCS` newer files (`mtime >= 2_000_000`)
        for i in 0..MAX_INDEXED_DOCS {
            let p = sessions.join(format!("recent-{i:04}.jsonl"));
            fs::write(
                &p,
                format!(
                    "{}\n",
                    json!({"type": "session_meta", "payload": {"id": format!("r-{i}"), "cwd": proj, "text": if i + 1 == MAX_INDEXED_DOCS { "newest_kept_sentinel" } else { "filler" }}})
                ),
            )
            .unwrap();
        }

        let sources = TranscriptSources {
            cache_dir,
            state_dir,
            desktop_dir,
            home: None,
            codex_home: Some(codex_home),
        };

        assert!(
            search(
                &sources,
                &[],
                &TranscriptSearchQuery {
                    query: "ancient_evicted_sentinel".into(),
                    include_all_projects: true,
                    ..Default::default()
                },
                None,
                std::slice::from_ref(&proj),
            )
            .is_empty(),
            "files beyond MAX_INDEXED_DOCS must be truncated before reading"
        );

        let newest = search(
            &sources,
            &[],
            &TranscriptSearchQuery {
                query: "newest_kept_sentinel".into(),
                include_all_projects: true,
                ..Default::default()
            },
            None,
            std::slice::from_ref(&proj),
        );
        assert_eq!(newest.len(), 1);
    }

    #[test]
    fn saved_claude_and_codex_api_transcripts_resolve_configured_billing_aliases_and_deduplicate_live_overlays()
     {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let cache_dir = root.join("cache");
        let state_dir = root.join("state");
        let desktop_dir = root.join("desktop");
        let home = root.join("home");
        let codex_home = home.join(".codex");
        let proj = root.join("proj");
        for dir in [
            &cache_dir,
            &state_dir,
            &desktop_dir,
            &home,
            &codex_home,
            &proj,
        ] {
            fs::create_dir_all(dir).unwrap();
        }

        // 1. Saved Claude API session whose configured alias ("fast-api") differs from
        //    the provider-echoed native model name ("claude-sonnet-4-6") in `message.model`.
        let claude_uuid = "22222222-3333-4444-5555-666666666666";
        let claude_api_projects = codex_home.join("ox-clients/claude/projects/-proj");
        fs::create_dir_all(&claude_api_projects).unwrap();
        fs::write(
            claude_api_projects.join(format!("{claude_uuid}.jsonl")),
            format!(
                "{}\n{}\n",
                json!({
                    "sessionId": claude_uuid,
                    "cwd": proj,
                    "type": "user",
                    "message": {"content": "Investigate claude_api_saved_marker and shared_dedup_token"}
                }),
                json!({
                    "sessionId": claude_uuid,
                    "cwd": proj,
                    "type": "assistant",
                    "message": {
                        "model": "claude-sonnet-4-6",
                        "content": "Resolved route mismatch in Claude API session."
                    }
                }),
            ),
        )
        .unwrap();
        ox_desk_core::claude::catalog::Bindings::new(desktop_dir.join("claude-routes.json"))
            .bind(
                &proj,
                &codex_home.join("ox-clients/claude"),
                claude_uuid,
                "fast-api",
            )
            .unwrap();

        // 2. Saved Codex API session whose configured alias ("fast-api") differs from
        //    the native model name ("gpt-5.4") recorded in the rollout JSONL.
        let codex_api_sessions = codex_home.join("ox-clients/codex/sessions/2026/12/31");
        fs::create_dir_all(&codex_api_sessions).unwrap();
        fs::write(
            codex_api_sessions.join("rollout-codex-api.jsonl"),
            format!(
                "{}\n{}\n",
                json!({
                    "type": "session_meta",
                    "payload": {
                        "id": "codex-api-1",
                        "cwd": proj,
                        "model": "gpt-5.4",
                        "name": "Codex API Fast Lead"
                    }
                }),
                json!({
                    "type": "message",
                    "payload": {
                        "role": "assistant",
                        "text": "Investigate codex_api_saved_marker and shared_dedup_token"
                    }
                }),
            ),
        )
        .unwrap();

        // Also seed an unbound Codex API rollout with an unknown native model ("gpt-5.4-raw")
        // and no durable/codeox.toml route so it never synthesizes a wrong route.
        fs::write(
            codex_api_sessions.join("rollout-unbound.jsonl"),
            format!(
                "{}\n",
                json!({
                    "type": "session_meta",
                    "payload": {
                        "id": "codex-unbound-1",
                        "cwd": proj,
                        "model": "gpt-5.4-raw",
                        "text": "unbound_wrong_route_sentinel"
                    }
                }),
            ),
        )
        .unwrap();

        let claude_fast_route = Runtime::Claude.route(Some("fast-api".into()));
        let codex_fast_route = Route::codex_api("fast-api".into());
        let durable = vec![DurableSessionMeta {
            scope: Scope {
                project: proj.clone(),
                route: codex_fast_route.clone(),
            },
            thread_id: "codex-api-1".into(),
            parent_thread_id: None,
            worker: false,
            title: "Codex API Fast Lead".into(),
            updated_at: 1_700_001_000,
        }];

        let sources = TranscriptSources {
            cache_dir,
            state_dir,
            desktop_dir,
            home: Some(home),
            codex_home: Some(codex_home.clone()),
        };

        // A. Route-scoped search for Claude `Billing::Api("fast-api")` finds the saved session!
        let claude_hits = search_with_durable(
            &sources,
            &[],
            &durable,
            &TranscriptSearchQuery {
                query: "claude_api_saved_marker".into(),
                scope: Some(Scope {
                    project: proj.clone(),
                    route: claude_fast_route.clone(),
                }),
                limit: Some(10),
                ..Default::default()
            },
            Some(std::slice::from_ref(&proj)),
            std::slice::from_ref(&proj),
        );
        assert_eq!(claude_hits.len(), 1);
        assert_eq!(
            claude_hits[0].thread_id,
            format!("claude:api:{claude_uuid}")
        );
        assert_eq!(claude_hits[0].scope.route, claude_fast_route);

        // B. Route-scoped search for Codex `Billing::Api("fast-api")` finds the saved session!
        let codex_hits = search_with_durable(
            &sources,
            &[],
            &durable,
            &TranscriptSearchQuery {
                query: "codex_api_saved_marker".into(),
                scope: Some(Scope {
                    project: proj.clone(),
                    route: codex_fast_route.clone(),
                }),
                limit: Some(10),
                ..Default::default()
            },
            Some(std::slice::from_ref(&proj)),
            std::slice::from_ref(&proj),
        );
        assert_eq!(codex_hits.len(), 1);
        assert_eq!(codex_hits[0].thread_id, "codex-api-1");
        assert_eq!(codex_hits[0].scope.route, codex_fast_route);

        // C. Native model names ("claude-sonnet-4-6", "gpt-5.4", "gpt-5.4-raw") and literal "api"
        //    must NEVER be synthesized as `Billing::Api(...)` routes!
        for bogus_route in [
            Runtime::Claude.route(Some("claude-sonnet-4-6".into())),
            Runtime::Claude.route(Some("api".into())),
            Route::codex_api("gpt-5.4".into()),
            Route::codex_api("api".into()),
        ] {
            let bogus = search_with_durable(
                &sources,
                &[],
                &durable,
                &TranscriptSearchQuery {
                    query: "shared_dedup_token".into(),
                    scope: Some(Scope {
                        project: proj.clone(),
                        route: bogus_route.clone(),
                    }),
                    limit: Some(10),
                    ..Default::default()
                },
                Some(std::slice::from_ref(&proj)),
                std::slice::from_ref(&proj),
            );
            assert!(
                bogus.is_empty(),
                "must not index saved API sessions under native/literal route {bogus_route:?}"
            );
        }
        assert!(
            search_with_durable(
                &sources,
                &[],
                &durable,
                &TranscriptSearchQuery {
                    query: "unbound_wrong_route_sentinel".into(),
                    include_all_projects: true,
                    ..Default::default()
                },
                None,
                std::slice::from_ref(&proj),
            )
            .is_empty(),
            "unbound API transcript without binding/durable/codeox alias must not synthesize wrong route"
        );

        // D. Live session overlays under configured alias `"fast-api"` deduplicate cleanly
        //    with the saved transcripts on disk (1 hit per session, combining disk + live text!).
        let overlays = vec![
            LiveSessionOverlay {
                scope: Scope {
                    project: proj.clone(),
                    route: claude_fast_route.clone(),
                },
                thread_id: format!("claude:api:{claude_uuid}"),
                parent_thread_id: None,
                worker: false,
                title: "Claude API Live Title".into(),
                updated_at: 1_700_002_000,
                text: "shared_dedup_token claude_live_overlay_only_marker".into(),
            },
            LiveSessionOverlay {
                scope: Scope {
                    project: proj.clone(),
                    route: codex_fast_route.clone(),
                },
                thread_id: "codex-api-1".into(),
                parent_thread_id: None,
                worker: false,
                title: "Codex API Live Title".into(),
                updated_at: 1_700_002_100,
                text: "shared_dedup_token codex_live_overlay_only_marker".into(),
            },
        ];
        let dedup_hits = search_with_durable(
            &sources,
            &overlays,
            &durable,
            &TranscriptSearchQuery {
                query: "shared_dedup_token".into(),
                project: Some(proj.clone()),
                limit: Some(10),
                ..Default::default()
            },
            Some(std::slice::from_ref(&proj)),
            std::slice::from_ref(&proj),
        );
        assert_eq!(
            dedup_hits.len(),
            2,
            "live overlays must deduplicate against saved API transcripts: {dedup_hits:?}"
        );
        assert!(
            dedup_hits
                .iter()
                .all(|h| matches!(&h.scope.route.billing, Billing::Api(a) if a == "fast-api"))
        );

        // Both saved disk content and live overlay content remain searchable on the merged doc:
        for (route, saved_q, live_q) in [
            (
                &claude_fast_route,
                "claude_api_saved_marker",
                "claude_live_overlay_only_marker",
            ),
            (
                &codex_fast_route,
                "codex_api_saved_marker",
                "codex_live_overlay_only_marker",
            ),
        ] {
            for q in [saved_q, live_q] {
                let hits = search_with_durable(
                    &sources,
                    &overlays,
                    &durable,
                    &TranscriptSearchQuery {
                        query: q.into(),
                        scope: Some(Scope {
                            project: proj.clone(),
                            route: route.clone(),
                        }),
                        limit: Some(10),
                        ..Default::default()
                    },
                    Some(std::slice::from_ref(&proj)),
                    std::slice::from_ref(&proj),
                );
                assert_eq!(hits.len(), 1, "expected 1 merged hit for {q} on {route:?}");
            }
        }

        // E. Configured `codeox.toml` alias mapping (`id = "gpt-5.4-raw"`, `alias = "cli-fast"`)
        //    also resolves terminal-created Codex API sessions not yet in `durable`.
        fs::write(
            codex_home.join("codeox.toml"),
            "[providers.vendor]\nname = \"Vendor\"\nbase_url = \"https://api.example.test/v1\"\nwire_api = \"responses\"\nenv_key = \"VENDOR_KEY\"\ndiscovery = false\n[[providers.vendor.models]]\nid = \"gpt-5.4-raw\"\nalias = \"cli-fast\"\n",
        )
        .unwrap();
        let cli_hits = search_with_durable(
            &sources,
            &[],
            &[],
            &TranscriptSearchQuery {
                query: "unbound_wrong_route_sentinel".into(),
                scope: Some(Scope {
                    project: proj.clone(),
                    route: Route::codex_api("cli-fast".into()),
                }),
                limit: Some(10),
                ..Default::default()
            },
            Some(std::slice::from_ref(&proj)),
            std::slice::from_ref(&proj),
        );
        assert_eq!(cli_hits.len(), 1);
        assert_eq!(cli_hits[0].thread_id, "codex-unbound-1");
        assert_eq!(cli_hits[0].scope.route, Route::codex_api("cli-fast".into()));

        // F. Cached API transcripts revalidate cleanly when aliases in `codeox.toml` or
        //    `claude-routes.json` (`Bindings`) are renamed or removed without touching `.jsonl` files!
        fs::write(
            codex_home.join("codeox.toml"),
            "[providers.vendor]\nname = \"Vendor\"\nbase_url = \"https://api.example.test/v1\"\nwire_api = \"responses\"\nenv_key = \"VENDOR_KEY\"\ndiscovery = false\n[[providers.vendor.models]]\nid = \"gpt-5.4-raw\"\nalias = \"cli-turbo\"\n",
        )
        .unwrap();
        assert!(
            search_with_durable(
                &sources,
                &[],
                &[],
                &TranscriptSearchQuery {
                    query: "unbound_wrong_route_sentinel".into(),
                    scope: Some(Scope {
                        project: proj.clone(),
                        route: Route::codex_api("cli-fast".into()),
                    }),
                    limit: Some(10),
                    ..Default::default()
                },
                Some(std::slice::from_ref(&proj)),
                std::slice::from_ref(&proj),
            )
            .is_empty(),
            "old cached codeox.toml alias must not survive rename"
        );
        let renamed_cli_hits = search_with_durable(
            &sources,
            &[],
            &[],
            &TranscriptSearchQuery {
                query: "unbound_wrong_route_sentinel".into(),
                scope: Some(Scope {
                    project: proj.clone(),
                    route: Route::codex_api("cli-turbo".into()),
                }),
                limit: Some(10),
                ..Default::default()
            },
            Some(std::slice::from_ref(&proj)),
            std::slice::from_ref(&proj),
        );
        assert_eq!(renamed_cli_hits.len(), 1);
        assert_eq!(
            renamed_cli_hits[0].scope.route,
            Route::codex_api("cli-turbo".into())
        );

        // Removing the `codeox.toml` alias evicts the cached Codex API route cleanly:
        fs::remove_file(codex_home.join("codeox.toml")).unwrap();
        assert!(
            search_with_durable(
                &sources,
                &[],
                &[],
                &TranscriptSearchQuery {
                    query: "unbound_wrong_route_sentinel".into(),
                    include_all_projects: true,
                    ..Default::default()
                },
                None,
                std::slice::from_ref(&proj),
            )
            .is_empty(),
            "removed codeox.toml alias must evict stale cached API route"
        );

        // Replacing and removing a Claude `Bindings` (`claude-routes.json`) alias also updates/evicts cache:
        fs::remove_file(sources.desktop_dir.join("claude-routes.json")).unwrap();
        let claude_renamed_route = Runtime::Claude.route(Some("renamed-claude-api".into()));
        ox_desk_core::claude::catalog::Bindings::new(
            sources.desktop_dir.join("claude-routes.json"),
        )
        .bind(
            &proj,
            &codex_home.join("ox-clients/claude"),
            claude_uuid,
            "renamed-claude-api",
        )
        .unwrap();
        assert!(
            search_with_durable(
                &sources,
                &[],
                &[],
                &TranscriptSearchQuery {
                    query: "claude_api_saved_marker".into(),
                    scope: Some(Scope {
                        project: proj.clone(),
                        route: claude_fast_route.clone(),
                    }),
                    limit: Some(10),
                    ..Default::default()
                },
                Some(std::slice::from_ref(&proj)),
                std::slice::from_ref(&proj),
            )
            .is_empty(),
            "old cached Claude binding alias must not survive rename"
        );
        let renamed_claude_hits = search_with_durable(
            &sources,
            &[],
            &[],
            &TranscriptSearchQuery {
                query: "claude_api_saved_marker".into(),
                scope: Some(Scope {
                    project: proj.clone(),
                    route: claude_renamed_route.clone(),
                }),
                limit: Some(10),
                ..Default::default()
            },
            Some(std::slice::from_ref(&proj)),
            std::slice::from_ref(&proj),
        );
        assert_eq!(renamed_claude_hits.len(), 1);
        assert_eq!(renamed_claude_hits[0].scope.route, claude_renamed_route);

        fs::remove_file(sources.desktop_dir.join("claude-routes.json")).unwrap();
        assert!(
            search_with_durable(
                &sources,
                &[],
                &[],
                &TranscriptSearchQuery {
                    query: "claude_api_saved_marker".into(),
                    include_all_projects: true,
                    ..Default::default()
                },
                None,
                std::slice::from_ref(&proj),
            )
            .is_empty(),
            "removed Claude binding alias must evict stale cached API route"
        );
    }

    #[test]
    fn resolves_claude_subagent_child_keys_via_parent_journal_and_sidecars_and_deduplicates_overlays()
     {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let cache_dir = root.join("cache");
        let state_dir = root.join("state");
        let desktop_dir = root.join("desktop");
        let home = root.join("home");
        let proj = root.join("proj");
        for dir in [&cache_dir, &state_dir, &desktop_dir, &home, &proj] {
            fs::create_dir_all(dir).unwrap();
        }

        let parent_uuid = "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee";
        let claude_proj = home.join(".claude/projects/-proj");
        let subagents = claude_proj.join(parent_uuid).join("subagents");
        fs::create_dir_all(&subagents).unwrap();

        // Parent journal spawns `agent-a0` via `toolUseResult.agentId` (`toolu_parent_0`)
        // and also starts foreground `toolu_sidecar_1` (resolved via `agent-a1.meta.json`),
        // plus a `Bash` tool (`toolu_bash_not_agent`) that an invalid sidecar tries to claim.
        fs::write(
            claude_proj.join(format!("{parent_uuid}.jsonl")),
            format!(
                "{}\n{}\n{}\n",
                json!({
                    "type": "user",
                    "sessionId": parent_uuid,
                    "cwd": proj,
                    "message": {"role": "user", "content": "Delegate two subagent checks"}
                }),
                json!({
                    "type": "assistant",
                    "sessionId": parent_uuid,
                    "cwd": proj,
                    "message": {
                        "role": "assistant",
                        "model": "claude-sonnet-4-6",
                        "content": [
                            {"type": "tool_use", "name": "Agent", "id": "toolu_parent_0", "input": {"description": "Audit hooks"}},
                            {"type": "tool_use", "name": "Task", "id": "toolu_sidecar_1", "input": {"description": "Sidecar worker"}},
                            {"type": "tool_use", "name": "Bash", "id": "toolu_bash_not_agent", "input": {"command": "ls"}}
                        ]
                    }
                }),
                json!({
                    "type": "user",
                    "sessionId": parent_uuid,
                    "cwd": proj,
                    "toolUseResult": {"agentId": "a0", "description": "Audit hooks", "status": "completed"},
                    "message": {
                        "role": "user",
                        "content": [{"type": "tool_result", "tool_use_id": "toolu_parent_0", "content": "Done"}]
                    }
                }),
            ),
        )
        .unwrap();

        // 1. `subagents/agent-a0.jsonl` (linked via parent journal `toolUseResult.agentId`)
        //    which itself spawns nested `agent-nested2` (`toolu_nested_2`)!
        fs::write(
            subagents.join("agent-a0.jsonl"),
            format!(
                "{}\n{}\n",
                json!({
                    "type": "assistant",
                    "isSidechain": true,
                    "agentId": "a0",
                    "sessionId": parent_uuid,
                    "cwd": proj,
                    "message": {
                        "role": "assistant",
                        "content": [
                            {"type": "text", "text": "Found claude_subagent_a0_marker and shared_child_overlay_token"},
                            {"type": "tool_use", "name": "Agent", "id": "toolu_nested_2", "input": {"description": "Nested helper"}}
                        ]
                    }
                }),
                json!({
                    "type": "user",
                    "isSidechain": true,
                    "agentId": "a0",
                    "sessionId": parent_uuid,
                    "cwd": proj,
                    "toolUseResult": {"agentId": "nested2", "description": "Nested helper"},
                    "message": {
                        "role": "user",
                        "content": [{"type": "tool_result", "tool_use_id": "toolu_nested_2", "content": "Nested done"}]
                    }
                }),
            ),
        )
        .unwrap();

        // 2. `subagents/agent-a1.jsonl` + `agent-a1.meta.json` (linked via sidecar `toolUseId`)
        fs::write(
            subagents.join("agent-a1.meta.json"),
            r#"{"toolUseId":"toolu_sidecar_1"}"#,
        )
        .unwrap();
        fs::write(
            subagents.join("agent-a1.jsonl"),
            format!(
                "{}\n",
                json!({
                    "type": "assistant",
                    "isSidechain": true,
                    "agentId": "a1",
                    "sessionId": parent_uuid,
                    "cwd": proj,
                    "message": {"role": "assistant", "content": "Found claude_subagent_sidecar_marker"}
                }),
            ),
        )
        .unwrap();

        // 3. `subagents/agent-nested2.jsonl` (nested subagent under `toolu_parent_0`)
        fs::write(
            subagents.join("agent-nested2.jsonl"),
            format!(
                "{}\n",
                json!({
                    "type": "assistant",
                    "isSidechain": true,
                    "agentId": "nested2",
                    "sessionId": parent_uuid,
                    "cwd": proj,
                    "message": {"role": "assistant", "content": "Found claude_nested_subagent_marker"}
                }),
            ),
        )
        .unwrap();

        // 4. Unresolved orphan `agent-orphan.jsonl` and non-Agent `agent-bash.jsonl` MUST NOT
        //    produce fake `claude:subscription:agent-*` top-level sessions!
        fs::write(
            subagents.join("agent-orphan.jsonl"),
            format!(
                "{}\n",
                json!({
                    "type": "assistant",
                    "isSidechain": true,
                    "agentId": "orphan",
                    "sessionId": parent_uuid,
                    "cwd": proj,
                    "message": {"role": "assistant", "content": "unresolved_orphan_subagent_sentinel"}
                }),
            ),
        )
        .unwrap();
        fs::write(
            subagents.join("agent-bash.meta.json"),
            r#"{"toolUseId":"toolu_bash_not_agent"}"#,
        )
        .unwrap();
        fs::write(
            subagents.join("agent-bash.jsonl"),
            format!(
                "{}\n",
                json!({
                    "type": "assistant",
                    "isSidechain": true,
                    "agentId": "bash",
                    "sessionId": parent_uuid,
                    "cwd": proj,
                    "message": {"role": "assistant", "content": "non_agent_bash_sidecar_sentinel"}
                }),
            ),
        )
        .unwrap();

        let sources = TranscriptSources {
            cache_dir,
            state_dir,
            desktop_dir,
            home: Some(home),
            codex_home: None,
        };
        let parent_key = format!("claude:subscription:{parent_uuid}");
        let expected_a0_key = format!("{parent_key}/toolu_parent_0");
        let expected_a1_key = format!("{parent_key}/toolu_sidecar_1");
        let expected_nested_key = format!("{parent_key}/toolu_nested_2");

        let hits_a0 = search(
            &sources,
            &[],
            &TranscriptSearchQuery {
                query: "claude_subagent_a0_marker".into(),
                project: Some(proj.clone()),
                limit: Some(10),
                ..Default::default()
            },
            Some(std::slice::from_ref(&proj)),
            std::slice::from_ref(&proj),
        );
        assert_eq!(hits_a0.len(), 1);
        assert_eq!(hits_a0[0].thread_id, expected_a0_key);
        assert_eq!(
            hits_a0[0].parent_thread_id.as_deref(),
            Some(parent_key.as_str())
        );
        assert!(hits_a0[0].worker);

        let hits_a1 = search(
            &sources,
            &[],
            &TranscriptSearchQuery {
                query: "claude_subagent_sidecar_marker".into(),
                project: Some(proj.clone()),
                limit: Some(10),
                ..Default::default()
            },
            Some(std::slice::from_ref(&proj)),
            std::slice::from_ref(&proj),
        );
        assert_eq!(hits_a1.len(), 1);
        assert_eq!(hits_a1[0].thread_id, expected_a1_key);
        assert_eq!(
            hits_a1[0].parent_thread_id.as_deref(),
            Some(parent_key.as_str())
        );
        assert!(hits_a1[0].worker);

        let hits_nested = search(
            &sources,
            &[],
            &TranscriptSearchQuery {
                query: "claude_nested_subagent_marker".into(),
                project: Some(proj.clone()),
                limit: Some(10),
                ..Default::default()
            },
            Some(std::slice::from_ref(&proj)),
            std::slice::from_ref(&proj),
        );
        assert_eq!(hits_nested.len(), 1);
        assert_eq!(hits_nested[0].thread_id, expected_nested_key);
        assert_eq!(
            hits_nested[0].parent_thread_id.as_deref(),
            Some(expected_a0_key.as_str())
        );
        assert!(hits_nested[0].worker);

        for unlinked in [
            "unresolved_orphan_subagent_sentinel",
            "non_agent_bash_sidecar_sentinel",
        ] {
            assert!(
                search(
                    &sources,
                    &[],
                    &TranscriptSearchQuery {
                        query: unlinked.into(),
                        include_all_projects: true,
                        ..Default::default()
                    },
                    None,
                    std::slice::from_ref(&proj),
                )
                .is_empty(),
                "unresolved subagent {unlinked} must not synthesize fake top-level Claude session"
            );
        }

        // Deduplicates cleanly against a live child overlay addressed by `<parent-key>/<tool-use-id>`!
        let overlays = vec![LiveSessionOverlay {
            scope: Scope {
                project: proj.clone(),
                route: Runtime::Claude.route(None),
            },
            thread_id: expected_a0_key.clone(),
            parent_thread_id: Some(parent_key.clone()),
            worker: true,
            title: "Audit hooks (live)".into(),
            updated_at: 1_800_000_000,
            text: "shared_child_overlay_token live_only_child_stream_marker".into(),
        }];
        let dedup = search(
            &sources,
            &overlays,
            &TranscriptSearchQuery {
                query: "shared_child_overlay_token".into(),
                project: Some(proj.clone()),
                limit: Some(10),
                ..Default::default()
            },
            Some(std::slice::from_ref(&proj)),
            std::slice::from_ref(&proj),
        );
        assert_eq!(
            dedup.len(),
            1,
            "saved subagent and live child overlay must deduplicate to 1 hit: {dedup:?}"
        );
        assert_eq!(dedup[0].thread_id, expected_a0_key);
        assert_eq!(
            dedup[0].parent_thread_id.as_deref(),
            Some(parent_key.as_str())
        );
        assert!(dedup[0].worker);
        assert_eq!(dedup[0].title, "Audit hooks (live)");
    }

    #[test]
    fn preserves_codex_source_thread_spawn_lineage_and_parentless_guardian_worker_grouping() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let cache_dir = root.join("cache");
        let state_dir = root.join("state");
        let desktop_dir = root.join("desktop");
        let codex_home = root.join("codex");
        let proj = root.join("proj");
        let sessions = codex_home.join("sessions/2026/12/31");
        for dir in [&cache_dir, &state_dir, &desktop_dir, &sessions, &proj] {
            fs::create_dir_all(dir).unwrap();
        }

        // 1. Codex subagent whose parent is recorded in `source.subagent.thread_spawn.parent_thread_id`
        fs::write(
            sessions.join("rollout-spawned.jsonl"),
            format!(
                "{}\n{}\n",
                json!({
                    "type": "session_meta",
                    "payload": {
                        "id": "codex-sub-1",
                        "cwd": proj,
                        "agent_nickname": "Indexer Explorer",
                        "source": {
                            "subagent": {
                                "thread_spawn": {
                                    "parent_thread_id": "codex-lead-root"
                                }
                            }
                        }
                    }
                }),
                json!({
                    "type": "message",
                    "payload": {"role": "assistant", "text": "codex_thread_spawn_lineage_marker"}
                }),
            ),
        )
        .unwrap();

        // 2. Parentless Guardian review (`source: {"subagent": {"other": "guardian"}}`)
        fs::write(
            sessions.join("rollout-guardian-orphan.jsonl"),
            format!(
                "{}\n{}\n",
                json!({
                    "type": "session_meta",
                    "payload": {
                        "id": "codex-guardian-orphan",
                        "cwd": proj,
                        "name": "Guardian review",
                        "source": {
                            "subagent": {
                                "other": "guardian"
                            }
                        }
                    }
                }),
                json!({
                    "type": "message",
                    "payload": {"role": "assistant", "text": "codex_parentless_guardian_marker"}
                }),
            ),
        )
        .unwrap();

        // 3. `thread_source: "guardian_review"` subagent marker without parent
        fs::write(
            sessions.join("rollout-thread-source-guardian.jsonl"),
            format!(
                "{}\n{}\n",
                json!({
                    "type": "session_meta",
                    "payload": {
                        "id": "codex-ts-guardian",
                        "cwd": proj,
                        "thread_source": "guardian_review"
                    }
                }),
                json!({
                    "type": "message",
                    "payload": {"role": "assistant", "text": "codex_thread_source_guardian_marker"}
                }),
            ),
        )
        .unwrap();

        let sources = TranscriptSources {
            cache_dir,
            state_dir,
            desktop_dir,
            home: None,
            codex_home: Some(codex_home),
        };

        let spawn_hits = search(
            &sources,
            &[],
            &TranscriptSearchQuery {
                query: "codex_thread_spawn_lineage_marker".into(),
                project: Some(proj.clone()),
                limit: Some(10),
                ..Default::default()
            },
            Some(std::slice::from_ref(&proj)),
            std::slice::from_ref(&proj),
        );
        assert_eq!(spawn_hits.len(), 1);
        assert_eq!(spawn_hits[0].thread_id, "codex-sub-1");
        assert_eq!(
            spawn_hits[0].parent_thread_id.as_deref(),
            Some("codex-lead-root")
        );
        assert!(!spawn_hits[0].worker);
        assert_eq!(spawn_hits[0].title, "Indexer Explorer");

        for (query_str, expected_id) in [
            ("codex_parentless_guardian_marker", "codex-guardian-orphan"),
            ("codex_thread_source_guardian_marker", "codex-ts-guardian"),
        ] {
            let g_hits = search(
                &sources,
                &[],
                &TranscriptSearchQuery {
                    query: query_str.into(),
                    project: Some(proj.clone()),
                    limit: Some(10),
                    ..Default::default()
                },
                Some(std::slice::from_ref(&proj)),
                std::slice::from_ref(&proj),
            );
            assert_eq!(g_hits.len(), 1);
            assert_eq!(g_hits[0].thread_id, expected_id);
            assert_eq!(g_hits[0].parent_thread_id, None);
            assert!(
                g_hits[0].worker,
                "parentless guardian / subagent {expected_id} must set worker = true so it is not grouped as an independent lead"
            );
        }
    }

    #[test]
    fn path_queries_match_multi_segment_file_paths_and_highlight_snippets_cleanly() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let cache_dir = root.join("cache");
        let state_dir = root.join("state");
        let desktop_dir = root.join("desktop");
        let codex_home = root.join("codex");
        let proj = root.join("proj");
        let sessions = codex_home.join("sessions/2026/12/31");
        for dir in [&cache_dir, &state_dir, &desktop_dir, &sessions, &proj] {
            fs::create_dir_all(dir).unwrap();
        }

        let long_intro =
            "The desktop app happened to load src/main.rs earlier during startup checks. "
                .repeat(6);
        fs::write(
            sessions.join("rollout-paths.jsonl"),
            format!(
                "{}\n{}\n",
                json!({
                    "type": "session_meta",
                    "payload": {"id": "path-hit-1", "cwd": proj, "name": "Fix hook and search paths"}
                }),
                json!({
                    "type": "message",
                    "payload": {
                        "role": "assistant",
                        "text": format!(
                            "{long_intro}Patched app/ox-host/src/engine.rs:2746 and updated tokenizer in src/transcript_index.rs for path queries."
                        )
                    }
                }),
            ),
        )
        .unwrap();

        fs::write(
            sessions.join("rollout-scattered.jsonl"),
            format!(
                "{}\n{}\n",
                json!({
                    "type": "session_meta",
                    "payload": {"id": "scattered-2", "cwd": proj, "name": "Scattered words"}
                }),
                json!({
                    "type": "message",
                    "payload": {
                        "role": "assistant",
                        "text": "The app uses ox-host crate where src holds the engine loop."
                    }
                }),
            ),
        )
        .unwrap();

        let sources = TranscriptSources {
            cache_dir,
            state_dir,
            desktop_dir,
            home: None,
            codex_home: Some(codex_home),
        };

        // 1. Multi-segment path query `app/ox-host/src/engine` matches and ranks contiguous path first!
        let engine_hits = search(
            &sources,
            &[],
            &TranscriptSearchQuery {
                query: "app/ox-host/src/engine".into(),
                project: Some(proj.clone()),
                limit: Some(10),
                ..Default::default()
            },
            Some(std::slice::from_ref(&proj)),
            std::slice::from_ref(&proj),
        );
        assert!(!engine_hits.is_empty());
        assert_eq!(engine_hits[0].thread_id, "path-hit-1");
        assert!(
            engine_hits[0].snippet.contains("app/ox-host/src/engine"),
            "snippet must center on the matched path rather than early 'app'/'src' tokens: {:?}",
            engine_hits[0].snippet
        );
        let highlighted_engine: Vec<&str> = engine_hits[0]
            .highlights
            .iter()
            .map(|sp| &engine_hits[0].snippet[sp.start..sp.end])
            .collect();
        assert!(
            highlighted_engine
                .iter()
                .any(|s| s.starts_with("app/ox-host/src/engine")),
            "expected contiguous path highlight in {highlighted_engine:?}"
        );

        // 2. Path with extension `src/transcript_index.rs` matches and highlights cleanly!
        let idx_hits = search(
            &sources,
            &[],
            &TranscriptSearchQuery {
                query: "src/transcript_index.rs".into(),
                project: Some(proj.clone()),
                limit: Some(10),
                ..Default::default()
            },
            Some(std::slice::from_ref(&proj)),
            std::slice::from_ref(&proj),
        );
        assert_eq!(idx_hits.len(), 1);
        assert_eq!(idx_hits[0].thread_id, "path-hit-1");
        assert!(
            idx_hits[0].snippet.contains("src/transcript_index.rs"),
            "snippet must contain src/transcript_index.rs, got {:?}",
            idx_hits[0].snippet
        );
        let highlighted_idx: Vec<&str> = idx_hits[0]
            .highlights
            .iter()
            .map(|sp| &idx_hits[0].snippet[sp.start..sp.end])
            .collect();
        assert!(
            highlighted_idx.contains(&"src/transcript_index.rs"),
            "expected full src/transcript_index.rs highlight in {highlighted_idx:?}"
        );
    }

    #[test]
    fn large_claude_parent_journal_does_not_lose_small_subagent_child_content() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let cache_dir = root.join("cache");
        let state_dir = root.join("state");
        let desktop_dir = root.join("desktop");
        let home = root.join("home");
        let proj = root.join("proj");
        let parent_uuid = "11111111-2222-3333-4444-555555555555";
        let claude_proj = home.join(".claude/projects/proj-large-parent");
        let subagents = claude_proj.join(parent_uuid).join("subagents");
        for dir in [&cache_dir, &state_dir, &desktop_dir, &subagents, &proj] {
            fs::create_dir_all(dir).unwrap();
        }

        // Write a large parent Claude journal (> 1.1 MiB, far exceeding `MAX_HEAD_READ_BYTES + MAX_TAIL_READ_BYTES` = 96 KiB).
        let mut parent_buf = String::with_capacity(1200 * 1024);
        parent_buf.push_str(&format!(
            "{}\n{}\n",
            json!({
                "type": "user",
                "sessionId": parent_uuid,
                "cwd": proj,
                "message": {"role": "user", "content": "Investigate large repository logs"}
            }),
            json!({
                "type": "assistant",
                "sessionId": parent_uuid,
                "cwd": proj,
                "message": {
                    "role": "assistant",
                    "model": "claude-sonnet-4-6",
                    "content": [
                        {"type": "tool_use", "name": "Agent", "id": "toolu_tiny_child", "input": {"description": "Tiny subagent"}},
                        {"type": "tool_use", "name": "Agent", "id": "toolu_mid_child", "input": {"description": "Mid subagent"}},
                        {"type": "tool_use", "name": "Agent", "id": "toolu_tail_child", "input": {"description": "Tail subagent"}}
                    ]
                }
            }),
        ));
        let filler_line = format!(
            "{}\n",
            json!({
                "type": "assistant",
                "sessionId": parent_uuid,
                "cwd": proj,
                "message": {"role": "assistant", "content": "x".repeat(4096)}
            })
        );
        while parent_buf.len() < 1150 * 1024 {
            parent_buf.push_str(&filler_line);
        }
        parent_buf.push_str(&format!(
            "{}\n{}\n{}\n",
            json!({
                "type": "user",
                "sessionId": parent_uuid,
                "cwd": proj,
                "toolUseResult": {"agentId": "tiny1", "description": "Tiny subagent", "status": "completed"},
                "message": {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "toolu_tiny_child", "content": "ok"}]}
            }),
            json!({
                "type": "user",
                "sessionId": parent_uuid,
                "cwd": proj,
                "toolUseResult": {"agentId": "mid2", "description": "Mid subagent", "status": "completed"},
                "message": {"type": "user", "role": "user", "content": [{"type": "tool_result", "tool_use_id": "toolu_mid_child", "content": "ok"}]}
            }),
            json!({
                "type": "user",
                "sessionId": parent_uuid,
                "cwd": proj,
                "toolUseResult": {"agentId": "tail3", "description": "Tail subagent", "status": "completed"},
                "message": {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "toolu_tail_child", "content": "ok"}]}
            }),
        ));
        let parent_path = claude_proj.join(format!("{parent_uuid}.jsonl"));
        fs::write(&parent_path, &parent_buf).unwrap();
        assert!(
            fs::metadata(&parent_path).unwrap().len()
                > (MAX_HEAD_READ_BYTES + MAX_TAIL_READ_BYTES) * 10
        );

        // Child 1: Very small child JSONL (~250 bytes, intentionally without trailing newline so
        // forcing the >96 KiB head+tail path with `parent_len + child_len` would drop this line!).
        fs::write(
            subagents.join("agent-tiny1.jsonl"),
            json!({
                "type": "assistant",
                "isSidechain": true,
                "agentId": "tiny1",
                "sessionId": parent_uuid,
                "cwd": proj,
                "message": {"role": "assistant", "content": "unique_tiny_subagent_token_alpha"}
            })
            .to_string(),
        )
        .unwrap();

        // Child 2: ~40 KiB child JSONL (> `MAX_HEAD_READ_BYTES` = 32 KiB, < 96 KiB threshold) where
        // unique content sits near 38 KiB — seeking to `(parent + child) - 64 KiB` previously jumped
        // past the 40 KiB child file's EOF and lost everything past 32 KiB!
        let mut mid_buf = String::with_capacity(42 * 1024);
        while mid_buf.len() < (MAX_HEAD_READ_BYTES as usize) + 4096 {
            mid_buf.push_str(&format!(
                "{}\n",
                json!({
                    "type": "assistant",
                    "isSidechain": true,
                    "agentId": "mid2",
                    "sessionId": parent_uuid,
                    "cwd": proj,
                    "message": {"role": "assistant", "content": "padding ".repeat(64)}
                })
            ));
        }
        mid_buf.push_str(&format!(
            "{}\n",
            json!({
                "type": "assistant",
                "isSidechain": true,
                "agentId": "mid2",
                "sessionId": parent_uuid,
                "cwd": proj,
                "message": {"role": "assistant", "content": "unique_mid_subagent_token_bravo"}
            })
        ));
        fs::write(subagents.join("agent-mid2.jsonl"), &mid_buf).unwrap();
        assert!(
            (mid_buf.len() as u64) > MAX_HEAD_READ_BYTES
                && (mid_buf.len() as u64) < MAX_HEAD_READ_BYTES + MAX_TAIL_READ_BYTES
        );

        // Child 3: ~110 KiB child JSONL (> 96 KiB threshold, so tail-seek genuinely activates on the
        // child file itself) — must seek relative to `child.len()` (110 KiB), NOT `parent + child`!
        let mut tail_buf = String::with_capacity(115 * 1024);
        while tail_buf.len() < ((MAX_HEAD_READ_BYTES + MAX_TAIL_READ_BYTES) as usize) + 8192 {
            tail_buf.push_str(&format!(
                "{}\n",
                json!({
                    "type": "progress",
                    "isSidechain": true,
                    "agentId": "tail3",
                    "sessionId": parent_uuid,
                    "cwd": proj,
                    "data": "childpad ".repeat(64)
                })
            ));
        }
        tail_buf.push_str(&format!(
            "{}\n",
            json!({
                "type": "assistant",
                "isSidechain": true,
                "agentId": "tail3",
                "sessionId": parent_uuid,
                "cwd": proj,
                "message": {"role": "assistant", "content": "unique_tail_subagent_token_charlie"}
            })
        ));
        fs::write(subagents.join("agent-tail3.jsonl"), &tail_buf).unwrap();

        let sources = TranscriptSources {
            cache_dir,
            state_dir,
            desktop_dir,
            home: Some(home),
            codex_home: None,
        };
        let parent_key = format!("claude:subscription:{parent_uuid}");

        // Seed a stale v5 cache carrying a truncated child entry with matching mtime/composite
        // fingerprint so we verify the `INDEX_VERSION` bump discards it and rebuilds full content.
        let tiny_path = subagents.join("agent-tiny1.jsonl");
        let tiny_meta = fs::metadata(&tiny_path).unwrap();
        let parent_meta = fs::metadata(&parent_path).unwrap();
        let stale_fingerprint = tiny_meta.len().saturating_add(parent_meta.len());
        let stale_mtime_sec = tiny_meta.mtime().max(parent_meta.mtime());
        let stale_mtime_nsec = if parent_meta.mtime() > tiny_meta.mtime() {
            parent_meta.mtime_nsec()
        } else if parent_meta.mtime() == tiny_meta.mtime() {
            tiny_meta.mtime_nsec().max(parent_meta.mtime_nsec())
        } else {
            tiny_meta.mtime_nsec()
        };
        let stale_cache = CachedIndexOnDisk {
            version: INDEX_VERSION - 1,
            docs: vec![IndexedDoc {
                source_key: format!("claude-sub:{}", tiny_path.display()),
                source_path: Some(tiny_path.clone()),
                thread_id: format!("{parent_key}/toolu_tiny_child"),
                project: proj.clone(),
                route: Route {
                    runtime: Runtime::Claude,
                    billing: Billing::Subscription,
                },
                title: "Stale truncated child".into(),
                updated_at: stale_mtime_sec,
                parent_thread_id: Some(parent_key.clone()),
                worker: true,
                mtime_sec: stale_mtime_sec,
                mtime_nsec: stale_mtime_nsec,
                file_size: stale_fingerprint,
                text: "truncated_stale_v5_content".into(),
                model_hints: Vec::new(),
            }],
        };
        fs::write(
            sources.cache_dir.join(INDEX_FILE),
            serde_json::to_vec(&stale_cache).unwrap(),
        )
        .unwrap();

        for (needle, expected_tool) in [
            ("unique_tiny_subagent_token_alpha", "toolu_tiny_child"),
            ("unique_mid_subagent_token_bravo", "toolu_mid_child"),
            ("unique_tail_subagent_token_charlie", "toolu_tail_child"),
        ] {
            let hits = search(
                &sources,
                &[],
                &TranscriptSearchQuery {
                    query: needle.into(),
                    project: Some(proj.clone()),
                    limit: Some(10),
                    ..Default::default()
                },
                Some(std::slice::from_ref(&proj)),
                std::slice::from_ref(&proj),
            );
            assert_eq!(
                hits.len(),
                1,
                "expected child token {needle} to be indexed despite large parent journal"
            );
            assert_eq!(hits[0].thread_id, format!("{parent_key}/{expected_tool}"));
            assert_eq!(
                hits[0].parent_thread_id.as_deref(),
                Some(parent_key.as_str())
            );
            assert!(hits[0].worker);
        }

        let rebuilt: CachedIndexOnDisk =
            serde_json::from_slice(&fs::read(sources.cache_dir.join(INDEX_FILE)).unwrap()).unwrap();
        assert_eq!(rebuilt.version, INDEX_VERSION);
        assert!(
            search(
                &sources,
                &[],
                &TranscriptSearchQuery {
                    query: "truncated_stale_v5_content".into(),
                    project: Some(proj.clone()),
                    limit: Some(10),
                    ..Default::default()
                },
                Some(std::slice::from_ref(&proj)),
                std::slice::from_ref(&proj),
            )
            .is_empty(),
            "stale v5 truncated cache entry must be discarded after version bump"
        );
    }

    #[test]
    fn multibyte_utf8_split_across_head_and_tail_boundaries_preserves_session_and_matches_both() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let cache_dir = root.join("cache");
        let state_dir = root.join("state");
        let desktop_dir = root.join("desktop");
        let home = root.join("home");
        let proj = root.join("proj");
        let session_uuid = "99999999-8888-7777-6666-555555555555";
        let claude_proj = home.join(".claude/projects/proj-utf8-boundaries");
        for dir in [&cache_dir, &state_dir, &desktop_dir, &claude_proj, &proj] {
            fs::create_dir_all(dir).unwrap();
        }

        let mut buf = String::with_capacity(115 * 1024);
        buf.push_str(&format!(
            "{}\n",
            json!({
                "type": "user",
                "sessionId": session_uuid,
                "cwd": proj,
                "message": {
                    "role": "user",
                    "content": "Investigate unique_head_multibyte_boundary_token_alpha carefully"
                }
            })
        ));

        // Place 2-byte UTF-8 `'é'` (`0xC3 0xA9`) strictly across `MAX_HEAD_READ_BYTES` (32,768):
        // byte 32,767 == 0xC3 and byte 32,768 == 0xA9.
        let line_prefix = "{\"type\":\"progress\",\"data\":\"";
        let line_suffix = "\"}\n";
        let head_limit = MAX_HEAD_READ_BYTES as usize;
        assert!(buf.len() + line_prefix.len() < head_limit - 1);
        let pad_before_head_split = head_limit - 1 - (buf.len() + line_prefix.len());
        buf.push_str(line_prefix);
        buf.push_str(&"a".repeat(pad_before_head_split));
        buf.push('é');
        buf.push_str(&"b".repeat(64));
        buf.push_str(line_suffix);

        // Middle filler so total size comfortably exceeds `MAX_HEAD_READ_BYTES + MAX_TAIL_READ_BYTES` (96 KiB).
        let mid_line = format!(
            "{}\n",
            json!({
                "type": "progress",
                "data": "m".repeat(1024)
            })
        );
        for _ in 0..12 {
            buf.push_str(&mid_line);
        }

        let tail_msg_line = format!(
            "{}\n",
            json!({
                "type": "assistant",
                "sessionId": session_uuid,
                "cwd": proj,
                "message": {
                    "role": "assistant",
                    "content": "Resolved unique_tail_multibyte_boundary_token_omega cleanly"
                }
            })
        );

        // Place another 2-byte UTF-8 `'é'` (`0xC3 0xA9`) strictly across `tail_start`
        // (`total_size - MAX_TAIL_READ_BYTES`): `raw[tail_start - 1] == 0xC3`, `raw[tail_start] == 0xA9`.
        buf.push_str(line_prefix);
        buf.push_str(&"p".repeat(32));
        let tail_split_first_byte = buf.len();
        buf.push('é');
        let pad_after_tail_split =
            (MAX_TAIL_READ_BYTES as usize) - 1 - line_suffix.len() - tail_msg_line.len();
        buf.push_str(&"z".repeat(pad_after_tail_split));
        buf.push_str(line_suffix);
        buf.push_str(&tail_msg_line);

        let raw = buf.as_bytes();
        assert!(
            (raw.len() as u64) > MAX_HEAD_READ_BYTES + MAX_TAIL_READ_BYTES,
            "expected transcript > 96 KiB, got {}",
            raw.len()
        );
        assert_eq!(raw[head_limit - 1], 0xC3);
        assert_eq!(raw[head_limit], 0xA9);
        let tail_start = raw.len() - (MAX_TAIL_READ_BYTES as usize);
        assert_eq!(tail_start, tail_split_first_byte + 1);
        assert_eq!(raw[tail_start - 1], 0xC3);
        assert_eq!(raw[tail_start], 0xA9);
        for line in buf.lines() {
            serde_json::from_str::<Value>(line).expect("every JSONL line must be valid JSON");
        }

        let transcript_path = claude_proj.join(format!("{session_uuid}.jsonl"));
        fs::write(&transcript_path, raw).unwrap();

        let sources = TranscriptSources {
            cache_dir,
            state_dir,
            desktop_dir,
            home: Some(home),
            codex_home: None,
        };
        let expected_tid = format!("claude:subscription:{session_uuid}");

        for needle in [
            "unique_head_multibyte_boundary_token_alpha",
            "unique_tail_multibyte_boundary_token_omega",
        ] {
            let hits = search(
                &sources,
                &[],
                &TranscriptSearchQuery {
                    query: needle.into(),
                    project: Some(proj.clone()),
                    limit: Some(10),
                    ..Default::default()
                },
                Some(std::slice::from_ref(&proj)),
                std::slice::from_ref(&proj),
            );
            assert_eq!(
                hits.len(),
                1,
                "expected {needle} to be indexed when multibyte UTF-8 straddles head/tail boundaries"
            );
            assert_eq!(hits[0].thread_id, expected_tid);
        }

        let rebuilt: CachedIndexOnDisk =
            serde_json::from_slice(&fs::read(sources.cache_dir.join(INDEX_FILE)).unwrap()).unwrap();
        assert_eq!(rebuilt.version, 7);
        assert_eq!(rebuilt.version, INDEX_VERSION);
    }
}
