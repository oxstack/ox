//! Repository `codeox.toml` `[actions.<name>]` and SHA-256-approved `[worktrees]` hooks.
//!
//! Persists per-repository `(repo, kind, sha256)` hook approvals in a rollback-safe sidecar
//! (`approved-hooks-v1.json`) and durable worktree operation receipts in `worktree-ops-v1.json`,
//! while honoring `[host] trust_repo_worktree_hooks` / `OX_TRUST_REPO_WORKTREE_HOOKS=1`
//! and configurable hook/action timeouts (`timeout_seconds`, `[host] hook_timeout_seconds`,
//! `OX_HOOK_TIMEOUT_SECONDS`).
use crate::subproc::{self, SubprocCommand, SubprocControl};
use ox_desk_core::{
    host_protocol::{
        HookApprovalPrompt, ProjectActionOutcome, ProjectCommand, RepoActionView, WorktreeHookView,
        WorktreeHooksView,
    },
    settings_protocol::worktree_hooks,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeSet, HashMap},
    ffi::{CString, OsStr, OsString},
    fs, io,
    os::{
        fd::{AsRawFd as _, FromRawFd as _, OwnedFd},
        unix::{ffi::OsStrExt as _, fs::MetadataExt as _},
    },
    path::{Component, Path, PathBuf},
    sync::{Arc, Condvar, Mutex},
    time::Duration,
};

pub(crate) const SIDECAR_FILE: &str = "approved-hooks-v1.json";
pub(crate) const WORKTREE_OPS_FILE: &str = "worktree-ops-v1.json";
const SIDECAR_VERSION: u32 = 1;
pub(crate) const DEFAULT_HOOK_TIMEOUT_SECS: u64 = 60;
pub(crate) const ENV_HOOK_TIMEOUT_SECONDS: &str = "OX_HOOK_TIMEOUT_SECONDS";
pub(crate) const HOST_HOOK_TIMEOUT_KEY: &str = "hook_timeout_seconds";
const HOOK_STREAM_CAP: usize = 32 * 1024;
const MAX_HASHED_SCRIPT_BYTES: u64 = 4 * 1024 * 1024;
const MAX_SCRIPT_EXCERPT_CHARS: usize = 1200;
const MAX_WORKTREE_OP_RECEIPTS: usize = 256;

/// Whether the host operator enabled `[host] trust_repo_worktree_hooks = true`
/// in `$CODEX_HOME/codeox.toml` or `OX_TRUST_REPO_WORKTREE_HOOKS=1`.
pub(crate) fn trust_repo_worktree_hooks(codex_home: Option<&Path>) -> bool {
    worktree_hooks::environment_enabled() || configured_in_host_toml(codex_home)
}

fn configured_in_host_toml(codex_home: Option<&Path>) -> bool {
    let Some(dir) = codex_home else {
        return false;
    };
    let Ok(Some(doc)) = crate::worker_placement::read_document(&dir.join("codeox.toml")) else {
        return false;
    };
    doc.get("host")
        .and_then(|host| host.get(worktree_hooks::KEY))
        .and_then(toml_edit::Item::as_bool)
        .unwrap_or(false)
}

fn host_configured_timeout_secs(codex_home: Option<&Path>) -> Option<u64> {
    let dir = codex_home?;
    let doc = crate::worker_placement::read_document(&dir.join("codeox.toml"))
        .ok()
        .flatten()?;
    let raw = doc
        .get("host")
        .and_then(|host| host.get(HOST_HOOK_TIMEOUT_KEY))
        .and_then(toml_edit::Item::as_integer)?;
    u64::try_from(raw).ok()
}

fn env_timeout_secs() -> Option<u64> {
    std::env::var(ENV_HOOK_TIMEOUT_SECONDS)
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
}

/// Resolve the effective subprocess timeout (`None` = unlimited when `0` is configured).
/// Precedence:
/// 1. `OX_HOOK_TIMEOUT_SECONDS` host environment variable override,
/// 2. Per-action / per-worktree `timeout_seconds` in the repository's `codeox.toml`,
/// 3. `[host] hook_timeout_seconds` in `$CODEX_HOME/codeox.toml`,
/// 4. `DEFAULT_HOOK_TIMEOUT_SECS` (60s).
pub(crate) fn resolve_hook_timeout(
    repo_configured_secs: Option<u64>,
    codex_home: Option<&Path>,
) -> Option<Duration> {
    let secs = env_timeout_secs()
        .or(repo_configured_secs)
        .or_else(|| host_configured_timeout_secs(codex_home))
        .unwrap_or(DEFAULT_HOOK_TIMEOUT_SECS);
    if secs == 0 {
        None
    } else {
        Some(Duration::from_secs(secs))
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct ApprovedSidecar {
    #[serde(default = "default_version")]
    version: u32,
    #[serde(default)]
    approvals: Vec<Value>,
    #[serde(flatten)]
    extra: Map<String, Value>,
}

fn default_version() -> u32 {
    SIDECAR_VERSION
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct ApprovedRecord {
    repo: PathBuf,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    kind: String,
    sha256: String,
    #[serde(default)]
    approved_at: i64,
    #[serde(flatten)]
    extra: Map<String, Value>,
}

impl ApprovedRecord {
    fn matches(&self, canonical_repo: &Path, kind: &str, sha256: &str) -> bool {
        self.repo == canonical_repo
            && self.sha256 == sha256
            && (self.kind == kind || self.kind.is_empty())
    }
}

fn load_approved_records(state_dir: &Path, canonical_repo: &Path) -> Vec<ApprovedRecord> {
    let path = state_dir.join(SIDECAR_FILE);
    let Ok(bytes) = fs::read(&path) else {
        return Vec::new();
    };
    let Ok(sidecar) = serde_json::from_slice::<ApprovedSidecar>(&bytes) else {
        return Vec::new();
    };
    sidecar
        .approvals
        .into_iter()
        .filter_map(|v| serde_json::from_value::<ApprovedRecord>(v).ok())
        .filter(|rec| rec.repo == canonical_repo)
        .collect()
}

fn is_digest_approved(
    records: &[ApprovedRecord],
    canonical_repo: &Path,
    kind: &str,
    sha256: &str,
) -> bool {
    records
        .iter()
        .any(|rec| rec.matches(canonical_repo, kind, sha256))
}

/// Persist `(canonical_repo, kind, sha256)` approvals, preserving unknown fields,
/// future versions, and unrecognized entries while refusing to overwrite corrupt files.
pub(crate) fn record_approvals_with_kinds(
    state_dir: &Path,
    canonical_repo: &Path,
    kind_digests: &[(String, String)],
    now_unix: i64,
) -> io::Result<Vec<String>> {
    let mut normalized: Vec<(String, String)> = Vec::new();
    for (kind, raw_digest) in kind_digests {
        let d = raw_digest.trim().to_ascii_lowercase();
        if d.len() == 64 && d.bytes().all(|b| b.is_ascii_hexdigit()) {
            let entry = (kind.trim().to_owned(), d);
            if !normalized.contains(&entry) {
                normalized.push(entry);
            }
        }
    }
    if normalized.is_empty() {
        return Ok(Vec::new());
    }
    fs::create_dir_all(state_dir)?;
    let path = state_dir.join(SIDECAR_FILE);
    let lock = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path.with_extension("lock"))?;
    lock.lock()?;

    let mut sidecar: ApprovedSidecar = match fs::read(&path) {
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(|e| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("Refusing to overwrite unreadable {}: {e}", path.display()),
            )
        })?,
        Err(e) if e.kind() == io::ErrorKind::NotFound => ApprovedSidecar {
            version: SIDECAR_VERSION,
            approvals: Vec::new(),
            extra: Map::new(),
        },
        Err(e) => return Err(e),
    };
    sidecar.version = sidecar.version.max(SIDECAR_VERSION);

    let mut parsed_records: Vec<ApprovedRecord> = Vec::new();
    let mut preserved: Vec<Value> = Vec::new();
    for raw in sidecar.approvals.drain(..) {
        match serde_json::from_value::<ApprovedRecord>(raw.clone()) {
            Ok(rec) => parsed_records.push(rec),
            Err(_) => preserved.push(raw),
        }
    }

    let mut recorded = Vec::new();
    for (kind, digest) in normalized {
        if let Some(existing_legacy) = parsed_records.iter_mut().find(|r| {
            r.repo == canonical_repo && r.sha256 == digest && (r.kind == kind || r.kind.is_empty())
        }) {
            if existing_legacy.kind.is_empty() && !kind.is_empty() {
                existing_legacy.kind.clone_from(&kind);
            }
        } else {
            parsed_records.push(ApprovedRecord {
                repo: canonical_repo.to_path_buf(),
                kind,
                sha256: digest.clone(),
                approved_at: now_unix,
                extra: Map::new(),
            });
        }
        if !recorded.contains(&digest) {
            recorded.push(digest);
        }
    }

    for rec in parsed_records {
        sidecar
            .approvals
            .push(serde_json::to_value(rec).map_err(io::Error::other)?);
    }
    sidecar.approvals.extend(preserved);
    ox_desk_core::state_file::write_json(&path, &sidecar)?;
    Ok(recorded)
}

