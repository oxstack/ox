//! Disposable, pure-Rust hybrid Trigram + BM25 full-text transcript search index.
//!
//! Stored strictly inside `ox-host`'s cache directory (`transcript-index-v1.json`).
//! Native `~/.codex`, `~/.claude`, `agy`, `opencode`, and `oxa` files remain 100%
//! authoritative: corrupting, deleting, or bumping the version of this cache index
//! transparently rebuilds it from disk with mtime + size incremental change detection.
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
};

const INDEX_FILE: &str = "transcript-index-v1.json";
const INDEX_VERSION: u32 = 1;

const MAX_INDEXED_DOCS: usize = 2048;
const MAX_HEAD_READ_BYTES: u64 = 32 * 1024;
const MAX_TAIL_READ_BYTES: u64 = 64 * 1024;
const MAX_TEXT_PER_DOC: usize = 48 * 1024;
const MAX_CORPUS_BYTES: usize = 24 * 1024 * 1024;
const MAX_SCAN_DEPTH: usize = 6;
const SNIPPET_WINDOW_CHARS: usize = 140;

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
    pub title: String,
    pub updated_at: i64,
    pub text: String,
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
pub(crate) fn search(
    sources: &TranscriptSources,
    overlays: &[LiveSessionOverlay],
    query: &TranscriptSearchQuery,
    allowed_roots: Option<&[PathBuf]>,
    known_host_roots: &[PathBuf],
) -> Vec<TranscriptSearchHit> {
    if !query.is_valid() {
        return Vec::new();
    }
    let needle = query.query.trim();
    if needle.is_empty() {
        return Vec::new();
    }

    let docs = load_and_refresh_docs(sources, overlays);
    let canonical_scope_filter = query.scope.as_ref().map(|s| Scope {
        project: s
            .project
            .canonicalize()
            .unwrap_or_else(|_| s.project.clone()),
        route: s.route.clone(),
    });

    let filtered_docs: Vec<IndexedDoc> = docs
        .into_iter()
        .filter(|doc| {
            if let Some(req_scope) = &canonical_scope_filter {
                return doc.route == req_scope.route
                    && ox_desk_core::projects::contains(&req_scope.project, &doc.project);
            }
            if let Some(roots) = allowed_roots {
                return roots
                    .iter()
                    .any(|root| ox_desk_core::projects::contains(root, &doc.project));
            }
            if query.include_all_projects {
                return known_host_roots.is_empty()
                    || known_host_roots
                        .iter()
                        .any(|root| ox_desk_core::projects::contains(root, &doc.project));
            }
            false
        })
        .collect();

    if filtered_docs.is_empty() {
        return Vec::new();
    }

    let index = InvertedIndex::build(filtered_docs);
    index.query(needle, query.normalized_limit())
}