/// Match requested SHA-256 digests against the repository's actual declared hooks/actions
/// so approvals are always strictly bound to `(canonical_repo, kind, sha256)`.
pub(crate) fn approve_declared_repo_digests(
    checkout: &Path,
    state_dir: &Path,
    requested_digests: &[String],
    now_unix: i64,
) -> Result<Vec<String>, String> {
    let (canonical_repo, _) = resolve_repo_roots(checkout)?;
    let mut declared: Vec<(String, String)> = Vec::new();
    if let Ok(Some(wt)) = parse_worktree_config(checkout) {
        for h in wt.setup_hooks.iter().chain(wt.cleanup_hooks.iter()) {
            declared.push((h.kind.to_owned(), h.sha256.clone()));
        }
    }
    if let Ok(Some(act)) = parse_actions_config(checkout) {
        for a in &act.actions {
            declared.push((format!("action:{}", a.name), a.sha256.clone()));
        }
    }
    let mut matched = Vec::new();
    for req in requested_digests {
        let norm = req.trim().to_ascii_lowercase();
        for (kind, sha) in &declared {
            if sha == &norm {
                matched.push((kind.clone(), sha.clone()));
            }
        }
    }
    if matched.is_empty() {
        return Err(
            "None of the requested SHA-256 digests match a current hook or action in codeox.toml."
                .into(),
        );
    }
    record_approvals_with_kinds(state_dir, &canonical_repo, &matched, now_unix)
        .map_err(|e| e.to_string())
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct WorktreeOpsSidecar {
    #[serde(default = "default_version")]
    version: u32,
    #[serde(default)]
    receipts: Vec<Value>,
    #[serde(flatten)]
    extra: Map<String, Value>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub(crate) enum WorktreeOpOutcome {
    InFlight {
        #[serde(default, skip_serializing_if = "String::is_empty")]
        kind: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target: Option<PathBuf>,
    },
    Created {
        path: PathBuf,
        branch: String,
        base: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        hook_error: Option<String>,
    },
    Removed {
        path: PathBuf,
    },
    Failed {
        message: String,
    },
}

impl WorktreeOpOutcome {
    pub(crate) fn is_in_flight(&self) -> bool {
        matches!(self, Self::InFlight { .. })
    }
}

const KNOWN_WORKTREE_RECEIPT_KEYS: &[&str] = &[
    "project",
    "operation_id",
    "finished_at",
    "outcome",
    "kind",
    "target",
    "path",
    "branch",
    "base",
    "hook_error",
    "message",
];

#[derive(Clone, Debug)]
struct WorktreeOpRecord {
    project: PathBuf,
    operation_id: String,
    finished_at: i64,
    outcome: WorktreeOpOutcome,
    extra: Map<String, Value>,
}

impl WorktreeOpRecord {
    fn matches_key_in_value(val: &Value, canonical_project: &Path, operation_id: &str) -> bool {
        let Some(obj) = val.as_object() else {
            return false;
        };
        obj.get("project")
            .and_then(Value::as_str)
            .is_some_and(|p| Path::new(p) == canonical_project)
            && obj.get("operation_id").and_then(Value::as_str) == Some(operation_id)
    }

    fn from_value(val: &Value) -> Option<Self> {
        let obj = val.as_object()?;
        let project = PathBuf::from(obj.get("project")?.as_str()?);
        let operation_id = obj.get("operation_id")?.as_str()?.to_owned();
        let finished_at = obj.get("finished_at").and_then(Value::as_i64).unwrap_or(0);
        let outcome: WorktreeOpOutcome = serde_json::from_value(val.clone()).ok()?;
        let mut extra = Map::new();
        for (k, v) in obj {
            if !KNOWN_WORKTREE_RECEIPT_KEYS.contains(&k.as_str()) {
                extra.insert(k.clone(), v.clone());
            }
        }
        Some(Self {
            project,
            operation_id,
            finished_at,
            outcome,
            extra,
        })
    }

    fn to_value(&self) -> io::Result<Value> {
        let mut obj = self.extra.clone();
        for &k in KNOWN_WORKTREE_RECEIPT_KEYS {
            obj.remove(k);
        }
        obj.insert(
            "project".into(),
            serde_json::to_value(&self.project).map_err(io::Error::other)?,
        );
        obj.insert(
            "operation_id".into(),
            Value::String(self.operation_id.clone()),
        );
        obj.insert("finished_at".into(), Value::Number(self.finished_at.into()));
        if let Value::Object(outcome_map) =
            serde_json::to_value(&self.outcome).map_err(io::Error::other)?
        {
            for (k, v) in outcome_map {
                obj.insert(k, v);
            }
        }
        Ok(Value::Object(obj))
    }
}

#[derive(Default)]
pub(crate) struct WorktreeOpCoordinator {
    in_flight: Mutex<HashMap<(PathBuf, String), Option<WorktreeOpOutcome>>>,
    wake: Condvar,
}

pub(crate) enum WorktreeOpTicket {
    Replay(WorktreeOpOutcome),
    Execute(WorktreeOpFlightGuard),
}

pub(crate) struct WorktreeOpFlightGuard {
    coordinator: Arc<WorktreeOpCoordinator>,
    key: Option<(PathBuf, String)>,
}

impl WorktreeOpFlightGuard {
    /// Persist a write-ahead `InFlight` receipt BEFORE executing any Git or hook side
    /// effects so a crash or disconnect mid-operation never permits an automatic retry
    /// with the same `operation_id` to create a duplicate suffix or re-run hooks.
    pub(crate) fn record_in_flight(
        &self,
        state_dir: &Path,
        kind: &str,
        target: Option<&Path>,
        now_unix: i64,
    ) -> io::Result<()> {
        let Some(key) = &self.key else {
            return Ok(());
        };
        persist_worktree_op_receipt(
            state_dir,
            &key.0,
            &key.1,
            WorktreeOpOutcome::InFlight {
                kind: kind.to_owned(),
                target: target.map(Path::to_path_buf),
            },
            now_unix,
        )
    }

    pub(crate) fn finish(
        mut self,
        state_dir: &Path,
        outcome: WorktreeOpOutcome,
        persist_receipt: bool,
        now_unix: i64,
    ) -> io::Result<()> {
        let mut persist_res = Ok(());
        if let Some(key) = self.key.take() {
            if persist_receipt {
                persist_res = persist_worktree_op_receipt(
                    state_dir,
                    &key.0,
                    &key.1,
                    outcome.clone(),
                    now_unix,
                );
                if let Err(ref err) = persist_res {
                    ox_host_service::errlog::record(&format!(
                        "failed to persist worktree operation receipt for {} ({}): {err}",
                        key.0.display(),
                        key.1
                    ));
                }
            }
            let mut guard = self
                .coordinator
                .in_flight
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            if persist_res.is_ok()
                && let Some(slot) = guard.get_mut(&key)
            {
                *slot = Some(outcome);
            }
            self.coordinator.wake.notify_all();
            guard.remove(&key);
        }
        persist_res
    }
}

impl Drop for WorktreeOpFlightGuard {
    fn drop(&mut self) {
        if let Some(key) = self.key.take() {
            let mut guard = self
                .coordinator
                .in_flight
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            guard.remove(&key);
            self.coordinator.wake.notify_all();
        }
    }
}

impl WorktreeOpCoordinator {
    pub(crate) fn acquire(
        self: &Arc<Self>,
        state_dir: &Path,
        canonical_project: &Path,
        operation_id: Option<&str>,
    ) -> io::Result<WorktreeOpTicket> {
        let Some(op_id) = operation_id.map(str::trim).filter(|s| !s.is_empty()) else {
            return Ok(WorktreeOpTicket::Execute(WorktreeOpFlightGuard {
                coordinator: self.clone(),
                key: None,
            }));
        };
        let key = (canonical_project.to_path_buf(), op_id.to_owned());
        let mut guard = self.in_flight.lock().unwrap_or_else(|p| p.into_inner());
        loop {
            if let Some(maybe_done) = guard.get(&key) {
                if let Some(done) = maybe_done.clone() {
                    return Ok(WorktreeOpTicket::Replay(done));
                }
                guard = self
                    .wake
                    .wait_timeout(guard, Duration::from_millis(100))
                    .unwrap_or_else(|p| p.into_inner())
                    .0;
                continue;
            }
            if let Some(existing) = read_worktree_op_receipt(state_dir, canonical_project, op_id)? {
                return Ok(WorktreeOpTicket::Replay(existing));
            }
            guard.insert(key.clone(), None);
            return Ok(WorktreeOpTicket::Execute(WorktreeOpFlightGuard {
                coordinator: self.clone(),
                key: Some(key),
            }));
        }
    }
}

fn read_worktree_op_receipt(
    state_dir: &Path,
    canonical_project: &Path,
    operation_id: &str,
) -> io::Result<Option<WorktreeOpOutcome>> {
    let path = state_dir.join(WORKTREE_OPS_FILE);
    let bytes = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let sidecar: WorktreeOpsSidecar = serde_json::from_slice(&bytes).map_err(|e| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("Refusing to ignore unreadable {}: {e}", path.display()),
        )
    })?;
    for raw in &sidecar.receipts {
        if let Some(rec) = WorktreeOpRecord::from_value(raw) {
            if rec.project == canonical_project && rec.operation_id == operation_id {
                return Ok(Some(rec.outcome));
            }
        } else if WorktreeOpRecord::matches_key_in_value(raw, canonical_project, operation_id) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "Worktree receipt for operation '{operation_id}' in {} uses an unrecognized format.",
                    path.display()
                ),
            ));
        }
    }
    Ok(None)
}

fn persist_worktree_op_receipt(
    state_dir: &Path,
    canonical_project: &Path,
    operation_id: &str,
    outcome: WorktreeOpOutcome,
    now_unix: i64,
) -> io::Result<()> {
    fs::create_dir_all(state_dir)?;
    let path = state_dir.join(WORKTREE_OPS_FILE);
    let lock = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path.with_extension("lock"))?;
    lock.lock()?;

    let mut sidecar: WorktreeOpsSidecar = match fs::read(&path) {
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(|e| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("Refusing to overwrite unreadable {}: {e}", path.display()),
            )
        })?,
        Err(e) if e.kind() == io::ErrorKind::NotFound => WorktreeOpsSidecar {
            version: SIDECAR_VERSION,
            receipts: Vec::new(),
            extra: Map::new(),
        },
        Err(e) => return Err(e),
    };
    sidecar.version = sidecar.version.max(SIDECAR_VERSION);
    let mut preserved_extra = Map::new();
    sidecar.receipts.retain(|raw| {
        if let Some(existing) = WorktreeOpRecord::from_value(raw)
            && existing.project == canonical_project
            && existing.operation_id == operation_id
        {
            preserved_extra = existing.extra;
            return false;
        }
        !WorktreeOpRecord::matches_key_in_value(raw, canonical_project, operation_id)
    });
    let rec = WorktreeOpRecord {
        project: canonical_project.to_path_buf(),
        operation_id: operation_id.to_owned(),
        finished_at: now_unix,
        outcome,
        extra: preserved_extra,
    };
    sidecar.receipts.push(rec.to_value()?);
    if sidecar.receipts.len() > MAX_WORKTREE_OP_RECEIPTS {
        let drop_n = sidecar.receipts.len() - MAX_WORKTREE_OP_RECEIPTS;
        sidecar.receipts.drain(..drop_n);
    }
    ox_desk_core::state_file::write_json(&path, &sidecar)
}

/// Merge `other/approved-hooks-v1.json` and `other/worktree-ops-v1.json` into `state/` during dual-engine takeover.
pub(crate) fn absorb_sidecar(state: &Path, other: &Path) -> io::Result<()> {
    absorb_approved_hooks(state, other)?;
    absorb_worktree_ops(state, other)
}

fn absorb_approved_hooks(state: &Path, other: &Path) -> io::Result<()> {
    let other_path = other.join(SIDECAR_FILE);
    let theirs: ApprovedSidecar = match fs::File::open(&other_path) {
        Ok(f) => serde_json::from_reader(io::BufReader::new(f))
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    if theirs.approvals.is_empty() && theirs.extra.is_empty() && theirs.version <= SIDECAR_VERSION {
        return Ok(());
    }
    let state_path = state.join(SIDECAR_FILE);
    let mut ours: ApprovedSidecar = match fs::File::open(&state_path) {
        Ok(f) => serde_json::from_reader(io::BufReader::new(f))
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?,
        Err(e) if e.kind() == io::ErrorKind::NotFound => ApprovedSidecar {
            version: SIDECAR_VERSION,
            approvals: Vec::new(),
            extra: Map::new(),
        },
        Err(e) => return Err(e),
    };
    ours.version = ours.version.max(theirs.version).max(SIDECAR_VERSION);
    for (k, v) in theirs.extra {
        ours.extra.entry(k).or_insert(v);
    }

    let mut records: Vec<ApprovedRecord> = Vec::new();
    let mut preserved: Vec<Value> = Vec::new();
    for raw in ours.approvals.drain(..) {
        match serde_json::from_value::<ApprovedRecord>(raw.clone()) {
            Ok(rec) => records.push(rec),
            Err(_) => preserved.push(raw),
        }
    }
    for raw in theirs.approvals {
        match serde_json::from_value::<ApprovedRecord>(raw.clone()) {
            Ok(rec) => {
                if !records.iter().any(|r| {
                    r.repo == rec.repo
                        && r.sha256 == rec.sha256
                        && (r.kind == rec.kind || (r.kind.is_empty() && rec.kind.is_empty()))
                }) {
                    records.push(rec);
                }
            }
            Err(_) => {
                if !preserved.contains(&raw) {
                    preserved.push(raw);
                }
            }
        }
    }
    for rec in records {
        ours.approvals
            .push(serde_json::to_value(rec).map_err(io::Error::other)?);
    }
    ours.approvals.extend(preserved);
    ox_desk_core::state_file::write_json(&state_path, &ours)
}

fn absorb_worktree_ops(state: &Path, other: &Path) -> io::Result<()> {
    let other_path = other.join(WORKTREE_OPS_FILE);
    let theirs: WorktreeOpsSidecar = match fs::File::open(&other_path) {
        Ok(f) => serde_json::from_reader(io::BufReader::new(f))
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    if theirs.receipts.is_empty() && theirs.extra.is_empty() && theirs.version <= SIDECAR_VERSION {
        return Ok(());
    }
    let state_path = state.join(WORKTREE_OPS_FILE);
    let mut ours: WorktreeOpsSidecar = match fs::File::open(&state_path) {
        Ok(f) => serde_json::from_reader(io::BufReader::new(f))
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?,
        Err(e) if e.kind() == io::ErrorKind::NotFound => WorktreeOpsSidecar {
            version: SIDECAR_VERSION,
            receipts: Vec::new(),
            extra: Map::new(),
        },
        Err(e) => return Err(e),
    };
    ours.version = ours.version.max(theirs.version).max(SIDECAR_VERSION);
    for (k, v) in theirs.extra {
        ours.extra.entry(k).or_insert(v);
    }
    let mut known_records: Vec<WorktreeOpRecord> = Vec::new();
    let mut preserved_unknown: Vec<Value> = Vec::new();
    for raw in ours.receipts.drain(..) {
        match WorktreeOpRecord::from_value(&raw) {
            Some(rec) => known_records.push(rec),
            None => preserved_unknown.push(raw),
        }
    }
    for raw in theirs.receipts {
        match WorktreeOpRecord::from_value(&raw) {
            Some(mut rec) => {
                if let Some(existing) = known_records
                    .iter_mut()
                    .find(|r| r.project == rec.project && r.operation_id == rec.operation_id)
                {
                    let replace = (!rec.outcome.is_in_flight() && existing.outcome.is_in_flight())
                        || (rec.outcome.is_in_flight() == existing.outcome.is_in_flight()
                            && rec.finished_at >= existing.finished_at);
                    if replace {
                        for (k, v) in &existing.extra {
                            rec.extra.entry(k.clone()).or_insert_with(|| v.clone());
                        }
                        *existing = rec;
                    } else {
                        for (k, v) in rec.extra {
                            existing.extra.entry(k).or_insert(v);
                        }
                    }
                } else {
                    known_records.push(rec);
                }
            }
            None => {
                if !preserved_unknown.contains(&raw) {
                    preserved_unknown.push(raw);
                }
            }
        }
    }
    for rec in known_records {
        ours.receipts.push(rec.to_value()?);
    }
    ours.receipts.extend(preserved_unknown);
    if ours.receipts.len() > MAX_WORKTREE_OP_RECEIPTS {
        let drop_n = ours.receipts.len() - MAX_WORKTREE_OP_RECEIPTS;
        ours.receipts.drain(..drop_n);
    }
    ox_desk_core::state_file::write_json(&state_path, &ours)
}

#[derive(Clone, Debug)]
pub(crate) struct ResolvedAction {
    pub name: String,
    pub label: String,
    pub command: ProjectCommand,
    pub cwd_rel: Option<String>,
    pub exec_cwd: PathBuf,
    pub expected_dir_id: (u64, u64),
    pub host: Option<String>,
    pub description: Option<String>,
    pub timeout_seconds: Option<u64>,
    pub sha256: String,
    pub script_excerpt: Option<String>,
}

#[derive(Clone, Debug)]
pub(crate) struct ResolvedHook {
    pub index: usize,
    pub kind: &'static str,
    pub label: String,
    pub command: ProjectCommand,
    pub timeout_seconds: Option<u64>,
    pub sha256: String,
    pub script_excerpt: Option<String>,
}

#[derive(Clone, Debug)]
pub(crate) struct ParsedWorktreeConfig {
    pub canonical_repo: PathBuf,
    pub timeout_seconds: Option<u64>,
    pub setup_hooks: Vec<ResolvedHook>,
    pub cleanup_hooks: Vec<ResolvedHook>,
}

#[derive(Clone, Debug)]
pub(crate) struct ParsedActionsConfig {
    pub canonical_repo: PathBuf,
    pub canonical_workspace: PathBuf,
    pub actions: Vec<ResolvedAction>,
}

#[cfg(test)]
#[derive(Clone, Debug)]
pub(crate) struct ParsedRepoConfig {
    pub actions: Vec<ResolvedAction>,
    pub worktree_timeout_seconds: Option<u64>,
    pub setup_hooks: Vec<ResolvedHook>,
    pub cleanup_hooks: Vec<ResolvedHook>,
}

pub(crate) fn resolve_repo_roots(checkout: &Path) -> Result<(PathBuf, PathBuf), String> {
    if !checkout.is_absolute() {
        return Err("Project folder must be an absolute path.".into());
    }
    let canonical_workspace = fs::canonicalize(checkout)
        .map_err(|_| format!("{} is not available on this host.", checkout.display()))?;
    let canonical_repo = ox_worktree::repo_root(&canonical_workspace)
        .ok()
        .and_then(|r| fs::canonicalize(r).ok())
        .unwrap_or_else(|| canonical_workspace.clone());
    Ok((canonical_repo, canonical_workspace))
}

fn open_dir_nofollow(
    parent_fd: Option<std::os::fd::RawFd>,
    component: &OsStr,
) -> io::Result<OwnedFd> {
    let bytes = component.as_bytes();
    if bytes.is_empty() || bytes.contains(&0) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid path component",
        ));
    }
    let c_path = CString::new(bytes)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "NUL byte in path"))?;
    let flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
    let raw = unsafe {
        match parent_fd {
            Some(dirfd) => libc::openat(dirfd, c_path.as_ptr(), flags),
            None => libc::open(c_path.as_ptr(), flags),
        }
    };
    if raw < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { OwnedFd::from_raw_fd(raw) })
}