fn load_and_refresh_docs(
    sources: &TranscriptSources,
    overlays: &[LiveSessionOverlay],
) -> Vec<IndexedDoc> {
    let cache_path = sources.cache_dir.join(INDEX_FILE);
    let mut cached_by_key: HashMap<String, IndexedDoc> = fs::read(&cache_path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<CachedIndexOnDisk>(&bytes).ok())
        .filter(|disk| disk.version == INDEX_VERSION)
        .map(|disk| {
            disk.docs
                .into_iter()
                .map(|d| (d.source_key.clone(), d))
                .collect()
        })
        .unwrap_or_default();

    let mut dirty = false;
    let discovered = discover_transcript_files(sources);
    let mut next_docs = Vec::with_capacity(discovered.len() + overlays.len());
    let mut seen_keys = HashSet::with_capacity(discovered.len());

    let agy_meta = load_antigravity_catalog(&sources.desktop_dir);
    let titles_map = load_custom_titles(&sources.desktop_dir);

    for candidate in discovered {
        let key = candidate.key();
        seen_keys.insert(key.clone());
        if let Some(existing) = cached_by_key.remove(&key)
            && existing.mtime_sec == candidate.mtime_sec
            && existing.mtime_nsec == candidate.mtime_nsec
            && existing.file_size == candidate.file_size
        {
            next_docs.push(existing);
            continue;
        }
        if let Some(mut parsed) = parse_candidate(&candidate, &agy_meta) {
            if let Some(custom) = titles_map.get(&parsed.thread_id)
                && !custom.trim().is_empty()
            {
                parsed.title.clone_from(custom);
            }
            dirty = true;
            next_docs.push(parsed);
        }
    }

    if !cached_by_key.is_empty() {
        // At least one previously indexed file disappeared.
        dirty = true;
    }

    // Sort newest first and enforce global document + corpus byte caps before saving cache.
    next_docs.sort_by(|a, b| {
        b.updated_at
            .cmp(&a.updated_at)
            .then_with(|| a.source_key.cmp(&b.source_key))
    });
    if next_docs.len() > MAX_INDEXED_DOCS {
        next_docs.truncate(MAX_INDEXED_DOCS);
        dirty = true;
    }
    let mut total_bytes = 0usize;
    next_docs.retain(|doc| {
        total_bytes += doc.text.len() + doc.title.len();
        total_bytes <= MAX_CORPUS_BYTES
    });

    if dirty {
        let _ = persist_cache(&sources.cache_dir, &cache_path, &next_docs);
    }

    // Merge live session overlays in memory without writing live unsaved state to cache if already present.
    let mut by_session: HashMap<(PathBuf, Route, String), IndexedDoc> = HashMap::new();
    for doc in next_docs {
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
        let capped_text = cap_utf8(&ov.text, MAX_TEXT_PER_DOC);
        match by_session.get_mut(&key) {
            Some(existing) => {
                if !ov.title.trim().is_empty() {
                    existing.title = ov.title.clone();
                }
                if ov.parent_thread_id.is_some() {
                    existing.parent_thread_id.clone_from(&ov.parent_thread_id);
                }
                existing.updated_at = existing.updated_at.max(ov.updated_at);
                if !capped_text.is_empty() && !existing.text.contains(&capped_text) {
                    let combined = format!("{}\n{}", existing.text, capped_text);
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
                        file_size: capped_text.len() as u64,
                        project: canon_proj,
                        route: ov.scope.route.clone(),
                        thread_id: ov.thread_id.clone(),
                        parent_thread_id: ov.parent_thread_id.clone(),
                        title: if ov.title.trim().is_empty() {
                            "Untitled thread".into()
                        } else {
                            ov.title.clone()
                        },
                        updated_at: ov.updated_at,
                        text: capped_text,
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
enum CandidateKind {
    Codex {
        api_profile: bool,
    },
    Claude {
        api_profile: bool,
        parent_id: Option<String>,
    },
    Antigravity {
        session_id: String,
    },
    Oxa,
}

#[derive(Clone, Debug)]
struct CandidateFile {
    kind: CandidateKind,
    path: PathBuf,
    mtime_sec: i64,
    mtime_nsec: i64,
    file_size: u64,
}

impl CandidateFile {
    fn key(&self) -> String {
        self.path.to_string_lossy().into_owned()
    }
}

fn stat_regular(path: &Path) -> Option<(i64, i64, u64)> {
    let meta = fs::symlink_metadata(path).ok()?;
    if !meta.is_file() || meta.len() == 0 {
        return None;
    }
    Some((meta.mtime(), meta.mtime_nsec(), meta.len()))
}

fn discover_transcript_files(sources: &TranscriptSources) -> Vec<CandidateFile> {
    let mut out = Vec::new();

    // 1. Codex (`<codex_home>/sessions/**/*.jsonl` + `<codex_home>/ox-clients/codex/sessions/**/*.jsonl`)
    if let Some(codex_home) = &sources.codex_home {
        collect_jsonl_recursive(
            &codex_home.join("sessions"),
            0,
            &mut |path, mtime_sec, mtime_nsec, file_size| {
                out.push(CandidateFile {
                    kind: CandidateKind::Codex { api_profile: false },
                    path,
                    mtime_sec,
                    mtime_nsec,
                    file_size,
                });
            },
        );
        collect_jsonl_recursive(
            &codex_home.join("ox-clients/codex/sessions"),
            0,
            &mut |path, mtime_sec, mtime_nsec, file_size| {
                out.push(CandidateFile {
                    kind: CandidateKind::Codex { api_profile: true },
                    path,
                    mtime_sec,
                    mtime_nsec,
                    file_size,
                });
            },
        );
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
        if let Ok(entries) = fs::read_dir(&brain) {
            for entry in entries.flatten() {
                let id = entry.file_name().to_string_lossy().into_owned();
                if id.is_empty() || id.starts_with('.') {
                    continue;
                }
                let tpath = entry.path().join(".system_generated/logs/transcript.jsonl");
                if let Some((mtime_sec, mtime_nsec, file_size)) = stat_regular(&tpath) {
                    out.push(CandidateFile {
                        kind: CandidateKind::Antigravity { session_id: id },
                        path: tpath,
                        mtime_sec,
                        mtime_nsec,
                        file_size,
                    });
                }
            }
        }
    }

    // 4. Oxa (`<state_dir>/oxa/*/*.json` and `<state_dir>/session-generations/secondary/oxa/*/*.json`)
    for oxa_root in [
        sources.state_dir.join("oxa"),
        sources.state_dir.join("session-generations/secondary/oxa"),
    ] {
        collect_oxa_files(&oxa_root, &mut out);
    }

    out
}

fn collect_jsonl_recursive(
    dir: &Path,
    depth: usize,
    emit: &mut impl FnMut(PathBuf, i64, i64, u64),
) {
    if depth > MAX_SCAN_DEPTH {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_dir() {
            collect_jsonl_recursive(&path, depth + 1, emit);
        } else if ft.is_file()
            && path.extension().and_then(|e| e.to_str()) == Some("jsonl")
            && let Some((ms, mn, sz)) = stat_regular(&path)
        {
            emit(path, ms, mn, sz);
        }
    }
}

fn collect_claude_projects(projects_dir: &Path, api_profile: bool, out: &mut Vec<CandidateFile>) {
    let Ok(proj_entries) = fs::read_dir(projects_dir) else {
        return;
    };
    for proj_entry in proj_entries.flatten() {
        if !proj_entry.file_type().is_ok_and(|t| t.is_dir()) {
            continue;
        }
        let Ok(files) = fs::read_dir(proj_entry.path()) else {
            continue;
        };
        for item in files.flatten() {
            let path = item.path();
            let Ok(ft) = item.file_type() else {
                continue;
            };
            if ft.is_file()
                && path.extension().and_then(|e| e.to_str()) == Some("jsonl")
                && let Some((ms, mn, sz)) = stat_regular(&path)
            {
                out.push(CandidateFile {
                    kind: CandidateKind::Claude {
                        api_profile,
                        parent_id: None,
                    },
                    path,
                    mtime_sec: ms,
                    mtime_nsec: mn,
                    file_size: sz,
                });
            } else if ft.is_dir() {
                let parent_session = item.file_name().to_string_lossy().into_owned();
                let subagents = path.join("subagents");
                if let Ok(subs) = fs::read_dir(subagents) {
                    for sub in subs.flatten() {
                        let spath = sub.path();
                        if spath.extension().and_then(|e| e.to_str()) == Some("jsonl")
                            && let Some((ms, mn, sz)) = stat_regular(&spath)
                        {
                            out.push(CandidateFile {
                                kind: CandidateKind::Claude {
                                    api_profile,
                                    parent_id: Some(parent_session.clone()),
                                },
                                path: spath,
                                mtime_sec: ms,
                                mtime_nsec: mn,
                                file_size: sz,
                            });
                        }
                    }
                }
            }
        }
    }
}

fn collect_oxa_files(oxa_root: &Path, out: &mut Vec<CandidateFile>) {
    let Ok(route_dirs) = fs::read_dir(oxa_root) else {
        return;
    };
    for rdir in route_dirs.flatten() {
        if !rdir.file_type().is_ok_and(|t| t.is_dir()) {
            continue;
        }
        let Ok(files) = fs::read_dir(rdir.path()) else {
            continue;
        };
        for file in files.flatten() {
            let path = file.path();
            if path.extension().and_then(|e| e.to_str()) == Some("json")
                && let Some((ms, mn, sz)) = stat_regular(&path)
            {
                out.push(CandidateFile {
                    kind: CandidateKind::Oxa,
                    path,
                    mtime_sec: ms,
                    mtime_nsec: mn,
                    file_size: sz,
                });
            }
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
    let Ok(bytes) = fs::read(desktop_dir.join("antigravity-sessions.json")) else {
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
    let Ok(bytes) = fs::read(desktop_dir.join("titles")) else {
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

/// Read bounded head + tail lines of a large `.jsonl` without loading multi-MB files into memory.
fn read_bounded_jsonl_lines(path: &Path, total_size: u64) -> io::Result<Vec<String>> {
    let mut file = open_nonblocking_regular(path)?;
    let mut lines = Vec::new();
    if total_size <= MAX_HEAD_READ_BYTES + MAX_TAIL_READ_BYTES {
        let mut buf = String::new();
        (&mut file)
            .take(MAX_HEAD_READ_BYTES + MAX_TAIL_READ_BYTES)
            .read_to_string(&mut buf)?;
        for line in buf.lines() {
            if !line.trim().is_empty() {
                lines.push(line.to_owned());
            }
        }
        return Ok(lines);
    }

    // Read head chunk
    {
        let mut head_reader = BufReader::new((&mut file).take(MAX_HEAD_READ_BYTES));
        let mut line = String::new();
        loop {
            line.clear();
            let n = head_reader.read_line(&mut line)?;
            if n == 0 {
                break;
            }
            if line.ends_with('\n') && !line.trim().is_empty() {
                lines.push(line.trim_end().to_owned());
            }
        }
    }

    // Seek to tail chunk and skip partial first line
    let tail_start = total_size.saturating_sub(MAX_TAIL_READ_BYTES);
    file.seek(SeekFrom::Start(tail_start))?;
    let mut tail_reader = BufReader::new(file.take(MAX_TAIL_READ_BYTES));
    let mut discard = Vec::new();
    let _ = tail_reader.read_until(b'\n', &mut discard)?;
    let mut line = String::new();
    loop {
        line.clear();
        let n = tail_reader.read_line(&mut line)?;
        if n == 0 {
            break;
        }
        if !line.trim().is_empty() {
            lines.push(line.trim_end().to_owned());
        }
    }
    Ok(lines)
}

fn parse_candidate(
    candidate: &CandidateFile,
    agy_catalog: &HashMap<String, AgyCatalogMeta>,
) -> Option<IndexedDoc> {
    match &candidate.kind {
        CandidateKind::Codex { api_profile } => parse_codex_jsonl(candidate, *api_profile),
        CandidateKind::Claude {
            api_profile,
            parent_id,
        } => parse_claude_jsonl(candidate, *api_profile, parent_id.clone()),
        CandidateKind::Antigravity { session_id } => {
            parse_antigravity_jsonl(candidate, session_id, agy_catalog.get(session_id))
        }
        CandidateKind::Oxa => parse_oxa_json(candidate),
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
    buf.push_str(&cap_utf8(trimmed, remain));
}

fn extract_json_strings(val: &Value, buf: &mut String) {
    if buf.len() >= MAX_TEXT_PER_DOC {
        return;
    }
    match val {
        Value::String(s) => append_clean_text(buf, s),
        Value::Array(arr) => {
            for item in arr {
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
                if let Some(v) = map.get(key) {
                    extract_json_strings(v, buf);
                }
            }
        }
        _ => {}
    }
}

fn parse_codex_jsonl(candidate: &CandidateFile, api_profile: bool) -> Option<IndexedDoc> {
    let lines = read_bounded_jsonl_lines(&candidate.path, candidate.file_size).ok()?;
    let mut thread_id: Option<String> = None;
    let mut cwd: Option<PathBuf> = None;
    let mut model: Option<String> = None;
    let mut parent_id: Option<String> = None;
    let mut title: Option<String> = None;
    let mut text = String::new();

    for line in &lines {
        let Ok(row) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let payload = row.get("payload").unwrap_or(&row);
        if row["type"] == "session_meta" || payload.get("cwd").is_some() && thread_id.is_none() {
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
            if let Some(m) = payload["model"].as_str().filter(|s| !s.is_empty()) {
                model = Some(m.to_owned());
            }
            if let Some(p) = payload["parent_thread_id"]
                .as_str()
                .or_else(|| payload["parentThreadId"].as_str())
                .filter(|s| !s.is_empty())
            {
                parent_id = Some(p.to_owned());
            }
            if let Some(name) = payload["name"].as_str().filter(|s| !s.trim().is_empty()) {
                title = Some(name.trim().to_owned());
            }
        }
        if title.is_none() && (payload["role"] == "user" || row["type"] == "user_message") {
            let mut first = String::new();
            extract_json_strings(payload, &mut first);
            if let Some(line1) = first.lines().map(str::trim).find(|l| !l.is_empty()) {
                title = Some(line1.chars().take(120).collect());
            }
        }
        extract_json_strings(payload, &mut text);
    }

    let project = cwd?.canonicalize().ok().or_else(|| {
        lines
            .first()
            .and_then(|l| serde_json::from_str::<Value>(l).ok())
            .and_then(|v| {
                v["payload"]["cwd"]
                    .as_str()
                    .or_else(|| v["cwd"].as_str())
                    .map(PathBuf::from)
            })
    })?;
    let id = thread_id.or_else(|| {
        candidate
            .path
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
    })?;
    let route = if api_profile {
        Route {
            runtime: Runtime::Codex,
            billing: Billing::Api(model.unwrap_or_else(|| "api".into())),
        }
    } else {
        Route::CODEX_SUBSCRIPTION
    };
    Some(IndexedDoc {
        source_key: candidate.key(),
        source_path: Some(candidate.path.clone()),
        mtime_sec: candidate.mtime_sec,
        mtime_nsec: candidate.mtime_nsec,
        file_size: candidate.file_size,
        project,
        route,
        thread_id: id,
        parent_thread_id: parent_id,
        title: title.unwrap_or_else(|| "Untitled thread".into()),
        updated_at: candidate.mtime_sec,
        text,
    })
}

fn parse_claude_jsonl(
    candidate: &CandidateFile,
    api_profile: bool,
    subagent_parent: Option<String>,
) -> Option<IndexedDoc> {
    let lines = read_bounded_jsonl_lines(&candidate.path, candidate.file_size).ok()?;
    let stem = candidate.path.file_stem()?.to_string_lossy().into_owned();
    let mut session_id = stem.clone();
    let mut cwd: Option<PathBuf> = None;
    let mut model: Option<String> = None;
    let mut title: Option<String> = None;
    let mut first_user: Option<String> = None;
    let mut text = String::new();

    for line in &lines {
        let Ok(row) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if subagent_parent.is_none()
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
        if model.is_none()
            && let Some(m) = row["message"]["model"].as_str().filter(|s| !s.is_empty())
        {
            model = Some(m.to_owned());
        }
        let rtype = row["type"].as_str().unwrap_or_default();
        if matches!(rtype, "user" | "assistant") {
            let content = &row["message"]["content"];
            let mut msg_buf = String::new();
            extract_json_strings(content, &mut msg_buf);
            if rtype == "user"
                && row["isMeta"] != true
                && first_user.is_none()
                && let Some(l1) = msg_buf.lines().map(str::trim).find(|l| !l.is_empty())
            {
                first_user = Some(l1.chars().take(120).collect());
            }
            append_clean_text(&mut text, &msg_buf);
        }
    }

    let raw_cwd = cwd?;
    let project = raw_cwd.canonicalize().unwrap_or(raw_cwd);
    let route = if api_profile {
        Route {
            runtime: Runtime::Claude,
            billing: Billing::Api(model.unwrap_or_else(|| "api".into())),
        }
    } else {
        Runtime::Claude.route(None)
    };
    let scope_tag = if api_profile { "api" } else { "subscription" };
    let thread_id = if session_id.starts_with("claude:") {
        session_id
    } else {
        format!("claude:{scope_tag}:{session_id}")
    };
    let parent_thread_id = subagent_parent.map(|p| {
        if p.starts_with("claude:") {
            p
        } else {
            format!("claude:{scope_tag}:{p}")
        }
    });
    Some(IndexedDoc {
        source_key: candidate.key(),
        source_path: Some(candidate.path.clone()),
        mtime_sec: candidate.mtime_sec,
        mtime_nsec: candidate.mtime_nsec,
        file_size: candidate.file_size,
        project,
        route,
        thread_id,
        parent_thread_id,
        title: title
            .or(first_user)
            .unwrap_or_else(|| "Untitled thread".into()),
        updated_at: candidate.mtime_sec,
        text,
    })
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
            && let Some(l1) = chunk.lines().map(str::trim).find(|l| !l.is_empty())
        {
            first_user = Some(l1.chars().take(120).collect());
        }
        append_clean_text(&mut text, &chunk);
    }

    let project = inferred_cwd?;
    let title = catalog_meta
        .and_then(|m| m.title.clone())
        .or(first_user)
        .unwrap_or_else(|| "Untitled thread".into());
    Some(IndexedDoc {
        source_key: candidate.key(),
        source_path: Some(candidate.path.clone()),
        mtime_sec: candidate.mtime_sec,
        mtime_nsec: candidate.mtime_nsec,
        file_size: candidate.file_size,
        project,
        route: Runtime::Antigravity.route(None),
        thread_id: session_id.to_owned(),
        parent_thread_id: catalog_meta.and_then(|m| m.parent_id.clone()),
        title,
        updated_at: candidate.mtime_sec,
        text,
    })
}

fn parse_oxa_json(candidate: &CandidateFile) -> Option<IndexedDoc> {
    let mut file = open_nonblocking_regular(&candidate.path).ok()?;
    let mut raw = Vec::new();
    (&mut file)
        .take(MAX_HEAD_READ_BYTES + MAX_TAIL_READ_BYTES)
        .read_to_end(&mut raw)
        .ok()?;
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
    let raw_cwd = doc["cwd"]
        .as_str()
        .or_else(|| doc["project"].as_str())
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())?;
    let project = raw_cwd.canonicalize().unwrap_or(raw_cwd);
    let alias = doc["alias"]
        .as_str()
        .or_else(|| doc["model"].as_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("api")
        .to_owned();
    let mut title = doc["title"]
        .as_str()
        .or_else(|| doc["name"].as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    let mut text = String::new();
    for msg in doc["messages"].as_array().into_iter().flatten() {
        let mut chunk = String::new();
        extract_json_strings(&msg["content"], &mut chunk);
        if title.is_none()
            && msg["role"] == "user"
            && let Some(l1) = chunk.lines().map(str::trim).find(|l| !l.is_empty())
        {
            title = Some(l1.chars().take(120).collect());
        }
        append_clean_text(&mut text, &chunk);
    }

    Some(IndexedDoc {
        source_key: candidate.key(),
        source_path: Some(candidate.path.clone()),
        mtime_sec: candidate.mtime_sec,
        mtime_nsec: candidate.mtime_nsec,
        file_size: candidate.file_size,
        project,
        route: Runtime::Oxa.route(Some(alias)),
        thread_id: id,
        parent_thread_id: doc["parent"].as_str().map(str::to_owned),
        title: title.unwrap_or_else(|| "Untitled thread".into()),
        updated_at: candidate.mtime_sec,
        text,
    })
}

fn cap_utf8(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_owned();
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_owned()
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

fn tokenize_with_compounds(text: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let lower = text.to_lowercase();
    for compound in lower.split(|c: char| !(c.is_alphanumeric() || c == '_' || c == '-')) {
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

fn query_terms(query: &str) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    let lower = query.to_lowercase();
    for word in lower.split(|c: char| !(c.is_alphanumeric() || c == '_' || c == '-' || c == '/')) {
        let trimmed = word.trim_matches(['_', '-', '/']);
        if trimmed.len() >= 2 && seen.insert(trimmed.to_owned()) {
            out.push(trimmed.to_owned());
        }
    }
    out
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
        let n = self.docs.len() as f64;
        let k1 = 1.2_f64;
        let b = 0.75_f64;

        let mut scores: HashMap<u32, f64> = HashMap::new();
        let mut matched_terms_count: HashMap<u32, usize> = HashMap::new();

        for term in &terms {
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
                *matched_terms_count.entry(doc_id).or_insert(0) += 1;
            }
        }

        // Exact phrase bonus
        let lower_phrase = raw_query.trim().to_lowercase();
        if lower_phrase.len() >= 3 && terms.len() > 1 {
            for (&doc_id, score) in &mut scores {
                let doc = &self.docs[doc_id as usize];
                if contains_case_insensitive(&doc.title, &lower_phrase) {
                    *score += 2.5;
                } else if contains_case_insensitive(&doc.text, &lower_phrase) {
                    *score += 1.25;
                }
            }
        }

        // Multi-term coverage boost so documents matching ALL query words rank first.
        for (&doc_id, score) in &mut scores {
            let covered = matched_terms_count.get(&doc_id).copied().unwrap_or(0);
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
                    build_highlighted_snippet(&doc.text, &doc.title, &terms);
                TranscriptSearchHit {
                    scope: Scope {
                        project: doc.project.clone(),
                        route: doc.route.clone(),
                    },
                    thread_id: doc.thread_id.clone(),
                    parent_thread_id: doc.parent_thread_id.clone(),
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

    // Locate the first matching character offset in `source`
    let lower_source = source.to_lowercase();
    let mut best_char_pos = 0usize;
    for term in terms {
        if let Some(byte_idx) = lower_source.find(term.as_str()) {
            let char_pos = lower_source[..byte_idx].chars().count();
            best_char_pos = char_pos;
            break;
        }
    }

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

    let highlights = compute_utf8_highlights(&snippet, terms);
    (snippet, highlights)
}

fn compute_utf8_highlights(snippet: &str, terms: &[String]) -> Vec<TranscriptHighlightSpan> {
    if snippet.is_empty() || terms.is_empty() {
        return Vec::new();
    }
    // Map lowercase char index -> byte range in original `snippet` so Unicode case folding
    // never produces invalid byte boundaries!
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

    #[test]
    fn indexes_native_transcripts_incrementally_rebuilds_on_corruption_and_prevents_cross_project_leaks()
     {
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
        let rollout_a = codex_sessions.join("rollout-a.jsonl");
        fs::write(
            &rollout_a,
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

        // 3. Seed an Oxa transcript in proj_a
        let oxa_dir = state_dir.join("oxa/abc");
        fs::create_dir_all(&oxa_dir).unwrap();
        fs::write(
            oxa_dir.join("oxa-t1.json"),
            serde_json::to_string(&json!({
                "id": "oxa-t1",
                "cwd": proj_a,
                "alias": "fast-coder",
                "title": "BM25 trigram search",
                "messages": [
                    {"role": "user", "content": "Build pure-Rust trigram_inverted_postings index"}
                ]
            }))
            .unwrap(),
        )
        .unwrap();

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
        let hits = search(
            &sources,
            &[],
            &q,
            Some(std::slice::from_ref(&proj_a)),
            &[proj_a.clone(), proj_b.clone()],
        );
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].thread_id, "codex-t1");
        assert_eq!(hits[0].scope.project, proj_a);
        assert!(!hits[0].highlights.is_empty());
        for span in &hits[0].highlights {
            assert!(hits[0].snippet.is_char_boundary(span.start));
            assert!(hits[0].snippet.is_char_boundary(span.end));
            assert_eq!(
                hits[0].snippet[span.start..span.end].to_lowercase(),
                "cleanup_gua"
            );
        }

        // Verify cache file was created strictly inside cache_dir, not state_dir!
        assert!(cache_dir.join(INDEX_FILE).is_file());
        assert!(!state_dir.join(INDEX_FILE).exists());

        // Corrupt the cache file -> search transparently rebuilds without error!
        fs::write(cache_dir.join(INDEX_FILE), b"{corrupt-json!!!").unwrap();
        let oxa_q = TranscriptSearchQuery {
            query: "inverted_postings".into(),
            project: Some(proj_a.clone()),
            scope: None,
            include_all_projects: false,
            limit: Some(10),
        };
        let oxa_hits = search(
            &sources,
            &[],
            &oxa_q,
            Some(std::slice::from_ref(&proj_a)),
            &[proj_a.clone(), proj_b.clone()],
        );
        assert_eq!(oxa_hits.len(), 1);
        assert_eq!(oxa_hits[0].thread_id, "oxa-t1");
        assert_eq!(oxa_hits[0].scope.route.runtime, Runtime::Oxa);
    }
}