fn fd_dev_ino(fd: std::os::fd::RawFd) -> io::Result<(u64, u64)> {
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    if unsafe { libc::fstat(fd, &mut st) } < 0 {
        return Err(io::Error::last_os_error());
    }
    if (st.st_mode & libc::S_IFMT) != libc::S_IFDIR {
        return Err(io::Error::other("not a directory"));
    }
    #[allow(clippy::useless_conversion)]
    Ok((
        u64::try_from(st.st_dev).unwrap_or(0),
        u64::try_from(st.st_ino).unwrap_or(0),
    ))
}

/// Walk `cwd_opt` component-by-component via `openat(O_NOFOLLOW | O_DIRECTORY)` starting
/// from `canonical_workspace`, rejecting symlinks, `..`, and any path escaping the workspace,
/// and returning both the resolved directory path and its `(st_dev, st_ino)` identity.
fn resolve_contained_cwd_nofollow(
    canonical_repo: &Path,
    canonical_workspace: &Path,
    cwd_opt: Option<&str>,
) -> Result<(PathBuf, (u64, u64)), String> {
    let root_fd = open_dir_nofollow(None, canonical_workspace.as_os_str()).map_err(|e| {
        format!(
            "Workspace {} is not an accessible real directory: {e}",
            canonical_workspace.display()
        )
    })?;
    let Some(raw) = cwd_opt
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != ".")
    else {
        let id = fd_dev_ino(root_fd.as_raw_fd())
            .map_err(|e| format!("Could not verify workspace directory: {e}"))?;
        return Ok((canonical_workspace.to_path_buf(), id));
    };
    let rel = Path::new(raw);
    if rel.is_absolute()
        || rel.components().any(|c| {
            matches!(
                c,
                Component::ParentDir | Component::RootDir | Component::Prefix(_)
            )
        })
    {
        return Err(format!(
            "Action cwd {raw:?} must be a relative path strictly contained inside the workspace."
        ));
    }

    let mut current_fd = root_fd;
    let mut built = canonical_workspace.to_path_buf();
    for comp in rel.components() {
        match comp {
            Component::CurDir => continue,
            Component::Normal(part) => {
                current_fd = open_dir_nofollow(Some(current_fd.as_raw_fd()), part).map_err(|e| {
                    format!(
                        "Action cwd {raw:?} cannot be opened safely inside {} (symlinks and missing directories are refused: {e}).",
                        canonical_workspace.display()
                    )
                })?;
                built.push(part);
            }
            _ => {
                return Err(format!(
                    "Action cwd {raw:?} must be a relative path strictly contained inside the workspace."
                ));
            }
        }
    }

    let dir_id = fd_dev_ino(current_fd.as_raw_fd())
        .map_err(|e| format!("Action cwd {raw:?} is not a directory: {e}"))?;
    let link_meta = fs::symlink_metadata(&built)
        .map_err(|_| format!("Action cwd {raw:?} could not be verified."))?;
    if !link_meta.is_dir() || (link_meta.dev(), link_meta.ino()) != dir_id {
        return Err(format!(
            "Action cwd {raw:?} changed or points through a symlink."
        ));
    }
    let resolved = fs::canonicalize(&built)
        .map_err(|_| format!("Action cwd {raw:?} cannot be resolved inside the workspace."))?;
    if resolved != built
        || (!ox_desk_core::projects::contains(canonical_workspace, &resolved)
            && !ox_desk_core::projects::contains(canonical_repo, &resolved))
    {
        return Err(format!(
            "Action cwd {raw:?} escapes the repository workspace."
        ));
    }
    Ok((resolved, dir_id))
}

fn parse_optional_timeout(
    tbl: &dyn toml_edit::TableLike,
    context: &str,
) -> Result<Option<u64>, String> {
    let Some(item) = tbl.get("timeout_seconds") else {
        return Ok(None);
    };
    let val = item.as_integer().ok_or_else(|| {
        format!("{context}.timeout_seconds must be a non-negative integer (0 = no limit).")
    })?;
    if val < 0 {
        return Err(format!(
            "{context}.timeout_seconds cannot be negative (use 0 for no time limit)."
        ));
    }
    Ok(Some(val as u64))
}

fn parse_command_value(val: &toml_edit::Value, context: &str) -> Result<ProjectCommand, String> {
    if let Some(s) = val.as_str() {
        let trimmed = s.trim();
        if trimmed.is_empty() {
            return Err(format!("{context} cannot be empty."));
        }
        return Ok(ProjectCommand::Single(trimmed.to_owned()));
    }
    if let Some(arr) = val.as_array() {
        let mut argv = Vec::with_capacity(arr.len());
        for elem in arr.iter() {
            let arg = elem
                .as_str()
                .ok_or_else(|| format!("{context} array elements must be strings."))?;
            argv.push(arg.to_owned());
        }
        if argv.is_empty() || argv[0].trim().is_empty() {
            return Err(format!("{context} argv cannot be empty."));
        }
        return Ok(ProjectCommand::Argv(argv));
    }
    Err(format!(
        "{context} must be a command string or an argv array of strings."
    ))
}

fn parse_command_item(item: &toml_edit::Item, context: &str) -> Result<ProjectCommand, String> {
    let val = item.as_value().ok_or_else(|| {
        format!("{context} must be a command string or an argv array of strings.")
    })?;
    parse_command_value(val, context)
}

fn parse_hook_list(
    item: Option<&toml_edit::Item>,
    kind: &'static str,
    title_prefix: &str,
    timeout_seconds: Option<u64>,
    canonical_repo: &Path,
    exec_cwd: &Path,
) -> Result<Vec<ResolvedHook>, String> {
    let Some(item) = item else {
        return Ok(Vec::new());
    };
    let arr = item
        .as_array()
        .ok_or_else(|| format!("[worktrees] {title_prefix} must be an array of commands."))?;
    let mut hooks = Vec::with_capacity(arr.len());
    for (index, elem) in arr.iter().enumerate() {
        let command = parse_command_value(elem, &format!("worktrees.{title_prefix}[{index}]"))?;
        let (sha256, script_excerpt) =
            compute_hook_digest(kind, canonical_repo, exec_cwd, &command);
        hooks.push(ResolvedHook {
            index,
            kind,
            label: format!("worktrees.{title_prefix}[{index}]"),
            command,
            timeout_seconds,
            sha256,
            script_excerpt,
        });
    }
    Ok(hooks)
}

/// Hash both the command definition AND the exact bytes of any workspace script files
/// referenced by the command, so modifying `./scripts/setup.sh` automatically changes
/// the SHA-256 and invalidates prior approvals.
pub(crate) fn compute_hook_digest(
    kind: &str,
    canonical_repo: &Path,
    exec_cwd: &Path,
    command: &ProjectCommand,
) -> (String, Option<String>) {
    let mut hasher = Sha256::new();
    hasher.update(b"ox-repo-hook-v1\0");
    hasher.update(kind.as_bytes());
    hasher.update([0]);
    if let Ok(rel_cwd) = exec_cwd.strip_prefix(canonical_repo) {
        hasher.update(rel_cwd.as_os_str().as_encoded_bytes());
    }
    hasher.update([0]);

    let tokens: Vec<String> = match command {
        ProjectCommand::Single(script) => {
            hasher.update(b"single\0");
            hasher.update(script.as_bytes());
            hasher.update([0]);
            extract_shell_candidate_paths(script)
        }
        ProjectCommand::Argv(argv) => {
            hasher.update(b"argv\0");
            hasher.update((argv.len() as u64).to_le_bytes());
            for arg in argv {
                hasher.update((arg.len() as u64).to_le_bytes());
                hasher.update(arg.as_bytes());
                hasher.update([0]);
            }
            argv.clone()
        }
    };

    let mut seen_files = BTreeSet::new();
    let mut first_excerpt: Option<String> = None;

    for token in tokens {
        let trimmed = token.trim_matches(['\'', '"', ';', '&', '|', '(', ')']);
        if trimmed.is_empty() || trimmed.starts_with('-') {
            continue;
        }
        for base in [exec_cwd, canonical_repo] {
            let candidate = base.join(trimmed);
            let Ok(canon) = fs::canonicalize(&candidate) else {
                continue;
            };
            if !ox_desk_core::projects::contains(canonical_repo, &canon) {
                continue;
            }
            if canon
                .components()
                .any(|c| c.as_os_str() == OsStr::new(".git"))
            {
                continue;
            }
            let Ok(meta) = fs::metadata(&canon) else {
                continue;
            };
            if !meta.is_file() || !seen_files.insert(canon.clone()) {
                continue;
            }
            let rel = canon
                .strip_prefix(canonical_repo)
                .unwrap_or(&canon)
                .as_os_str()
                .as_encoded_bytes();
            hasher.update(b"file\0");
            hasher.update((rel.len() as u64).to_le_bytes());
            hasher.update(rel);
            hasher.update([0]);
            if meta.len() <= MAX_HASHED_SCRIPT_BYTES
                && let Ok(bytes) = fs::read(&canon)
            {
                hasher.update((bytes.len() as u64).to_le_bytes());
                hasher.update(&bytes);
                if first_excerpt.is_none()
                    && let Ok(text) = std::str::from_utf8(&bytes)
                {
                    let display_rel = canon
                        .strip_prefix(canonical_repo)
                        .unwrap_or(&canon)
                        .display();
                    let snippet: String = text.chars().take(MAX_SCRIPT_EXCERPT_CHARS).collect();
                    let suffix = if text.chars().count() > MAX_SCRIPT_EXCERPT_CHARS {
                        "\n…"
                    } else {
                        ""
                    };
                    first_excerpt =
                        Some(format!("# {display_rel}\n{}{suffix}", snippet.trim_end()));
                }
            } else {
                // Unreadable or huge binary: bind digest to exact byte length so mutations still invalidate.
                hasher.update(b"oversize\0");
                hasher.update(meta.len().to_le_bytes());
            }
        }
    }

    (hex::encode(hasher.finalize()), first_excerpt)
}

fn extract_shell_candidate_paths(script: &str) -> Vec<String> {
    script
        .split(|c: char| c.is_whitespace() || matches!(c, ';' | '&' | '|' | '(' | ')' | '='))
        .map(|w| w.trim_matches(['\'', '"']))
        .filter(|w| !w.is_empty() && !w.starts_with('-'))
        .map(str::to_owned)
        .collect()
}

fn parse_actions_from_doc(
    doc: &toml_edit::Document<String>,
    canonical_repo: &Path,
    canonical_workspace: &Path,
) -> Result<Vec<ResolvedAction>, String> {
    let mut actions = Vec::new();
    let Some(actions_item) = doc.get("actions") else {
        return Ok(actions);
    };
    let table = actions_item
        .as_table_like()
        .ok_or("[actions] in codeox.toml must be a table.")?;
    for (name, entry) in table.iter() {
        let trimmed_name = name.trim();
        if trimmed_name.is_empty()
            || trimmed_name.len() > 64
            || trimmed_name.chars().any(char::is_control)
        {
            return Err(format!(
                "Action name {name:?} must be 1 to 64 printable characters."
            ));
        }
        let tbl = entry
            .as_table_like()
            .ok_or_else(|| format!("[actions.{name}] must be a table."))?;
        let cmd_item = tbl
            .get("command")
            .ok_or_else(|| format!("[actions.{name}] requires a `command` field."))?;
        let command = parse_command_item(cmd_item, &format!("actions.{name}.command"))?;
        let label = match tbl.get("label") {
            Some(v) => {
                let s = v
                    .as_str()
                    .ok_or_else(|| format!("actions.{name}.label must be a string."))?
                    .trim();
                if s.is_empty() || s.len() > 96 || s.chars().any(char::is_control) {
                    return Err(format!(
                        "actions.{name}.label must be 1 to 96 printable characters."
                    ));
                }
                s.to_owned()
            }
            None => trimmed_name.to_owned(),
        };
        let cwd_rel = match tbl.get("cwd") {
            Some(v) => {
                let s = v
                    .as_str()
                    .ok_or_else(|| format!("actions.{name}.cwd must be a string."))?
                    .trim();
                (!s.is_empty()).then(|| s.to_owned())
            }
            None => None,
        };
        let (exec_cwd, expected_dir_id) = resolve_contained_cwd_nofollow(
            canonical_repo,
            canonical_workspace,
            cwd_rel.as_deref(),
        )?;
        let host = match tbl.get("host") {
            Some(v) => {
                let s = v
                    .as_str()
                    .ok_or_else(|| format!("actions.{name}.host must be a string."))?
                    .trim();
                if s.is_empty() || s.len() > 128 || s.chars().any(char::is_control) {
                    return Err(format!(
                        "actions.{name}.host must be 1 to 128 printable characters."
                    ));
                }
                Some(s.to_owned())
            }
            None => None,
        };
        let description = match tbl.get("description") {
            Some(v) => {
                let s = v
                    .as_str()
                    .ok_or_else(|| format!("actions.{name}.description must be a string."))?
                    .trim();
                (!s.is_empty()).then(|| s.chars().take(512).collect())
            }
            None => None,
        };
        let timeout_seconds = parse_optional_timeout(tbl, &format!("actions.{name}"))?;
        let kind = format!("action:{trimmed_name}");
        let (sha256, script_excerpt) =
            compute_hook_digest(&kind, canonical_repo, &exec_cwd, &command);
        actions.push(ResolvedAction {
            name: trimmed_name.to_owned(),
            label,
            command,
            cwd_rel,
            exec_cwd,
            expected_dir_id,
            host,
            description,
            timeout_seconds,
            sha256,
            script_excerpt,
        });
    }
    Ok(actions)
}

type ParsedWorktreeHooks = (Option<u64>, Vec<ResolvedHook>, Vec<ResolvedHook>);

fn parse_worktrees_from_doc(
    doc: &toml_edit::Document<String>,
    canonical_repo: &Path,
) -> Result<ParsedWorktreeHooks, String> {
    let Some(wt_item) = doc.get("worktrees") else {
        return Ok((None, Vec::new(), Vec::new()));
    };
    let tbl = wt_item
        .as_table_like()
        .ok_or("[worktrees] in codeox.toml must be a table.")?;
    let timeout_seconds = parse_optional_timeout(tbl, "worktrees")?;
    let setup = parse_hook_list(
        tbl.get("setup"),
        "worktree_setup",
        "setup",
        timeout_seconds,
        canonical_repo,
        canonical_repo,
    )?;
    let cleanup = parse_hook_list(
        tbl.get("cleanup"),
        "worktree_cleanup",
        "cleanup",
        timeout_seconds,
        canonical_repo,
        canonical_repo,
    )?;
    Ok((timeout_seconds, setup, cleanup))
}

/// Parse `[worktrees]` from `checkout`'s nearest repository `codeox.toml`.
/// Returns `Ok(None)` when no `codeox.toml` exists (`NotFound`), `Err(...)` on
/// TOML syntax or `[worktrees]` validation errors (without letting a malformed
/// `[actions]` entry disable `[worktrees]` hooks!).
pub(crate) fn parse_worktree_config(
    checkout: &Path,
) -> Result<Option<ParsedWorktreeConfig>, String> {
    let (canonical_repo, canonical_workspace) = resolve_repo_roots(checkout)?;
    let Some(doc) = crate::worker_placement::document(&canonical_workspace)? else {
        return Ok(None);
    };
    let (timeout_seconds, setup_hooks, cleanup_hooks) =
        parse_worktrees_from_doc(&doc, &canonical_repo)?;
    Ok(Some(ParsedWorktreeConfig {
        canonical_repo,
        timeout_seconds,
        setup_hooks,
        cleanup_hooks,
    }))
}

/// Parse `[actions.<name>]` from `checkout`'s nearest repository `codeox.toml`.
/// Returns `Ok(None)` when no `codeox.toml` exists (`NotFound`), `Err(...)` on
/// TOML syntax or `[actions]` validation errors.
pub(crate) fn parse_actions_config(checkout: &Path) -> Result<Option<ParsedActionsConfig>, String> {
    let (canonical_repo, canonical_workspace) = resolve_repo_roots(checkout)?;
    let Some(doc) = crate::worker_placement::document(&canonical_workspace)? else {
        return Ok(None);
    };
    let actions = parse_actions_from_doc(&doc, &canonical_repo, &canonical_workspace)?;
    Ok(Some(ParsedActionsConfig {
        canonical_repo,
        canonical_workspace,
        actions,
    }))
}

/// Parse both `[actions.<name>]` and `[worktrees]` from `checkout`'s nearest repository `codeox.toml`.
#[cfg(test)]
pub(crate) fn parse_repo_config(checkout: &Path) -> Result<ParsedRepoConfig, String> {
    let (canonical_repo, canonical_workspace) = resolve_repo_roots(checkout)?;
    let Some(doc) = crate::worker_placement::document(&canonical_workspace)? else {
        return Ok(ParsedRepoConfig {
            actions: Vec::new(),
            worktree_timeout_seconds: None,
            setup_hooks: Vec::new(),
            cleanup_hooks: Vec::new(),
        });
    };
    let actions = parse_actions_from_doc(&doc, &canonical_repo, &canonical_workspace)?;
    let (worktree_timeout_seconds, setup_hooks, cleanup_hooks) =
        parse_worktrees_from_doc(&doc, &canonical_repo)?;
    Ok(ParsedRepoConfig {
        actions,
        worktree_timeout_seconds,
        setup_hooks,
        cleanup_hooks,
    })
}

/// Annotate a `Project` with its read-only `repo_actions` and `worktree_hooks` views,
/// isolating `[actions]` and `[worktrees]` so an error in one section never hides the other.
pub(crate) fn project_views(
    first_folder: &Path,
    state_dir: &Path,
    codex_home: Option<&Path>,
) -> (Vec<RepoActionView>, Option<WorktreeHooksView>) {
    let Ok((canonical_repo, _)) = resolve_repo_roots(first_folder) else {
        return (Vec::new(), None);
    };
    let trusted_all = trust_repo_worktree_hooks(codex_home);
    let approved_records = load_approved_records(state_dir, &canonical_repo);

    let actions: Vec<RepoActionView> = match parse_actions_config(first_folder) {
        Ok(Some(parsed)) => parsed
            .actions
            .into_iter()
            .map(|a| {
                let kind = format!("action:{}", a.name);
                let approved = trusted_all
                    || is_digest_approved(&approved_records, &canonical_repo, &kind, &a.sha256);
                RepoActionView {
                    approved,
                    name: a.name,
                    label: a.label,
                    command_display: a.command.display_text(),
                    cwd: a.cwd_rel,
                    host: a.host,
                    description: a.description,
                    timeout_seconds: a.timeout_seconds,
                    sha256: a.sha256,
                }
            })
            .collect(),
        _ => Vec::new(),
    };

    let hooks = match parse_worktree_config(first_folder) {
        Ok(Some(parsed)) if !parsed.setup_hooks.is_empty() || !parsed.cleanup_hooks.is_empty() => {
            Some(WorktreeHooksView {
                timeout_seconds: parsed.timeout_seconds,
                setup: parsed
                    .setup_hooks
                    .into_iter()
                    .map(|h| WorktreeHookView {
                        index: h.index,
                        command_display: h.command.display_text(),
                        approved: trusted_all
                            || is_digest_approved(
                                &approved_records,
                                &canonical_repo,
                                h.kind,
                                &h.sha256,
                            ),
                        sha256: h.sha256,
                    })
                    .collect(),
                cleanup: parsed
                    .cleanup_hooks
                    .into_iter()
                    .map(|h| WorktreeHookView {
                        index: h.index,
                        command_display: h.command.display_text(),
                        approved: trusted_all
                            || is_digest_approved(
                                &approved_records,
                                &canonical_repo,
                                h.kind,
                                &h.sha256,
                            ),
                        sha256: h.sha256,
                    })
                    .collect(),
            })
        }
        _ => None,
    };

    (actions, hooks)
}

pub(crate) fn record_inline_worktree_approvals(
    hooks: &[ResolvedHook],
    canonical_repo: &Path,
    state_dir: &Path,
    inline_approved: &[String],
    now_unix: i64,
) -> io::Result<()> {
    if inline_approved.is_empty() || hooks.is_empty() {
        return Ok(());
    }
    let wanted: BTreeSet<String> = inline_approved
        .iter()
        .map(|s| s.trim().to_ascii_lowercase())
        .collect();
    let matched: Vec<(String, String)> = hooks
        .iter()
        .filter(|h| wanted.contains(&h.sha256))
        .map(|h| (h.kind.to_owned(), h.sha256.clone()))
        .collect();
    if !matched.is_empty() {
        record_approvals_with_kinds(state_dir, canonical_repo, &matched, now_unix)?;
    }
    Ok(())
}

pub(crate) fn unapproved_worktree_prompts(
    hooks: &[ResolvedHook],
    canonical_repo: &Path,
    target_worktree_cwd: &Path,
    state_dir: &Path,
    codex_home: Option<&Path>,
    inline_approved: &[String],
) -> Vec<HookApprovalPrompt> {
    if hooks.is_empty() || trust_repo_worktree_hooks(codex_home) {
        return Vec::new();
    }
    let records = load_approved_records(state_dir, canonical_repo);
    let inline_set: BTreeSet<String> = inline_approved
        .iter()
        .map(|s| s.trim().to_ascii_lowercase())
        .collect();
    hooks
        .iter()
        .filter(|h| {
            !inline_set.contains(&h.sha256)
                && !is_digest_approved(&records, canonical_repo, h.kind, &h.sha256)
        })
        .map(|h| HookApprovalPrompt {
            repo: canonical_repo.to_path_buf(),
            kind: h.kind.to_owned(),
            label: h.label.clone(),
            command_display: h.command.display_text(),
            cwd: target_worktree_cwd.to_path_buf(),
            sha256: h.sha256.clone(),
            script_excerpt: h.script_excerpt.clone(),
        })
        .collect()
}

pub(crate) fn run_worktree_hooks(
    hooks: &[ResolvedHook],
    canonical_repo: &Path,
    worktree_path: &Path,
    path_var: &OsStr,
    codex_home: Option<&Path>,
    control: Option<&SubprocControl>,
) -> Result<(), String> {
    if hooks.is_empty() {
        return Ok(());
    }
    let exec_dir = if worktree_path.is_dir() {
        let fd = open_dir_nofollow(None, worktree_path.as_os_str()).map_err(|e| {
            format!(
                "Worktree directory {} cannot be opened safely without symlinks: {e}",
                worktree_path.display()
            )
        })?;
        let _ = fd_dev_ino(fd.as_raw_fd()).map_err(|e| {
            format!(
                "Worktree directory {} is invalid: {e}",
                worktree_path.display()
            )
        })?;
        worktree_path
    } else {
        canonical_repo
    };
    let envs = [
        ("PATH", path_var),
        ("OX_WORKTREE_PATH", worktree_path.as_os_str()),
        ("OX_REPO_ROOT", canonical_repo.as_os_str()),
    ];
    for hook in hooks {
        let timeout = resolve_hook_timeout(hook.timeout_seconds, codex_home);
        let spec = to_subproc_command(&hook.command, path_var, exec_dir)?;
        let out = subproc::run_optional_timeout(
            spec,
            exec_dir,
            &envs,
            timeout,
            HOOK_STREAM_CAP,
            HOOK_STREAM_CAP,
            control,
        )
        .map_err(|e| format!("{} failed: {}", hook.label, e.message_opt(timeout)))?;
        if out.exit_code != Some(0) {
            let detail = subproc::combined_snippet(&out.stdout, &out.stderr, 600)
                .unwrap_or_else(|| format!("exited with {:?}", out.exit_code));
            return Err(format!("{} failed: {detail}", hook.label));
        }
    }
    Ok(())
}

fn to_subproc_command(
    command: &ProjectCommand,
    path_var: &OsStr,
    cwd: &Path,
) -> Result<SubprocCommand, String> {
    match command {
        ProjectCommand::Single(script) => Ok(SubprocCommand::Shell(script.clone())),
        ProjectCommand::Argv(argv) => {
            let first = &argv[0];
            let program = if first.contains('/') {
                let candidate = cwd.join(first);
                if candidate.is_file() {
                    candidate
                } else {
                    PathBuf::from(first)
                }
            } else {
                subproc::find_executable(path_var, first).unwrap_or_else(|| PathBuf::from(first))
            };
            let args: Vec<OsString> = argv[1..].iter().map(OsString::from).collect();
            Ok(SubprocCommand::Argv { program, args })
        }
    }
}

pub(crate) struct HostIdentity<'a> {
    pub id: &'a str,
    pub name: &'a str,
    pub labels: &'a [String],
}

fn matches_local_host(selector: &str, local: &HostIdentity<'_>) -> bool {
    let sel = selector.trim();
    if sel.is_empty() || sel.eq_ignore_ascii_case("local") || sel.eq_ignore_ascii_case("self") {
        return true;
    }
    if sel == local.id || sel.eq_ignore_ascii_case(local.name) {
        return true;
    }
    if let Some(wanted_label) = sel.strip_prefix("label:") {
        let wanted = wanted_label.trim();
        return local.labels.iter().any(|l| l.eq_ignore_ascii_case(wanted));
    }
    false
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn execute_project_action(
    project: &Path,
    checkout_override: Option<&Path>,
    action_name: &str,
    _automatic: bool,
    approved_sha256: Option<&str>,
    state_dir: &Path,
    codex_home: Option<&Path>,
    path_var: &OsStr,
    local_host: &HostIdentity<'_>,
    now_unix: i64,
    control: Option<&SubprocControl>,
) -> Result<ProjectActionOutcome, String> {
    let target_checkout = checkout_override.unwrap_or(project);
    let parsed = parse_actions_config(target_checkout)?.ok_or_else(|| {
        format!(
            "No codeox.toml is present in {}.",
            target_checkout.display()
        )
    })?;
    if let Some(co) = checkout_override {
        let (project_repo, project_ws) = resolve_repo_roots(project)?;
        if parsed.canonical_repo != project_repo
            && !ox_desk_core::projects::contains(&project_ws, &parsed.canonical_workspace)
        {
            return Err(format!(
                "Checkout {} does not belong to project {}.",
                co.display(),
                project.display()
            ));
        }
    }

    let action = parsed
        .actions
        .into_iter()
        .find(|a| a.name == action_name)
        .ok_or_else(|| {
            format!(
                "No [actions.{action_name}] entry is defined in {}/codeox.toml.",
                parsed.canonical_workspace.display()
            )
        })?;

    let action_kind = format!("action:{}", action.name);
    if let Some(digest) = approved_sha256
        .map(str::trim)
        .filter(|d| d.eq_ignore_ascii_case(&action.sha256))
    {
        record_approvals_with_kinds(
            state_dir,
            &parsed.canonical_repo,
            &[(action_kind.clone(), digest.to_ascii_lowercase())],
            now_unix,
        )
        .map_err(|e| format!("Could not persist SHA-256 approval: {e}"))?;
    }

    // EVERY unapproved action requires explicit SHA-256 approval unless `trust_repo_worktree_hooks` is enabled.
    if !trust_repo_worktree_hooks(codex_home) {
        let records = load_approved_records(state_dir, &parsed.canonical_repo);
        if !is_digest_approved(
            &records,
            &parsed.canonical_repo,
            &action_kind,
            &action.sha256,
        ) {
            return Ok(ProjectActionOutcome::ApprovalRequired {
                prompt: HookApprovalPrompt {
                    repo: parsed.canonical_repo,
                    kind: action_kind,
                    label: action.label,
                    command_display: action.command.display_text(),
                    cwd: action.exec_cwd,
                    sha256: action.sha256,
                    script_excerpt: action.script_excerpt,
                },
            });
        }
    }

    if let Some(selector) = action.host.as_deref()
        && !matches_local_host(selector, local_host)
    {
        return Err(format!(
            "Action {:?} targets host selector {:?}, which does not match this host ({}). Switch to that paired host to run it.",
            action.label, selector, local_host.name
        ));
    }

    // Re-verify `exec_cwd` via `openat(O_NOFOLLOW | O_DIRECTORY)` right before spawning to prevent TOCTOU symlink swaps.
    let (reverified_cwd, reverified_id) = resolve_contained_cwd_nofollow(
        &parsed.canonical_repo,
        &parsed.canonical_workspace,
        action.cwd_rel.as_deref(),
    )?;
    if reverified_cwd != action.exec_cwd || reverified_id != action.expected_dir_id {
        return Err("Action working directory changed or was replaced by a symlink.".into());
    }

    let timeout = resolve_hook_timeout(action.timeout_seconds, codex_home);
    let envs = [
        ("PATH", path_var),
        ("OX_WORKTREE_PATH", parsed.canonical_workspace.as_os_str()),
        ("OX_REPO_ROOT", parsed.canonical_repo.as_os_str()),
    ];
    let spec = to_subproc_command(&action.command, path_var, &action.exec_cwd)?;
    let out = subproc::run_optional_timeout(
        spec,
        &action.exec_cwd,
        &envs,
        timeout,
        HOOK_STREAM_CAP,
        HOOK_STREAM_CAP,
        control,
    )
    .map_err(|e| e.message_opt(timeout))?;

    let mut output = subproc::combined_snippet(&out.stdout, &out.stderr, 4096);
    if out.stdout_truncated || out.stderr_truncated {
        match &mut output {
            Some(s) => s.push_str("\n[output truncated]"),
            None => output = Some("[output truncated]".into()),
        }
    }
    Ok(ProjectActionOutcome::Completed {
        exit_code: out.exit_code,
        output,
        host: Some(local_host.name.to_owned()),
        duration_ms: out.duration.as_millis() as u64,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_actions_and_hooks_enforces_kind_scoped_sha256_nofollow_cwd_and_section_isolation() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let repo = root.join("repo");
        let scripts = repo.join("scripts");
        let sub = repo.join("sub");
        let state = root.join("state");
        let codex = root.join("codex");
        fs::create_dir_all(&scripts).unwrap();
        fs::create_dir_all(&sub).unwrap();
        fs::create_dir_all(&state).unwrap();
        fs::create_dir_all(&codex).unwrap();
        fs::create_dir_all(repo.join(".git")).unwrap();

        let setup_script = scripts.join("setup.sh");
        crate::executable::write(
            &setup_script,
            "#!/bin/sh\nprintf '%s|%s\\n' \"$OX_REPO_ROOT\" \"$OX_WORKTREE_PATH\" > \"$OX_WORKTREE_PATH/.hook-ran\"\n",
        );

        fs::write(
            repo.join("codeox.toml"),
            r#"
[unknown_future_table]
flag = true

[actions.test]
label = "Run quick check"
command = ["sh", "-c", "printf 'ok:%s' \"$OX_REPO_ROOT\""]
cwd = "sub"
host = "label:linux-dev"
description = "Fast smoke test"
timeout_seconds = 0

[worktrees]
timeout_seconds = 120
setup = ["./scripts/setup.sh"]
cleanup = ["rm -f .hook-ran"]
"#,
        )
        .unwrap();

        let parsed = parse_repo_config(&repo).unwrap();
        assert_eq!(parsed.actions.len(), 1);
        assert_eq!(parsed.actions[0].label, "Run quick check");
        assert_eq!(parsed.actions[0].exec_cwd, sub);
        assert_eq!(parsed.actions[0].timeout_seconds, Some(0));
        assert_eq!(
            resolve_hook_timeout(parsed.actions[0].timeout_seconds, Some(&codex)),
            None
        );
        assert_eq!(parsed.worktree_timeout_seconds, Some(120));
        assert_eq!(
            resolve_hook_timeout(parsed.worktree_timeout_seconds, Some(&codex)),
            Some(Duration::from_secs(120))
        );
        assert_eq!(parsed.setup_hooks.len(), 1);
        assert_eq!(parsed.cleanup_hooks.len(), 1);
        let original_sha = parsed.setup_hooks[0].sha256.clone();

        // 1. Unapproved manual action (`automatic = false`) MUST still return `ApprovalRequired`!
        let path_var = std::env::var_os("PATH").unwrap_or_default();
        let host_id = HostIdentity {
            id: "host-1",
            name: "workstation",
            labels: &["linux-dev".to_owned()],
        };
        let unapproved_action = execute_project_action(
            &repo,
            None,
            "test",
            false,
            None,
            &state,
            Some(&codex),
            &path_var,
            &host_id,
            50,
            None,
        )
        .unwrap();
        let action_sha = match unapproved_action {
            ProjectActionOutcome::ApprovalRequired { prompt } => {
                assert_eq!(prompt.kind, "action:test");
                prompt.sha256
            }
            other => {
                panic!("unapproved manual action must require SHA-256 approval, got {other:?}")
            }
        };

        // 2. Approving `original_sha` under a DIFFERENT kind (`worktree_cleanup`) must NOT authorize `worktree_setup`!
        record_approvals_with_kinds(
            &state,
            &repo,
            &[("worktree_cleanup".into(), original_sha.clone())],
            90,
        )
        .unwrap();
        assert_eq!(
            unapproved_worktree_prompts(
                &parsed.setup_hooks,
                &repo,
                &repo,
                &state,
                Some(&codex),
                &[],
            )
            .len(),
            1,
            "wrong kind must never authorize worktree_setup"
        );

        // 3. Approve `worktree_setup` properly + verify future version & unknown fields survive in approved-hooks-v1.json.
        record_approvals_with_kinds(
            &state,
            &repo,
            &[("worktree_setup".into(), original_sha.clone())],
            100,
        )
        .unwrap();
        let mut raw_json: Value =
            serde_json::from_slice(&fs::read(state.join(SIDECAR_FILE)).unwrap()).unwrap();
        raw_json["version"] = serde_json::json!(2);
        raw_json["future_meta"] = serde_json::json!("preserved");
        raw_json["approvals"][0]["future_entry"] = serde_json::json!(true);
        fs::write(
            state.join(SIDECAR_FILE),
            serde_json::to_vec(&raw_json).unwrap(),
        )
        .unwrap();

        assert!(
            unapproved_worktree_prompts(
                &parsed.setup_hooks,
                &repo,
                &repo,
                &state,
                Some(&codex),
                &[],
            )
            .is_empty()
        );

        // Run setup hook and verify OX_REPO_ROOT & OX_WORKTREE_PATH env vars.
        run_worktree_hooks(
            &parsed.setup_hooks,
            &repo,
            &repo,
            &path_var,
            Some(&codex),
            None,
        )
        .unwrap();
        let marker = fs::read_to_string(repo.join(".hook-ran")).unwrap();
        assert_eq!(
            marker.trim(),
            format!("{}|{}", repo.display(), repo.display())
        );

        // 4. Approve action SHA-256 inline and execute `test` (with `timeout_seconds = 0`).
        let outcome = execute_project_action(
            &repo,
            None,
            "test",
            false,
            Some(&action_sha),
            &state,
            Some(&codex),
            &path_var,
            &host_id,
            200,
            None,
        )
        .unwrap();
        match outcome {
            ProjectActionOutcome::Completed {
                exit_code, output, ..
            } => {
                assert_eq!(exit_code, Some(0));
                assert_eq!(
                    output.as_deref(),
                    Some(format!("ok:{}", repo.display()).as_str())
                );
            }
            other => panic!("expected Completed, got {other:?}"),
        }

        // Verify future version & unknown fields survived later approval writes!
        let after_json: Value =
            serde_json::from_slice(&fs::read(state.join(SIDECAR_FILE)).unwrap()).unwrap();
        assert_eq!(after_json["version"], serde_json::json!(2));
        assert_eq!(after_json["future_meta"], serde_json::json!("preserved"));

        // 5. Mutate script file -> SHA-256 changes and invalidates prior approval.
        crate::executable::write(&setup_script, "#!/bin/sh\necho 'modified script'\n");
        let reparsed = parse_worktree_config(&repo).unwrap().unwrap();
        let modified_sha = reparsed.setup_hooks[0].sha256.clone();
        assert_ne!(original_sha, modified_sha);
        assert_eq!(
            unapproved_worktree_prompts(
                &reparsed.setup_hooks,
                &repo,
                &repo,
                &state,
                Some(&codex),
                &[],
            )
            .len(),
            1
        );

        // 6. Malformed `[actions]` alongside valid `[worktrees]` NEVER disables worktree hooks!
        fs::write(
            repo.join("codeox.toml"),
            r#"
[actions.broken]
command = "echo bad"
cwd = "../state"

[worktrees]
setup = ["./scripts/setup.sh"]
"#,
        )
        .unwrap();
        assert!(
            parse_actions_config(&repo).is_err(),
            "malformed [actions] must return actionable error"
        );
        let isolated_wt = parse_worktree_config(&repo)
            .expect("malformed [actions] must not break [worktrees] parsing")
            .expect("codeox.toml exists");
        assert_eq!(isolated_wt.setup_hooks.len(), 1);
        assert_eq!(
            unapproved_worktree_prompts(
                &isolated_wt.setup_hooks,
                &repo,
                &repo,
                &state,
                Some(&codex),
                &[],
            )
            .len(),
            1,
            "worktree hook approval must still be enforced when [actions] is malformed"
        );

        // 7. Reject symlinked `cwd` (even pointing inside repo or outside repo) via `openat(O_NOFOLLOW)`.
        std::os::unix::fs::symlink(&sub, repo.join("sub-link")).unwrap();
        fs::write(
            repo.join("codeox.toml"),
            "[actions.sym]\ncommand = 'pwd'\ncwd = 'sub-link'\n",
        )
        .unwrap();
        let sym_err = parse_actions_config(&repo).unwrap_err();
        assert!(
            sym_err.contains("symlink"),
            "expected symlink rejection, got: {sym_err}"
        );

        // 8. `[host] hook_timeout_seconds` in `$CODEX_HOME/codeox.toml` overrides default 60s.
        fs::write(
            codex.join("codeox.toml"),
            "[host]\nhook_timeout_seconds = 240\n",
        )
        .unwrap();
        assert_eq!(
            resolve_hook_timeout(None, Some(&codex)),
            Some(Duration::from_secs(240))
        );
    }

    #[test]
    fn durable_worktree_op_coordinator_replays_completed_operations_idempotently() {
        let tmp = tempfile::tempdir().unwrap();
        let state = tmp.path().join("state");
        let proj = tmp.path().join("repo");
        fs::create_dir_all(&state).unwrap();
        fs::create_dir_all(&proj).unwrap();

        let coord = Arc::new(WorktreeOpCoordinator::default());
        let expected = WorktreeOpOutcome::Created {
            path: proj.join(".worktrees/fix"),
            branch: "ox/fix".into(),
            base: "abc1234".into(),
            hook_error: None,
        };
        match coord.acquire(&state, &proj, Some("op-123")).unwrap() {
            WorktreeOpTicket::Execute(guard) => {
                guard.record_in_flight(&state, "create", None, 999).unwrap();
                guard.finish(&state, expected.clone(), true, 1000).unwrap();
            }
            WorktreeOpTicket::Replay(_) => panic!("first acquire must execute"),
        }

        // Re-acquiring across a fresh coordinator (host restart) replays idempotently!
        let restarted = Arc::new(WorktreeOpCoordinator::default());
        match restarted.acquire(&state, &proj, Some("op-123")).unwrap() {
            WorktreeOpTicket::Replay(got) => assert_eq!(got, expected),
            WorktreeOpTicket::Execute(_) => panic!("second acquire must replay durable receipt"),
        }
    }
}
