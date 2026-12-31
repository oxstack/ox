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
    collections::{BTreeMap, BTreeSet, HashMap},
    ffi::{CString, OsStr, OsString},
    fs,
    io::{self, Read as _},
    os::{
        fd::{AsRawFd as _, FromRawFd as _, OwnedFd},
        unix::{
            ffi::OsStrExt as _,
            fs::{MetadataExt as _, OpenOptionsExt as _},
        },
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
const MAX_NONGIT_SNAPSHOT_FILES: usize = 4_096;
const MAX_NONGIT_SNAPSHOT_TOTAL_BYTES: u64 = 64 * 1024 * 1024;
const MAX_NONGIT_SNAPSHOT_DEPTH: usize = 32;
const MAX_GITLINK_SNAPSHOT_DEPTH: usize = 4;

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
/// (across the primary checkout, `HEAD`, and any registered linked worktrees) so approvals
/// are always strictly bound to `(canonical_repo, kind, sha256)`.
pub(crate) fn approve_declared_repo_digests(
    checkout: &Path,
    state_dir: &Path,
    requested_digests: &[String],
    now_unix: i64,
) -> Result<Vec<String>, String> {
    let roots = resolve_repo_roots(checkout)?;
    let mut declared: Vec<(String, String)> = Vec::new();
    fn push_wt(declared: &mut Vec<(String, String)>, wt: ParsedWorktreeConfig) {
        for h in wt.setup_hooks.into_iter().chain(wt.cleanup_hooks) {
            let entry = (h.kind.to_owned(), h.sha256);
            if !declared.contains(&entry) {
                declared.push(entry);
            }
        }
    }
    fn push_act(declared: &mut Vec<(String, String)>, act: ParsedActionsConfig) {
        for a in act.actions {
            let entry = (format!("action:{}", a.name), a.sha256);
            if !declared.contains(&entry) {
                declared.push(entry);
            }
        }
    }

    if let Ok(Some(wt)) = parse_worktree_config(checkout) {
        push_wt(&mut declared, wt);
    }
    if let Ok(Some(wt_head)) = parse_worktree_config_at_head(checkout) {
        push_wt(&mut declared, wt_head);
    }
    if let Ok(Some(act)) = parse_actions_config(checkout) {
        push_act(&mut declared, act);
    }

    let normalized_reqs: Vec<String> = requested_digests
        .iter()
        .map(|r| r.trim().to_ascii_lowercase())
        .filter(|r| !r.is_empty())
        .collect();
    let all_found = normalized_reqs
        .iter()
        .all(|req| declared.iter().any(|(_, sha)| sha == req));
    if !all_found && let Ok(worktrees) = ox_worktree::list(&roots.checkout_root) {
        for wt in worktrees {
            if wt.path == roots.checkout_root || !wt.path.is_dir() {
                continue;
            }
            if let Ok(Some(wt_cfg)) = parse_worktree_config_for_target(checkout, &wt.path) {
                push_wt(&mut declared, wt_cfg);
            }
            if wt.main
                && let Ok(Some(wt_head)) = parse_worktree_config_at_head(&wt.path)
            {
                push_wt(&mut declared, wt_head);
            }
            if let Ok(Some(act_cfg)) = parse_actions_config(&wt.path) {
                push_act(&mut declared, act_cfg);
            }
        }
    }

    let mut matched = Vec::new();
    for norm in &normalized_reqs {
        for (kind, sha) in &declared {
            if sha == norm {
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
    record_approvals_with_kinds(state_dir, &roots.canonical_repo, &matched, now_unix)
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

    /// Clear an `InFlight` receipt ONLY after cleanly rolling back all filesystem/Git
    /// changes before any hook executed (e.g. post-checkout setup-hook digest mismatch).
    pub(crate) fn clear_rolled_back_in_flight(mut self, state_dir: &Path) -> io::Result<()> {
        let mut res = Ok(());
        if let Some(key) = self.key.take() {
            res = remove_in_flight_worktree_op_receipt(state_dir, &key.0, &key.1);
            let mut guard = self
                .coordinator
                .in_flight
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            guard.remove(&key);
            self.coordinator.wake.notify_all();
        }
        res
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

fn remove_in_flight_worktree_op_receipt(
    state_dir: &Path,
    canonical_project: &Path,
    operation_id: &str,
) -> io::Result<()> {
    let path = state_dir.join(WORKTREE_OPS_FILE);
    if !path.exists() {
        return Ok(());
    }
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
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    let before = sidecar.receipts.len();
    sidecar.receipts.retain(|raw| {
        if let Some(existing) = WorktreeOpRecord::from_value(raw)
            && existing.project == canonical_project
            && existing.operation_id == operation_id
            && existing.outcome.is_in_flight()
        {
            return false;
        }
        true
    });
    if sidecar.receipts.len() != before {
        ox_desk_core::state_file::write_json(&path, &sidecar)?;
    }
    Ok(())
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
    pub checkout_root: PathBuf,
    pub timeout_seconds: Option<u64>,
    pub setup_hooks: Vec<ResolvedHook>,
    pub cleanup_hooks: Vec<ResolvedHook>,
}

#[derive(Clone, Debug)]
pub(crate) struct ParsedActionsConfig {
    pub canonical_repo: PathBuf,
    pub checkout_root: PathBuf,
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

#[derive(Clone, Debug)]
pub(crate) struct RepoRoots {
    /// Shared main repository checkout root across all linked worktrees of a Git repo
    /// (used for `approved-hooks-v1.json` keys and `OX_REPO_ROOT`).
    pub canonical_repo: PathBuf,
    /// Top-level working tree of THIS specific checkout (`ox_worktree::repo_root`),
    /// never a sibling checkout or primary checkout when inspecting a linked worktree.
    pub checkout_root: PathBuf,
    /// Exact canonical directory requested (`checkout`, which may be a subdirectory of `checkout_root`).
    pub canonical_workspace: PathBuf,
}

fn main_git_repo_root(checkout_root: &Path) -> Option<PathBuf> {
    let out = ox_worktree::sanitized_git(checkout_root)
        .args(["rev-parse", "--path-format=absolute", "--git-common-dir"])
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let raw = std::str::from_utf8(&out.stdout).ok()?.trim();
    if raw.is_empty() {
        return None;
    }
    let common = Path::new(raw);
    if common.file_name() != Some(OsStr::new(".git")) {
        return None;
    }
    common.parent()?.canonicalize().ok()
}

pub(crate) fn resolve_repo_roots(checkout: &Path) -> Result<RepoRoots, String> {
    if !checkout.is_absolute() {
        return Err("Project folder must be an absolute path.".into());
    }
    let canonical_workspace = fs::canonicalize(checkout)
        .map_err(|_| format!("{} is not available on this host.", checkout.display()))?;
    let checkout_root = ox_worktree::repo_root(&canonical_workspace)
        .ok()
        .and_then(|r| fs::canonicalize(r).ok())
        .unwrap_or_else(|| canonical_workspace.clone());
    let canonical_repo =
        main_git_repo_root(&checkout_root).unwrap_or_else(|| checkout_root.clone());
    Ok(RepoRoots {
        canonical_repo,
        checkout_root,
        canonical_workspace,
    })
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
/// from `canonical_workspace`, rejecting symlinks, `..`, and any path escaping `checkout_root`,
/// and returning both the resolved directory path and its `(st_dev, st_ino)` identity.
fn resolve_contained_cwd_nofollow(
    checkout_root: &Path,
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
            && !ox_desk_core::projects::contains(checkout_root, &resolved))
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

fn parse_hook_list_with(
    item: Option<&toml_edit::Item>,
    kind: &'static str,
    title_prefix: &str,
    timeout_seconds: Option<u64>,
    mut digest_fn: impl FnMut(&'static str, &ProjectCommand) -> Result<(String, Option<String>), String>,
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
        let (sha256, script_excerpt) = digest_fn(kind, &command)?;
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

fn encode_command_and_extract_tokens(hasher: &mut Sha256, command: &ProjectCommand) -> Vec<String> {
    match command {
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
    }
}

fn format_script_excerpt(display_rel: &Path, bytes: &[u8]) -> Option<String> {
    let text = std::str::from_utf8(bytes).ok()?;
    let snippet: String = text.chars().take(MAX_SCRIPT_EXCERPT_CHARS).collect();
    let suffix = if text.chars().count() > MAX_SCRIPT_EXCERPT_CHARS {
        "\n…"
    } else {
        ""
    };
    Some(format!(
        "# {}\n{}{suffix}",
        display_rel.display(),
        snippet.trim_end()
    ))
}

fn normalize_candidate_token(token: &str) -> Option<&str> {
    let trimmed = token.trim_matches(['\'', '"', '`', ';', '&', '|', '(', ')']);
    if trimmed.is_empty() || trimmed.starts_with('-') {
        return None;
    }
    Some(
        trimmed
            .strip_prefix("$OX_WORKTREE_PATH/")
            .or_else(|| trimmed.strip_prefix("${OX_WORKTREE_PATH}/"))
            .unwrap_or(trimmed),
    )
}

fn parse_hex_oid(raw: &[u8]) -> Option<String> {
    let text = std::str::from_utf8(raw).ok()?.trim();
    if (text.len() == 40 || text.len() == 64) && text.bytes().all(|b| b.is_ascii_hexdigit()) {
        Some(text.to_ascii_lowercase())
    } else {
        None
    }
}

fn format_git_alternates_entry(raw_obj_dir: &[u8]) -> Vec<u8> {
    let needs_quote = raw_obj_dir.is_empty()
        || raw_obj_dir[0] == b'#'
        || raw_obj_dir[0] == b'"'
        || raw_obj_dir
            .iter()
            .any(|&b| matches!(b, b'\n' | b'\r' | b'\\'));
    if !needs_quote {
        let mut out = Vec::with_capacity(raw_obj_dir.len() + 1);
        out.extend_from_slice(raw_obj_dir);
        out.push(b'\n');
        return out;
    }
    let mut out = Vec::with_capacity(raw_obj_dir.len() + 8);
    out.push(b'"');
    for &b in raw_obj_dir {
        match b {
            b'\\' => out.extend_from_slice(b"\\\\"),
            b'"' => out.extend_from_slice(b"\\\""),
            b'\n' => out.extend_from_slice(b"\\n"),
            b'\r' => out.extend_from_slice(b"\\r"),
            b'\t' => out.extend_from_slice(b"\\t"),
            0x20..=0x7e => out.push(b),
            _ => out.extend_from_slice(format!("\\{b:03o}").as_bytes()),
        }
    }
    out.push(b'"');
    out.push(b'\n');
    out
}

fn is_real_dot_git_marker(dot_git: &Path) -> bool {
    let Ok(meta) = fs::symlink_metadata(dot_git) else {
        return false;
    };
    let ft = meta.file_type();
    if ft.is_file() || ft.is_symlink() {
        return true;
    }
    ft.is_dir()
        && (dot_git.join("HEAD").exists()
            || dot_git.join("config").exists()
            || dot_git.join("objects").exists()
            || dot_git.join("commondir").exists())
}

fn has_git_repo_marker(dir: &Path) -> bool {
    dir.ancestors()
        .any(|ancestor| is_real_dot_git_marker(&ancestor.join(".git")))
}

enum GitProbe {
    Worktree {
        toplevel: PathBuf,
        objects_dir: Vec<u8>,
    },
    NotGit,
}

fn probe_git_worktree_and_objects(checkout_root: &Path) -> Result<GitProbe, String> {
    let out = match ox_worktree::sanitized_git(checkout_root)
        .args([
            "rev-parse",
            "--is-inside-work-tree",
            "--path-format=absolute",
            "--show-toplevel",
            "--git-path",
            "objects",
        ])
        .stderr(std::process::Stdio::piped())
        .output()
    {
        Ok(out) => out,
        Err(e) => {
            if has_git_repo_marker(checkout_root) {
                return Err(format!(
                    "Could not start git to verify checkout tree in {}: {e}",
                    checkout_root.display()
                ));
            }
            return Ok(GitProbe::NotGit);
        }
    };
    if !out.status.success() {
        if has_git_repo_marker(checkout_root) {
            let stderr = String::from_utf8_lossy(&out.stderr);
            let detail = stderr
                .lines()
                .map(str::trim)
                .find(|l| !l.is_empty())
                .unwrap_or("git rev-parse failed");
            return Err(format!(
                "Could not verify Git repository state in {}: {detail}",
                checkout_root.display()
            ));
        }
        return Ok(GitProbe::NotGit);
    }
    fn trim_cr(line: &[u8]) -> &[u8] {
        line.strip_suffix(b"\r").unwrap_or(line)
    }
    let mut lines = out.stdout.split(|&b| b == b'\n');
    let inside = lines.next().map(trim_cr).unwrap_or_default();
    if inside != b"true" {
        if has_git_repo_marker(checkout_root) {
            return Err(format!(
                "{} is not an active Git working tree.",
                checkout_root.display()
            ));
        }
        return Ok(GitProbe::NotGit);
    }
    let toplevel_raw = lines
        .next()
        .map(trim_cr)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            format!(
                "Git did not report top-level path for {}.",
                checkout_root.display()
            )
        })?;
    let objects_raw = lines
        .next()
        .map(trim_cr)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            format!(
                "Git did not report objects path for {}.",
                checkout_root.display()
            )
        })?;
    Ok(GitProbe::Worktree {
        toplevel: PathBuf::from(OsStr::from_bytes(toplevel_raw)),
        objects_dir: objects_raw.to_vec(),
    })
}

fn is_unborn_git_head(toplevel: &Path) -> bool {
    let Ok(sym) = ox_worktree::sanitized_git(toplevel)
        .args(["symbolic-ref", "--quiet", "HEAD"])
        .stderr(std::process::Stdio::null())
        .output()
    else {
        return false;
    };
    if !sym.status.success() {
        return false;
    }
    let Ok(ref_str) = std::str::from_utf8(&sym.stdout) else {
        return false;
    };
    let ref_name = ref_str.trim();
    if !ref_name.starts_with("refs/heads/") {
        return false;
    }
    let Ok(for_each) = ox_worktree::sanitized_git(toplevel)
        .args(["for-each-ref", "--format=%(refname)", ref_name])
        .stderr(std::process::Stdio::null())
        .output()
    else {
        return false;
    };
    for_each.status.success() && for_each.stdout.trim_ascii().is_empty()
}

fn git_head_commit_oid(checkout_root: &Path) -> Result<String, String> {
    let out = ox_worktree::sanitized_git(checkout_root)
        .args(["rev-parse", "--verify", "HEAD^{commit}"])
        .stderr(std::process::Stdio::piped())
        .output()
        .map_err(|e| {
            format!(
                "Could not invoke git to inspect HEAD commit in {}: {e}",
                checkout_root.display()
            )
        })?;
    if !out.status.success() {
        return Err(format!(
            "Could not verify HEAD commit in {}.",
            checkout_root.display()
        ));
    }
    parse_hex_oid(&out.stdout)
        .ok_or_else(|| format!("Invalid HEAD commit OID in {}.", checkout_root.display()))
}

fn git_head_tree_oid(checkout_root: &Path) -> Result<String, String> {
    let out = ox_worktree::sanitized_git(checkout_root)
        .args(["rev-parse", "--verify", "HEAD^{tree}"])
        .stderr(std::process::Stdio::piped())
        .output()
        .map_err(|e| {
            format!(
                "Could not invoke git to inspect HEAD tree in {}: {e}",
                checkout_root.display()
            )
        })?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        let detail = stderr
            .lines()
            .map(str::trim)
            .find(|l| !l.is_empty())
            .unwrap_or("rev-parse HEAD^{tree} failed");
        return Err(format!(
            "Could not verify committed HEAD tree in {}: {detail}",
            checkout_root.display()
        ));
    }
    parse_hex_oid(&out.stdout).ok_or_else(|| {
        format!(
            "Git returned an invalid HEAD tree OID for {}.",
            checkout_root.display()
        )
    })
}

fn walk_nongit_dir(
    base: &Path,
    dir: &Path,
    depth: usize,
    files_seen: &mut usize,
    bytes_seen: &mut u64,
    hasher: &mut Sha256,
) -> Result<(), String> {
    if depth > MAX_NONGIT_SNAPSHOT_DEPTH {
        return Err(format!(
            "Workspace directory {} exceeds maximum snapshot depth ({MAX_NONGIT_SNAPSHOT_DEPTH}).",
            base.display()
        ));
    }
    let rd = fs::read_dir(dir).map_err(|e| {
        format!(
            "Could not read directory {} while snapshotting workspace: {e}",
            dir.display()
        )
    })?;
    let mut entries: Vec<(OsString, PathBuf)> = Vec::new();
    for item in rd {
        let entry = item.map_err(|e| {
            format!(
                "Could not inspect directory entry in {} while snapshotting workspace: {e}",
                dir.display()
            )
        })?;
        entries.push((entry.file_name(), entry.path()));
    }
    entries.sort_by(|a, b| a.0.as_encoded_bytes().cmp(b.0.as_encoded_bytes()));

    for (_, entry_path) in entries {
        *files_seen += 1;
        if *files_seen > MAX_NONGIT_SNAPSHOT_FILES {
            return Err(format!(
                "Non-Git workspace {} exceeds maximum verifiable file count ({MAX_NONGIT_SNAPSHOT_FILES}) for hook/action approval.",
                base.display()
            ));
        }
        let rel = entry_path
            .strip_prefix(base)
            .map_err(|_| {
                format!(
                    "Snapshot path {} escaped workspace {}.",
                    entry_path.display(),
                    base.display()
                )
            })?
            .as_os_str()
            .as_encoded_bytes();
        let meta = fs::symlink_metadata(&entry_path).map_err(|e| {
            format!(
                "Could not inspect {} while snapshotting workspace: {e}",
                entry_path.display()
            )
        })?;
        let ft = meta.file_type();
        if ft.is_symlink() {
            let target = fs::read_link(&entry_path).map_err(|e| {
                format!(
                    "Could not read symlink {} while snapshotting workspace: {e}",
                    entry_path.display()
                )
            })?;
            let target_bytes = target.as_os_str().as_encoded_bytes();
            hasher.update(b"L\0");
            hasher.update((rel.len() as u64).to_le_bytes());
            hasher.update(rel);
            hasher.update((target_bytes.len() as u64).to_le_bytes());
            hasher.update(target_bytes);
            hasher.update([0]);
        } else if ft.is_dir() {
            hasher.update(b"D\0");
            hasher.update((rel.len() as u64).to_le_bytes());
            hasher.update(rel);
            hasher.update([0]);
            walk_nongit_dir(base, &entry_path, depth + 1, files_seen, bytes_seen, hasher)?;
            hasher.update(b"E\0");
        } else if ft.is_file() {
            let next_total = bytes_seen.checked_add(meta.len()).ok_or_else(|| {
                format!(
                    "Non-Git workspace {} exceeds maximum verifiable byte size.",
                    base.display()
                )
            })?;
            if next_total > MAX_NONGIT_SNAPSHOT_TOTAL_BYTES {
                return Err(format!(
                    "Non-Git workspace {} exceeds maximum verifiable size ({MAX_NONGIT_SNAPSHOT_TOTAL_BYTES} bytes) for hook/action approval.",
                    base.display()
                ));
            }
            let mut file = fs::OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NOFOLLOW)
                .open(&entry_path)
                .map_err(|e| {
                    format!(
                        "Could not read {} while snapshotting workspace: {e}",
                        entry_path.display()
                    )
                })?;
            let open_meta = file.metadata().map_err(|e| {
                format!(
                    "Could not verify {} while snapshotting workspace: {e}",
                    entry_path.display()
                )
            })?;
            if !open_meta.is_file() {
                return Err(format!(
                    "{} is not a regular file while snapshotting workspace.",
                    entry_path.display()
                ));
            }
            let mut file_hasher = Sha256::new();
            let mut read_len: u64 = 0;
            let mut buf = [0u8; 8192];
            loop {
                let n = file.read(&mut buf).map_err(|e| {
                    format!(
                        "Could not read {} while snapshotting workspace: {e}",
                        entry_path.display()
                    )
                })?;
                if n == 0 {
                    break;
                }
                read_len = read_len.saturating_add(n as u64);
                let live_total = bytes_seen.checked_add(read_len).ok_or_else(|| {
                    format!(
                        "Non-Git workspace {} exceeds maximum verifiable byte size.",
                        base.display()
                    )
                })?;
                if live_total > MAX_NONGIT_SNAPSHOT_TOTAL_BYTES {
                    return Err(format!(
                        "Non-Git workspace {} exceeds maximum verifiable size ({MAX_NONGIT_SNAPSHOT_TOTAL_BYTES} bytes) for hook/action approval.",
                        base.display()
                    ));
                }
                file_hasher.update(&buf[..n]);
            }
            *bytes_seen = bytes_seen.saturating_add(read_len);
            let exec_bit = u8::from((open_meta.mode() & 0o111) != 0);
            hasher.update(b"F\0");
            hasher.update([exec_bit]);
            hasher.update((rel.len() as u64).to_le_bytes());
            hasher.update(rel);
            hasher.update(read_len.to_le_bytes());
            hasher.update(file_hasher.finalize());
        } else {
            return Err(format!(
                "Non-Git workspace {} contains unsupported special file {} and cannot be verified safely.",
                base.display(),
                entry_path.display()
            ));
        }
    }
    Ok(())
}

fn snapshot_nongit_directory_tree(root: &Path) -> Result<String, String> {
    let meta = fs::symlink_metadata(root).map_err(|e| {
        format!(
            "Could not inspect workspace directory {}: {e}",
            root.display()
        )
    })?;
    if !meta.file_type().is_dir() {
        return Err(format!(
            "Workspace {} is not a real directory.",
            root.display()
        ));
    }
    let mut hasher = Sha256::new();
    hasher.update(b"ox-nongit-tree-v2\0");
    let mut files_seen = 0usize;
    let mut bytes_seen = 0u64;
    walk_nongit_dir(root, root, 0, &mut files_seen, &mut bytes_seen, &mut hasher)?;
    Ok(format!("fs:{}", hex::encode(hasher.finalize())))
}

fn snapshot_git_worktree_tree(
    toplevel: &Path,
    objects_dir: &[u8],
    depth: usize,
) -> Result<String, String> {
    let snap_tmp = tempfile::tempdir()
        .map_err(|e| format!("Could not create temporary directory for Git tree snapshot: {e}"))?;
    let tmp_idx = snap_tmp.path().join("index");
    let tmp_obj = snap_tmp.path().join("objects");
    fs::create_dir_all(tmp_obj.join("info"))
        .map_err(|e| format!("Could not prepare temporary Git object store: {e}"))?;
    fs::write(
        tmp_obj.join("info/alternates"),
        format_git_alternates_entry(objects_dir),
    )
    .map_err(|e| format!("Could not configure temporary Git alternates: {e}"))?;

    let read_out = ox_worktree::sanitized_git(toplevel)
        .env("GIT_INDEX_FILE", &tmp_idx)
        .env("GIT_OBJECT_DIRECTORY", &tmp_obj)
        .args(["read-tree", "HEAD"])
        .output()
        .map_err(|e| format!("Could not run git read-tree in {}: {e}", toplevel.display()))?;
    if !read_out.status.success() {
        if is_unborn_git_head(toplevel) {
            let _ = fs::remove_file(&tmp_idx);
        } else {
            let stderr = String::from_utf8_lossy(&read_out.stderr);
            let detail = stderr
                .lines()
                .map(str::trim)
                .find(|l| !l.is_empty())
                .unwrap_or("git read-tree HEAD failed");
            return Err(format!(
                "Could not read HEAD tree in {}: {detail}",
                toplevel.display()
            ));
        }
    }

    let add_out = ox_worktree::sanitized_git(toplevel)
        .env("GIT_INDEX_FILE", &tmp_idx)
        .env("GIT_OBJECT_DIRECTORY", &tmp_obj)
        .args(["add", "-A"])
        .output()
        .map_err(|e| {
            format!(
                "Could not stage working tree snapshot in {}: {e}",
                toplevel.display()
            )
        })?;
    if !add_out.status.success() {
        let stderr = String::from_utf8_lossy(&add_out.stderr);
        let detail = stderr
            .lines()
            .map(str::trim)
            .find(|l| !l.is_empty())
            .unwrap_or("git add -A failed");
        return Err(format!(
            "Could not snapshot working tree files in {}: {detail}",
            toplevel.display()
        ));
    }

    let wt_out = ox_worktree::sanitized_git(toplevel)
        .env("GIT_INDEX_FILE", &tmp_idx)
        .env("GIT_OBJECT_DIRECTORY", &tmp_obj)
        .args(["write-tree"])
        .output()
        .map_err(|e| {
            format!(
                "Could not run git write-tree in {}: {e}",
                toplevel.display()
            )
        })?;
    if !wt_out.status.success() {
        let stderr = String::from_utf8_lossy(&wt_out.stderr);
        let detail = stderr
            .lines()
            .map(str::trim)
            .find(|l| !l.is_empty())
            .unwrap_or("git write-tree failed");
        return Err(format!(
            "Could not compute checkout tree snapshot in {}: {detail}",
            toplevel.display()
        ));
    }
    let tree_oid = parse_hex_oid(&wt_out.stdout).ok_or_else(|| {
        format!(
            "Git write-tree returned an invalid tree OID for {}.",
            toplevel.display()
        )
    })?;

    let ls_out = ox_worktree::sanitized_git(toplevel)
        .env("GIT_INDEX_FILE", &tmp_idx)
        .env("GIT_OBJECT_DIRECTORY", &tmp_obj)
        .args(["ls-files", "--stage", "-z"])
        .output()
        .map_err(|e| {
            format!(
                "Could not inspect snapshot index entries in {}: {e}",
                toplevel.display()
            )
        })?;
    if !ls_out.status.success() {
        return Err(format!(
            "Could not verify gitlink entries in {}.",
            toplevel.display()
        ));
    }

    let mut dirty_gitlinks: BTreeMap<Vec<u8>, String> = BTreeMap::new();
    for rec in ls_out.stdout.split(|&b| b == 0) {
        let Some(rest) = rec.strip_prefix(b"160000 ") else {
            continue;
        };
        let Some(tab_pos) = rest.iter().position(|&b| b == b'\t') else {
            return Err(format!(
                "Malformed gitlink entry in {}.",
                toplevel.display()
            ));
        };
        let meta_part = &rest[..tab_pos];
        let rel_bytes = &rest[tab_pos + 1..];
        let expected_commit = meta_part
            .split(|&b| b == b' ')
            .next()
            .and_then(parse_hex_oid)
            .ok_or_else(|| format!("Invalid gitlink OID in {}.", toplevel.display()))?;
        let sub_dir = toplevel.join(OsStr::from_bytes(rel_bytes));
        let sub_meta = match fs::symlink_metadata(&sub_dir) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => {
                return Err(format!(
                    "Could not inspect submodule path {}: {e}",
                    sub_dir.display()
                ));
            }
            Ok(meta) => meta,
        };
        if !sub_meta.file_type().is_dir() {
            return Err(format!(
                "Submodule path {} is not a directory.",
                sub_dir.display()
            ));
        }
        let mut rd = fs::read_dir(&sub_dir).map_err(|e| {
            format!(
                "Could not read submodule directory {}: {e}",
                sub_dir.display()
            )
        })?;
        if rd.next().is_none() {
            // Uninitialized empty submodule directory matches a fresh `git worktree add` checkout.
            continue;
        }
        if is_real_dot_git_marker(&sub_dir.join(".git")) {
            let sub_snap = snapshot_checkout_tree_digest_inner(&sub_dir, depth + 1)?;
            let is_clean_at_expected = git_head_commit_oid(&sub_dir)
                .is_ok_and(|c| c == expected_commit)
                && git_head_tree_oid(&sub_dir).is_ok_and(|t| t == sub_snap);
            if !is_clean_at_expected {
                dirty_gitlinks.insert(rel_bytes.to_vec(), sub_snap);
            }
        } else {
            let sub_snap = snapshot_nongit_directory_tree(&sub_dir)?;
            dirty_gitlinks.insert(rel_bytes.to_vec(), sub_snap);
        }
    }

    if dirty_gitlinks.is_empty() {
        Ok(tree_oid)
    } else {
        let mut sub_hasher = Sha256::new();
        sub_hasher.update(b"dirty_gitlinks\0");
        for (rel, snap) in dirty_gitlinks {
            sub_hasher.update((rel.len() as u64).to_le_bytes());
            sub_hasher.update(&rel);
            sub_hasher.update([0]);
            sub_hasher.update((snap.len() as u64).to_le_bytes());
            sub_hasher.update(snap.as_bytes());
            sub_hasher.update([0]);
        }
        Ok(format!(
            "{tree_oid}+sub:{}",
            hex::encode(sub_hasher.finalize())
        ))
    }
}

fn snapshot_checkout_tree_digest_inner(
    checkout_root: &Path,
    depth: usize,
) -> Result<String, String> {
    if depth > MAX_GITLINK_SNAPSHOT_DEPTH {
        return Err(format!(
            "Nested submodule depth in {} exceeds limit ({MAX_GITLINK_SNAPSHOT_DEPTH}).",
            checkout_root.display()
        ));
    }
    match probe_git_worktree_and_objects(checkout_root)? {
        GitProbe::Worktree {
            toplevel,
            objects_dir,
        } => snapshot_git_worktree_tree(&toplevel, &objects_dir, depth),
        GitProbe::NotGit => snapshot_nongit_directory_tree(checkout_root),
    }
}

/// Compute a fail-closed snapshot tree token for `checkout_root`:
/// - For a Git working tree: exact `git write-tree` OID of `HEAD` + all tracked/untracked
///   changes using a private temporary `GIT_INDEX_FILE` and `GIT_OBJECT_DIRECTORY` (never
///   touching `.git/index` or writing loose objects into `.git/objects`), matching
///   `git rev-parse HEAD^{tree}` bit-for-bit on a clean checkout of `HEAD`.
/// - For a non-Git workspace directory: deterministic bounded tree walk (`fs:<sha256>`).
fn snapshot_checkout_tree_digest(checkout_root: &Path) -> Result<String, String> {
    snapshot_checkout_tree_digest_inner(checkout_root, 0)
}

/// Hash the command definition, the target checkout's complete snapshot tree OID, AND the exact
/// bytes of any workspace script files directly referenced by the command inside `checkout_root` /
/// `exec_cwd` (preserving prompt script excerpts and `.gitignore`d direct script binding).
pub(crate) fn compute_hook_digest(
    kind: &str,
    checkout_root: &Path,
    exec_cwd: &Path,
    command: &ProjectCommand,
) -> Result<(String, Option<String>), String> {
    let checkout_tree = snapshot_checkout_tree_digest(checkout_root)?;
    Ok(compute_hook_digest_with_tree(
        kind,
        checkout_root,
        exec_cwd,
        command,
        &checkout_tree,
    ))
}

fn compute_hook_digest_with_tree(
    kind: &str,
    checkout_root: &Path,
    exec_cwd: &Path,
    command: &ProjectCommand,
    checkout_tree: &str,
) -> (String, Option<String>) {
    let mut hasher = Sha256::new();
    hasher.update(b"ox-repo-hook-v2\0");
    hasher.update(kind.as_bytes());
    hasher.update([0]);
    if let Ok(rel_cwd) = exec_cwd.strip_prefix(checkout_root) {
        hasher.update(rel_cwd.as_os_str().as_encoded_bytes());
    }
    hasher.update([0]);
    hasher.update(b"checkout_tree\0");
    hasher.update(checkout_tree.as_bytes());
    hasher.update([0]);

    let tokens = encode_command_and_extract_tokens(&mut hasher, command);
    let mut seen_files = BTreeSet::new();
    let mut seen_uncontained = BTreeSet::new();
    let mut first_excerpt: Option<String> = None;

    for token in tokens {
        let Some(rel_token) = normalize_candidate_token(&token) else {
            continue;
        };
        for base in [exec_cwd, checkout_root] {
            let candidate = base.join(rel_token);
            let Ok(canon) = fs::canonicalize(&candidate) else {
                // Broken symlink inside `base`: fold symlink identity so it never collides with a missing path.
                if let Ok(link_meta) = fs::symlink_metadata(&candidate)
                    && seen_uncontained.insert(candidate.clone())
                {
                    hasher.update(b"broken_ref\0");
                    hasher.update(rel_token.as_bytes());
                    hasher.update([0]);
                    hasher.update(link_meta.ino().to_le_bytes());
                    if let Ok(target) = fs::read_link(&candidate) {
                        hasher.update(target.as_os_str().as_encoded_bytes());
                    }
                    hasher.update([0]);
                }
                continue;
            };
            let in_checkout = ox_desk_core::projects::contains(checkout_root, &canon);
            let in_git_dir = canon
                .components()
                .any(|c| c.as_os_str() == OsStr::new(".git"));
            if !in_checkout || in_git_dir {
                // Symlink inside `checkout_root` escaping outside `checkout_root` (or into `.git`):
                // fold target metadata into the digest without reading outside file bytes into excerpts.
                if !Path::new(rel_token).is_absolute()
                    && fs::symlink_metadata(&candidate).is_ok()
                    && seen_uncontained.insert(candidate.clone())
                {
                    hasher.update(b"uncontained_ref\0");
                    hasher.update(rel_token.as_bytes());
                    hasher.update([0]);
                    hasher.update(canon.as_os_str().as_encoded_bytes());
                    hasher.update([0]);
                    if let Ok(meta) = fs::metadata(&canon) {
                        hasher.update(meta.dev().to_le_bytes());
                        hasher.update(meta.ino().to_le_bytes());
                        hasher.update(meta.len().to_le_bytes());
                        hasher.update(meta.mtime().to_le_bytes());
                        hasher.update(meta.mtime_nsec().to_le_bytes());
                    }
                }
                continue;
            }
            let Ok(meta) = fs::metadata(&canon) else {
                continue;
            };
            if !meta.is_file() || !seen_files.insert(canon.clone()) {
                continue;
            }
            let rel_path = canon.strip_prefix(checkout_root).unwrap_or(&canon);
            let rel = rel_path.as_os_str().as_encoded_bytes();
            hasher.update(b"file\0");
            hasher.update((rel.len() as u64).to_le_bytes());
            hasher.update(rel);
            hasher.update([0]);
            if meta.len() <= MAX_HASHED_SCRIPT_BYTES
                && let Ok(bytes) = fs::read(&canon)
            {
                hasher.update((bytes.len() as u64).to_le_bytes());
                hasher.update(&bytes);
                if first_excerpt.is_none() {
                    first_excerpt = format_script_excerpt(rel_path, &bytes);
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

#[derive(Debug, PartialEq, Eq)]
enum NormalizedRelPath {
    Contained(PathBuf),
    Escaped,
}

fn normalize_lexical_rel_path(raw: &Path) -> NormalizedRelPath {
    if raw.is_absolute() {
        return NormalizedRelPath::Escaped;
    }
    let mut out = PathBuf::new();
    for comp in raw.components() {
        match comp {
            Component::CurDir => {}
            Component::Normal(part) => {
                if part == OsStr::new(".git") {
                    return NormalizedRelPath::Escaped;
                }
                out.push(part);
            }
            Component::ParentDir => {
                if !out.pop() {
                    return NormalizedRelPath::Escaped;
                }
            }
            Component::RootDir | Component::Prefix(_) => return NormalizedRelPath::Escaped,
        }
    }
    if out.as_os_str().is_empty() {
        NormalizedRelPath::Escaped
    } else {
        NormalizedRelPath::Contained(out)
    }
}

fn git_head_tree_entry(checkout_root: &Path, rel_path: &Path) -> Option<(String, String)> {
    let rel_str = rel_path.to_str()?;
    let out = ox_worktree::sanitized_git(checkout_root)
        .args(["ls-tree", "-z", "HEAD", "--", rel_str])
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() || out.stdout.is_empty() {
        return None;
    }
    for rec in out.stdout.split(|&b| b == 0) {
        if rec.is_empty() {
            continue;
        }
        let text = std::str::from_utf8(rec).ok()?;
        let (meta_part, path_part) = text.split_once('\t')?;
        if path_part == rel_str {
            let mut parts = meta_part.split_whitespace();
            let mode = parts.next()?.to_owned();
            let kind = parts.next()?;
            let oid = parts.next()?.to_owned();
            if kind == "blob" {
                return Some((mode, oid));
            }
            return None;
        }
    }
    None
}

fn git_blob_size_and_bytes(checkout_root: &Path, oid: &str) -> Option<(u64, Option<Vec<u8>>)> {
    let size_out = ox_worktree::sanitized_git(checkout_root)
        .args(["cat-file", "-s", oid])
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    if !size_out.status.success() {
        return None;
    }
    let size = std::str::from_utf8(&size_out.stdout)
        .ok()?
        .trim()
        .parse::<u64>()
        .ok()?;
    if size > MAX_HASHED_SCRIPT_BYTES {
        return Some((size, None));
    }
    let blob_out = ox_worktree::sanitized_git(checkout_root)
        .args(["cat-file", "blob", oid])
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    if !blob_out.status.success() {
        return None;
    }
    Some((size, Some(blob_out.stdout)))
}

#[cfg(test)]
fn compute_hook_digest_at_git_head(
    kind: &str,
    checkout_root: &Path,
    command: &ProjectCommand,
) -> Result<(String, Option<String>), String> {
    let head_tree_oid = git_head_tree_oid(checkout_root)?;
    Ok(compute_hook_digest_at_git_head_with_tree(
        kind,
        checkout_root,
        command,
        &head_tree_oid,
    ))
}

/// Compute a worktree hook's SHA-256 digest against the committed `HEAD` tree that
/// `git worktree add` will check out, producing the exact same digest as `compute_hook_digest`
/// on the resulting worktree checkout while preventing dirty working-tree edits in `project`
/// from masking unapproved committed scripts (or transitive helpers) in `HEAD`.
fn compute_hook_digest_at_git_head_with_tree(
    kind: &str,
    checkout_root: &Path,
    command: &ProjectCommand,
    head_tree_oid: &str,
) -> (String, Option<String>) {
    let mut hasher = Sha256::new();
    hasher.update(b"ox-repo-hook-v2\0");
    hasher.update(kind.as_bytes());
    hasher.update([0]);
    // Worktree hooks execute at the root of the newly checked-out worktree (`rel_cwd == ""`).
    hasher.update([0]);
    hasher.update(b"checkout_tree\0");
    hasher.update(head_tree_oid.as_bytes());
    hasher.update([0]);

    let tokens = encode_command_and_extract_tokens(&mut hasher, command);
    let mut seen_files = BTreeSet::new();
    let mut seen_uncontained = BTreeSet::new();
    let mut first_excerpt: Option<String> = None;

    for token in tokens {
        let Some(rel_token) = normalize_candidate_token(&token) else {
            continue;
        };
        let NormalizedRelPath::Contained(mut cur_rel) =
            normalize_lexical_rel_path(Path::new(rel_token))
        else {
            continue;
        };
        // Follow in-tree Git symlinks (`mode == 120000`) up to 8 hops; poison digest on escape.
        let mut resolved: Option<(PathBuf, String)> = None;
        for _ in 0..8 {
            let Some((mode, oid)) = git_head_tree_entry(checkout_root, &cur_rel) else {
                break;
            };
            if mode == "120000" {
                let Some((_, Some(target_bytes))) = git_blob_size_and_bytes(checkout_root, &oid)
                else {
                    break;
                };
                let Ok(target_str) = std::str::from_utf8(&target_bytes) else {
                    if seen_uncontained.insert(rel_token.to_owned()) {
                        hasher.update(b"head_symlink_nonutf8\0");
                        hasher.update(rel_token.as_bytes());
                        hasher.update([0]);
                        hasher.update(&target_bytes);
                        hasher.update([0]);
                    }
                    break;
                };
                let joined = match cur_rel.parent() {
                    Some(p) if !p.as_os_str().is_empty() => p.join(target_str),
                    _ => PathBuf::from(target_str),
                };
                match normalize_lexical_rel_path(&joined) {
                    NormalizedRelPath::Contained(next_rel) => {
                        cur_rel = next_rel;
                        continue;
                    }
                    NormalizedRelPath::Escaped => {
                        if seen_uncontained.insert(rel_token.to_owned()) {
                            hasher.update(b"uncontained_head_ref\0");
                            hasher.update(rel_token.as_bytes());
                            hasher.update([0]);
                            hasher.update(target_str.as_bytes());
                            hasher.update([0]);
                        }
                        break;
                    }
                }
            } else if mode == "100644" || mode == "100755" {
                resolved = Some((cur_rel.clone(), oid));
                break;
            } else {
                break;
            }
        }

        let Some((rel_path, oid)) = resolved else {
            continue;
        };
        if !seen_files.insert(rel_path.clone()) {
            continue;
        }
        let Some((size, maybe_bytes)) = git_blob_size_and_bytes(checkout_root, &oid) else {
            continue;
        };
        let rel = rel_path.as_os_str().as_encoded_bytes();
        hasher.update(b"file\0");
        hasher.update((rel.len() as u64).to_le_bytes());
        hasher.update(rel);
        hasher.update([0]);
        if let Some(bytes) = maybe_bytes {
            hasher.update((bytes.len() as u64).to_le_bytes());
            hasher.update(&bytes);
            if first_excerpt.is_none() {
                first_excerpt = format_script_excerpt(&rel_path, &bytes);
            }
        } else {
            hasher.update(b"oversize\0");
            hasher.update(size.to_le_bytes());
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
    checkout_root: &Path,
    canonical_workspace: &Path,
) -> Result<Vec<ResolvedAction>, String> {
    let mut actions = Vec::new();
    let Some(actions_item) = doc.get("actions") else {
        return Ok(actions);
    };
    let table = actions_item
        .as_table_like()
        .ok_or("[actions] in codeox.toml must be a table.")?;
    let mut cached_tree: Option<String> = None;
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
        let (exec_cwd, expected_dir_id) =
            resolve_contained_cwd_nofollow(checkout_root, canonical_workspace, cwd_rel.as_deref())?;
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
        let checkout_tree = match &cached_tree {
            Some(tree) => tree.as_str(),
            None => {
                cached_tree = Some(snapshot_checkout_tree_digest(checkout_root)?);
                cached_tree.as_deref().unwrap_or_default()
            }
        };
        let kind = format!("action:{trimmed_name}");
        let (sha256, script_excerpt) =
            compute_hook_digest_with_tree(&kind, checkout_root, &exec_cwd, &command, checkout_tree);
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
    checkout_root: &Path,
) -> Result<ParsedWorktreeHooks, String> {
    let Some(wt_item) = doc.get("worktrees") else {
        return Ok((None, Vec::new(), Vec::new()));
    };
    let tbl = wt_item
        .as_table_like()
        .ok_or("[worktrees] in codeox.toml must be a table.")?;
    let timeout_seconds = parse_optional_timeout(tbl, "worktrees")?;
    let mut cached_tree: Option<String> = None;
    let mut digest_for = |kind: &'static str, cmd: &ProjectCommand| {
        let tree = match &cached_tree {
            Some(tree) => tree.as_str(),
            None => {
                cached_tree = Some(snapshot_checkout_tree_digest(checkout_root)?);
                cached_tree.as_deref().unwrap_or_default()
            }
        };
        Ok(compute_hook_digest_with_tree(
            kind,
            checkout_root,
            checkout_root,
            cmd,
            tree,
        ))
    };
    let setup = parse_hook_list_with(
        tbl.get("setup"),
        "worktree_setup",
        "setup",
        timeout_seconds,
        &mut digest_for,
    )?;
    let cleanup = parse_hook_list_with(
        tbl.get("cleanup"),
        "worktree_cleanup",
        "cleanup",
        timeout_seconds,
        &mut digest_for,
    )?;
    Ok((timeout_seconds, setup, cleanup))
}

fn parse_worktrees_from_doc_at_git_head(
    doc: &toml_edit::Document<String>,
    checkout_root: &Path,
) -> Result<ParsedWorktreeHooks, String> {
    let Some(wt_item) = doc.get("worktrees") else {
        return Ok((None, Vec::new(), Vec::new()));
    };
    let tbl = wt_item
        .as_table_like()
        .ok_or("[worktrees] in codeox.toml must be a table.")?;
    let timeout_seconds = parse_optional_timeout(tbl, "worktrees")?;
    let mut cached_head_tree: Option<String> = None;
    let mut digest_at_head = |kind: &'static str, cmd: &ProjectCommand| {
        let head_tree = match &cached_head_tree {
            Some(tree) => tree.as_str(),
            None => {
                cached_head_tree = Some(git_head_tree_oid(checkout_root)?);
                cached_head_tree.as_deref().unwrap_or_default()
            }
        };
        Ok(compute_hook_digest_at_git_head_with_tree(
            kind,
            checkout_root,
            cmd,
            head_tree,
        ))
    };
    let setup = parse_hook_list_with(
        tbl.get("setup"),
        "worktree_setup",
        "setup",
        timeout_seconds,
        &mut digest_at_head,
    )?;
    let cleanup = parse_hook_list_with(
        tbl.get("cleanup"),
        "worktree_cleanup",
        "cleanup",
        timeout_seconds,
        &mut digest_at_head,
    )?;
    Ok((timeout_seconds, setup, cleanup))
}

fn verify_real_dir_canonical(path: &Path) -> Result<PathBuf, String> {
    if !path.is_absolute() {
        return Err(format!("{} must be an absolute path.", path.display()));
    }
    let fd = open_dir_nofollow(None, path.as_os_str()).map_err(|e| {
        format!(
            "Worktree directory {} cannot be opened safely without symlinks: {e}",
            path.display()
        )
    })?;
    let dir_id = fd_dev_ino(fd.as_raw_fd())
        .map_err(|e| format!("Worktree directory {} is invalid: {e}", path.display()))?;
    let link_meta = fs::symlink_metadata(path).map_err(|e| {
        format!(
            "Worktree directory {} could not be verified: {e}",
            path.display()
        )
    })?;
    if !link_meta.file_type().is_dir() || (link_meta.dev(), link_meta.ino()) != dir_id {
        return Err(format!(
            "Worktree directory {} changed or points through a symlink.",
            path.display()
        ));
    }
    fs::canonicalize(path).map_err(|e| {
        format!(
            "Worktree directory {} cannot be canonicalized: {e}",
            path.display()
        )
    })
}

/// Parse `[worktrees]` from `checkout`'s nearest repository `codeox.toml`, hashing all
/// referenced scripts strictly inside `checkout`'s own working-tree root (`checkout_root`).
pub(crate) fn parse_worktree_config(
    checkout: &Path,
) -> Result<Option<ParsedWorktreeConfig>, String> {
    let roots = resolve_repo_roots(checkout)?;
    let Some(doc) = crate::worker_placement::document(&roots.canonical_workspace)? else {
        return Ok(None);
    };
    let (timeout_seconds, setup_hooks, cleanup_hooks) =
        parse_worktrees_from_doc(&doc, &roots.checkout_root)?;
    Ok(Some(ParsedWorktreeConfig {
        canonical_repo: roots.canonical_repo,
        checkout_root: roots.checkout_root,
        timeout_seconds,
        setup_hooks,
        cleanup_hooks,
    }))
}

/// Parse `[worktrees]` for an actual target worktree directory `target_worktree` where
/// hooks will execute (`cwd = target_worktree`), reading `target_worktree/codeox.toml`
/// when present (falling back to `project`'s `codeox.toml` only when `target_worktree`
/// has no `codeox.toml`) and ALWAYS resolving & hashing referenced relative scripts
/// strictly against `target_worktree` — never `project`!
pub(crate) fn parse_worktree_config_for_target(
    project: &Path,
    target_worktree: &Path,
) -> Result<Option<ParsedWorktreeConfig>, String> {
    let project_roots = resolve_repo_roots(project)?;
    let canon_target = verify_real_dir_canonical(target_worktree)?;
    let doc = match crate::worker_placement::document(&canon_target)? {
        Some(doc) => doc,
        None => match crate::worker_placement::document(&project_roots.canonical_workspace)? {
            Some(fallback) => fallback,
            None => return Ok(None),
        },
    };
    let (timeout_seconds, setup_hooks, cleanup_hooks) =
        parse_worktrees_from_doc(&doc, &canon_target)?;
    Ok(Some(ParsedWorktreeConfig {
        canonical_repo: project_roots.canonical_repo,
        checkout_root: canon_target,
        timeout_seconds,
        setup_hooks,
        cleanup_hooks,
    }))
}

/// Parse `[worktrees]` against `project`'s committed `HEAD` tree (what `git worktree add`
/// will actually check out into a new worktree) before creating the worktree on disk.
/// Falls back to `project`'s working-tree `codeox.toml` when `HEAD` has no `codeox.toml`
/// (or no commits yet), while always validating working-tree `codeox.toml` syntax too.
pub(crate) fn parse_worktree_config_at_head(
    project: &Path,
) -> Result<Option<ParsedWorktreeConfig>, String> {
    let roots = resolve_repo_roots(project)?;
    let wt_doc = crate::worker_placement::document(&roots.canonical_workspace)?;
    let has_head = ox_worktree::sanitized_git(&roots.checkout_root)
        .args(["rev-parse", "--verify", "--quiet", "HEAD^{commit}"])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    if !has_head {
        let Some(doc) = wt_doc else {
            return Ok(None);
        };
        let (timeout_seconds, setup_hooks, cleanup_hooks) =
            parse_worktrees_from_doc(&doc, &roots.checkout_root)?;
        return Ok(Some(ParsedWorktreeConfig {
            canonical_repo: roots.canonical_repo,
            checkout_root: roots.checkout_root,
            timeout_seconds,
            setup_hooks,
            cleanup_hooks,
        }));
    }

    let head_doc = if let Some((mode, oid)) =
        git_head_tree_entry(&roots.checkout_root, Path::new("codeox.toml"))
        && (mode == "100644" || mode == "100755")
    {
        let (_, maybe_bytes) = git_blob_size_and_bytes(&roots.checkout_root, &oid)
            .ok_or("Cannot read codeox.toml from HEAD.")?;
        let bytes = maybe_bytes.ok_or("codeox.toml in HEAD is too large.")?;
        let text =
            String::from_utf8(bytes).map_err(|_| "codeox.toml in HEAD must be valid UTF-8.")?;
        Some(toml_edit::Document::parse(text).map_err(|_| {
            format!(
                "Invalid TOML in {}/codeox.toml (HEAD).",
                roots.checkout_root.display()
            )
        })?)
    } else {
        None
    };

    let Some(doc) = head_doc.or(wt_doc) else {
        return Ok(None);
    };
    let (timeout_seconds, setup_hooks, cleanup_hooks) =
        parse_worktrees_from_doc_at_git_head(&doc, &roots.checkout_root)?;
    Ok(Some(ParsedWorktreeConfig {
        canonical_repo: roots.canonical_repo,
        checkout_root: roots.checkout_root,
        timeout_seconds,
        setup_hooks,
        cleanup_hooks,
    }))
}

/// Parse `[actions.<name>]` from `checkout`'s nearest repository `codeox.toml`.
/// Returns `Ok(None)` when no `codeox.toml` exists (`NotFound`), `Err(...)` on
/// TOML syntax or `[actions]` validation errors.
pub(crate) fn parse_actions_config(checkout: &Path) -> Result<Option<ParsedActionsConfig>, String> {
    let roots = resolve_repo_roots(checkout)?;
    let Some(doc) = crate::worker_placement::document(&roots.canonical_workspace)? else {
        return Ok(None);
    };
    let actions = parse_actions_from_doc(&doc, &roots.checkout_root, &roots.canonical_workspace)?;
    Ok(Some(ParsedActionsConfig {
        canonical_repo: roots.canonical_repo,
        checkout_root: roots.checkout_root,
        canonical_workspace: roots.canonical_workspace,
        actions,
    }))
}

/// Parse both `[actions.<name>]` and `[worktrees]` from `checkout`'s nearest repository `codeox.toml`.
#[cfg(test)]
pub(crate) fn parse_repo_config(checkout: &Path) -> Result<ParsedRepoConfig, String> {
    let roots = resolve_repo_roots(checkout)?;
    let Some(doc) = crate::worker_placement::document(&roots.canonical_workspace)? else {
        return Ok(ParsedRepoConfig {
            actions: Vec::new(),
            worktree_timeout_seconds: None,
            setup_hooks: Vec::new(),
            cleanup_hooks: Vec::new(),
        });
    };
    let actions = parse_actions_from_doc(&doc, &roots.checkout_root, &roots.canonical_workspace)?;
    let (worktree_timeout_seconds, setup_hooks, cleanup_hooks) =
        parse_worktrees_from_doc(&doc, &roots.checkout_root)?;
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
    let Ok(roots) = resolve_repo_roots(first_folder) else {
        return (Vec::new(), None);
    };
    let canonical_repo = roots.canonical_repo;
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
    let exec_dir = verify_real_dir_canonical(worktree_path)?;
    // Re-verify every hook's v2 tree-bound SHA-256 against the exact target execution
    // directory right before spawning `/bin/sh` so a hook hashed against another checkout
    // or a checkout mutated mid-flight can NEVER execute unapproved code.
    let pre_exec_tree = snapshot_checkout_tree_digest(&exec_dir)?;
    for hook in hooks {
        let (actual_sha, _) = compute_hook_digest_with_tree(
            hook.kind,
            &exec_dir,
            &exec_dir,
            &hook.command,
            &pre_exec_tree,
        );
        if actual_sha != hook.sha256 {
            return Err(format!(
                "{} changed before execution in {} (expected SHA-256 {}, found {}). Re-run to review and approve the updated script.",
                hook.label,
                exec_dir.display(),
                hook.sha256,
                actual_sha
            ));
        }
    }
    let envs = [
        ("PATH", path_var),
        ("OX_WORKTREE_PATH", exec_dir.as_os_str()),
        ("OX_REPO_ROOT", canonical_repo.as_os_str()),
    ];
    for hook in hooks {
        let timeout = resolve_hook_timeout(hook.timeout_seconds, codex_home);
        let spec = to_subproc_command(&hook.command, path_var, &exec_dir)?;
        let out = subproc::run_optional_timeout(
            spec,
            &exec_dir,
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

/// Verify `path` is a registered linked (non-main) Git worktree of `project`'s repository
/// before reading `codeox.toml` or prompting/executing cleanup hooks in `path`.
pub(crate) fn validate_removable_worktree_target(
    project: &Path,
    path: &Path,
) -> Result<(), String> {
    let repo = ox_worktree::repo_root(project)?;
    let worktrees = ox_worktree::list(&repo)?;
    let Some(wt) = worktrees.iter().find(|w| w.path == path) else {
        return Err(format!(
            "{} is not a worktree of this repository.",
            path.display()
        ));
    };
    if wt.main {
        return Err("The repository's own checkout cannot be removed.".into());
    }
    Ok(())
}

/// Cleanly roll back a newly created worktree and its `ox/<slug>` branch when post-checkout
/// on-disk setup-hook verification detects an unapproved or invalid hook before execution.
pub(crate) fn rollback_created_worktree(
    project: &Path,
    path: &Path,
    branch: &str,
) -> Result<(), String> {
    let remove_err = crate::worktrees::remove(project, path, true).err();
    let branch_err = if !branch.is_empty() && branch.starts_with(ox_worktree::BRANCH_PREFIX) {
        delete_worktree_branch(project, branch).err()
    } else {
        None
    };
    match (remove_err, branch_err) {
        (None, None) => Ok(()),
        (Some(re), None) => Err(re),
        (None, Some(be)) => Err(be),
        (Some(re), Some(be)) => Err(format!("{re}; branch cleanup also failed: {be}")),
    }
}

fn delete_worktree_branch(project: &Path, branch: &str) -> Result<(), String> {
    let repo = ox_worktree::repo_root(project)?;
    let output = ox_worktree::sanitized_git(&repo)
        .args(["branch", "-D", branch])
        .output()
        .map_err(|e| format!("OX could not start git to delete branch {branch}: {e}"))?;
    if output.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    let detail = stderr
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("exit status non-zero");
    Err(format!("Git could not delete branch {branch}: {detail}"))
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
        let project_roots = resolve_repo_roots(project)?;
        if parsed.canonical_repo != project_roots.canonical_repo
            && !ox_desk_core::projects::contains(
                &project_roots.canonical_workspace,
                &parsed.canonical_workspace,
            )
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

    // Re-verify `exec_cwd` via `openat(O_NOFOLLOW | O_DIRECTORY)` AND re-hash referenced
    // scripts inside `parsed.checkout_root` right before spawning to prevent TOCTOU swaps.
    let (reverified_cwd, reverified_id) = resolve_contained_cwd_nofollow(
        &parsed.checkout_root,
        &parsed.canonical_workspace,
        action.cwd_rel.as_deref(),
    )?;
    if reverified_cwd != action.exec_cwd || reverified_id != action.expected_dir_id {
        return Err("Action working directory changed or was replaced by a symlink.".into());
    }
    let (reverified_sha, _) = compute_hook_digest(
        &action_kind,
        &parsed.checkout_root,
        &reverified_cwd,
        &action.command,
    )?;
    if reverified_sha != action.sha256 {
        return Err(
            "Action command or referenced script changed before execution; re-run to approve its updated SHA-256 digest."
                .into(),
        );
    }

    let timeout = resolve_hook_timeout(action.timeout_seconds, codex_home);
    let envs = [
        ("PATH", path_var),
        ("OX_WORKTREE_PATH", parsed.checkout_root.as_os_str()),
        ("OX_REPO_ROOT", parsed.canonical_repo.as_os_str()),
    ];
    let measure = crate::engine::evidence::Measurement::start(
        &parsed.checkout_root,
        crate::worktrees::GitDiffPolicy {
            state_dir: state_dir.to_owned(),
            codex_home: codex_home.map(Path::to_owned),
            allow_outside_workspace: false,
        },
        local_host.id.into(),
    );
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
    if let Some(m) = measure {
        let cmd = match &action.command {
            ProjectCommand::Single(s) => s.clone(),
            ProjectCommand::Argv(a) => a.join(" "),
        };
        m.finish(cmd, out.exit_code, output.as_deref().unwrap_or_default())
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

        // 4. Because `setup.sh` created `.hook-ran` inside `repo`, the workspace tree snapshot
        //    changed, so the stale pre-hook `action_sha` MUST now require fresh approval!
        let stale_outcome = execute_project_action(
            &repo,
            None,
            "test",
            false,
            Some(&action_sha),
            &state,
            Some(&codex),
            &path_var,
            &host_id,
            190,
            None,
        )
        .unwrap();
        let fresh_action_sha = match stale_outcome {
            ProjectActionOutcome::ApprovalRequired { prompt } => {
                assert_ne!(prompt.sha256, action_sha);
                prompt.sha256
            }
            other => {
                panic!(
                    "expected stale pre-tree-change action_sha to require approval, got {other:?}"
                )
            }
        };

        // Approve the updated tree-bound action SHA-256 inline and execute `test` (with `timeout_seconds = 0`).
        let outcome = execute_project_action(
            &repo,
            None,
            "test",
            false,
            Some(&fresh_action_sha),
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

    #[test]
    fn target_worktree_and_head_hook_hashing_never_trust_another_checkouts_scripts() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let repo = root.join("repo");
        let state = root.join("state");
        let codex = root.join("codex");
        fs::create_dir_all(repo.join("scripts")).unwrap();
        fs::create_dir_all(&state).unwrap();
        fs::create_dir_all(&codex).unwrap();

        let git = |dir: &Path, args: &[&str]| {
            let status = std::process::Command::new("git")
                .arg("-C")
                .arg(dir)
                .args(args)
                .status()
                .unwrap();
            assert!(status.success(), "git {args:?} failed");
        };
        git(&repo, &["init", "-q"]);
        git(&repo, &["config", "user.email", "test@ox.local"]);
        git(&repo, &["config", "user.name", "OX Test"]);

        fs::write(
            repo.join("codeox.toml"),
            r#"
[actions.check]
command = "./scripts/action.sh"

[worktrees]
setup = ["./scripts/setup.sh"]
cleanup = ["./scripts/cleanup.sh"]
"#,
        )
        .unwrap();
        crate::executable::write(&repo.join("scripts/setup.sh"), "#!/bin/sh\necho setup-v1\n");
        crate::executable::write(
            &repo.join("scripts/cleanup.sh"),
            "#!/bin/sh\necho cleanup-v1\n",
        );
        crate::executable::write(
            &repo.join("scripts/action.sh"),
            "#!/bin/sh\necho action-v1\n",
        );
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-q", "-m", "v1"]);

        let primary_wt = parse_worktree_config(&repo).unwrap().unwrap();
        let head_wt = parse_worktree_config_at_head(&repo).unwrap().unwrap();
        assert_eq!(
            primary_wt.setup_hooks[0].sha256,
            head_wt.setup_hooks[0].sha256
        );
        assert_eq!(
            primary_wt.cleanup_hooks[0].sha256,
            head_wt.cleanup_hooks[0].sha256
        );
        let primary_act = parse_actions_config(&repo).unwrap().unwrap();
        let v1_setup = primary_wt.setup_hooks[0].sha256.clone();
        let v1_cleanup = primary_wt.cleanup_hooks[0].sha256.clone();
        let v1_action = primary_act.actions[0].sha256.clone();

        approve_declared_repo_digests(
            &repo,
            &state,
            &[v1_setup.clone(), v1_cleanup.clone(), v1_action],
            100,
        )
        .unwrap();

        // Create a linked worktree: while clean at `HEAD`, its tree-bound digests match `v1` bit-for-bit.
        let created = ox_worktree::create(&repo, Some("untrusted")).unwrap();
        let wt_path = created.path;
        let clean_target_wt = parse_worktree_config_for_target(&repo, &wt_path)
            .unwrap()
            .unwrap();
        assert_eq!(clean_target_wt.setup_hooks[0].sha256, v1_setup);
        assert_eq!(clean_target_wt.cleanup_hooks[0].sha256, v1_cleanup);

        // Modify `scripts/cleanup.sh` & `scripts/action.sh` in `wt_path` to v2 while leaving `codeox.toml` unchanged!
        let sentinel = root.join("unapproved-v2-ran");
        crate::executable::write(
            &wt_path.join("scripts/cleanup.sh"),
            &format!("#!/bin/sh\ntouch '{}'\n", sentinel.display()),
        );
        crate::executable::write(
            &wt_path.join("scripts/action.sh"),
            &format!("#!/bin/sh\ntouch '{}'\n", sentinel.display()),
        );

        let target_wt = parse_worktree_config_for_target(&repo, &wt_path)
            .unwrap()
            .unwrap();
        assert_eq!(target_wt.canonical_repo, repo);
        assert_eq!(target_wt.checkout_root, wt_path);
        // Because `wt_path`'s full checkout snapshot tree changed, ALL v2 tree-bound digests in `wt_path` invalidate!
        assert_ne!(target_wt.setup_hooks[0].sha256, v1_setup);
        assert_ne!(target_wt.cleanup_hooks[0].sha256, v1_cleanup);
        let prompts = unapproved_worktree_prompts(
            &target_wt.cleanup_hooks,
            &target_wt.canonical_repo,
            &wt_path,
            &state,
            Some(&codex),
            &[],
        );
        assert_eq!(prompts.len(), 1);
        assert_eq!(prompts[0].cwd, wt_path);
        assert_eq!(prompts[0].sha256, target_wt.cleanup_hooks[0].sha256);

        // Even if a caller passed `primary_wt.cleanup_hooks` (v1) to `run_worktree_hooks(..., &wt_path)`,
        // `run_worktree_hooks` re-hashes against `wt_path` right before execution and refuses!
        let path_var = std::env::var_os("PATH").unwrap_or_default();
        let refused = run_worktree_hooks(
            &primary_wt.cleanup_hooks,
            &repo,
            &wt_path,
            &path_var,
            Some(&codex),
            None,
        )
        .unwrap_err();
        assert!(refused.contains("changed before execution"), "{refused}");
        assert!(!sentinel.exists());

        // `execute_project_action` with `checkout_override = Some(&wt_path)` hashes `wt_path`'s v2 script!
        let host_id = HostIdentity {
            id: "h1",
            name: "local",
            labels: &[],
        };
        let act_out = execute_project_action(
            &repo,
            Some(&wt_path),
            "check",
            false,
            None,
            &state,
            Some(&codex),
            &path_var,
            &host_id,
            200,
            None,
        )
        .unwrap();
        match act_out {
            ProjectActionOutcome::ApprovalRequired { prompt } => {
                assert_eq!(prompt.cwd, wt_path);
                assert_eq!(prompt.repo, repo);
            }
            other => panic!("expected ApprovalRequired for v2 action in worktree, got {other:?}"),
        }
        assert!(!sentinel.exists());

        // Commit v2 `scripts/setup.sh` to `HEAD` in `repo`, then overwrite `repo/scripts/setup.sh`
        // uncommitted in the working tree back to v1: `parse_worktree_config_at_head` MUST report v2!
        crate::executable::write(
            &repo.join("scripts/setup.sh"),
            "#!/bin/sh\necho setup-v2-in-head\n",
        );
        git(&repo, &["add", "scripts/setup.sh"]);
        git(&repo, &["commit", "-q", "-m", "setup-v2"]);
        crate::executable::write(&repo.join("scripts/setup.sh"), "#!/bin/sh\necho setup-v1\n");
        assert_eq!(
            parse_worktree_config(&repo).unwrap().unwrap().setup_hooks[0].sha256,
            v1_setup
        );
        let head_after = parse_worktree_config_at_head(&repo).unwrap().unwrap();
        assert_ne!(head_after.setup_hooks[0].sha256, v1_setup);
        assert_eq!(
            unapproved_worktree_prompts(
                &head_after.setup_hooks,
                &head_after.canonical_repo,
                &repo,
                &state,
                Some(&codex),
                &[],
            )
            .len(),
            1
        );
    }

    #[test]
    fn rollback_created_worktree_ignores_inherited_git_env_and_propagates_errors() {
        // Child subprocess mode: executes with inherited `GIT_*` env vars pointing at `decoy_repo`
        // so we test real process-level `GIT_*` sanitization without mutating env in the shared test binary.
        if std::env::var_os("OX_TEST_ROLLBACK_GIT_ENV_CHILD").is_some() {
            let target_repo = PathBuf::from(std::env::var_os("OX_TEST_TARGET_REPO").unwrap());
            let wt_path = PathBuf::from(std::env::var_os("OX_TEST_WT_PATH").unwrap());
            let branch = std::env::var("OX_TEST_BRANCH").unwrap();

            let roots = resolve_repo_roots(&target_repo).unwrap();
            assert_eq!(roots.canonical_repo, target_repo);
            assert_eq!(roots.checkout_root, target_repo);
            let head_cfg = parse_worktree_config_at_head(&target_repo)
                .unwrap()
                .unwrap();
            assert_eq!(
                head_cfg.setup_hooks[0].command.display_text(),
                "echo target"
            );

            rollback_created_worktree(&target_repo, &wt_path, &branch).unwrap();
            return;
        }

        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let target_repo = root.join("target-repo");
        let decoy_repo = root.join("decoy-repo");
        fs::create_dir_all(&target_repo).unwrap();
        fs::create_dir_all(&decoy_repo).unwrap();

        let git = |dir: &Path, args: &[&str]| {
            let out = ox_worktree::sanitized_git(dir).args(args).output().unwrap();
            assert!(
                out.status.success(),
                "git {args:?} in {} failed: {}",
                dir.display(),
                String::from_utf8_lossy(&out.stderr)
            );
        };
        let has_branch = |dir: &Path, branch: &str| -> bool {
            ox_worktree::sanitized_git(dir)
                .args([
                    "show-ref",
                    "--verify",
                    "--quiet",
                    &format!("refs/heads/{branch}"),
                ])
                .status()
                .unwrap()
                .success()
        };

        for (repo, hook_cmd) in [
            (&target_repo, "echo target"),
            (&decoy_repo, "echo decoy-wrong-repo"),
        ] {
            git(repo, &["init", "-q"]);
            git(repo, &["config", "user.email", "test@ox.local"]);
            git(repo, &["config", "user.name", "OX Test"]);
            fs::write(
                repo.join("codeox.toml"),
                format!("[worktrees]\nsetup = [{hook_cmd:?}]\n"),
            )
            .unwrap();
            git(repo, &["add", "codeox.toml"]);
            git(repo, &["commit", "-q", "-m", "init"]);
        }

        // Create worktree + `ox/poisoned` branch in `target_repo`, AND create a same-named
        // `ox/poisoned` branch in `decoy_repo`.
        let created = ox_worktree::create(&target_repo, Some("poisoned")).unwrap();
        assert_eq!(created.branch, "ox/poisoned");
        assert!(created.path.is_dir());
        assert!(has_branch(&target_repo, "ox/poisoned"));
        git(&decoy_repo, &["branch", "ox/poisoned"]);
        assert!(has_branch(&decoy_repo, "ox/poisoned"));

        // Run rollback in a child process with `GIT_DIR` and sibling `GIT_*` vars aimed at `decoy_repo`.
        let decoy_git = decoy_repo.join(".git");
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "repo_config::tests::rollback_created_worktree_ignores_inherited_git_env_and_propagates_errors",
                "--nocapture",
            ])
            .env("OX_TEST_ROLLBACK_GIT_ENV_CHILD", "1")
            .env("OX_TEST_TARGET_REPO", &target_repo)
            .env("OX_TEST_WT_PATH", &created.path)
            .env("OX_TEST_BRANCH", &created.branch)
            .env("GIT_DIR", &decoy_git)
            .env("GIT_WORK_TREE", &decoy_repo)
            .env("GIT_COMMON_DIR", &decoy_git)
            .env("GIT_INDEX_FILE", decoy_git.join("index"))
            .env("GIT_OBJECT_DIRECTORY", decoy_git.join("objects"))
            .env("GIT_ALTERNATE_OBJECT_DIRECTORIES", decoy_git.join("objects"))
            .env("GIT_SUPER_PREFIX", "sub/")
            .env("GIT_NAMESPACE", "poison")
            .output()
            .unwrap();
        assert!(
            child.status.success(),
            "child rollback failed:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&child.stdout),
            String::from_utf8_lossy(&child.stderr)
        );

        assert!(!created.path.exists(), "target worktree must be removed");
        assert_eq!(ox_worktree::list(&target_repo).unwrap().len(), 1);
        assert!(
            !has_branch(&target_repo, "ox/poisoned"),
            "target repo branch ox/poisoned must be deleted by rollback"
        );
        assert!(
            has_branch(&decoy_repo, "ox/poisoned"),
            "decoy repo branch ox/poisoned must remain completely untouched!"
        );

        // 2. When no new `ox/` branch was created (e.g. detached worktree with empty branch),
        //    rollback removes the worktree cleanly without failing on branch deletion.
        let detached_path = target_repo.join(".worktrees/detached-no-branch");
        git(
            &target_repo,
            &[
                "worktree",
                "add",
                "--detach",
                detached_path.to_str().unwrap(),
                "HEAD",
            ],
        );
        rollback_created_worktree(&target_repo, &detached_path, "").unwrap();
        assert!(!detached_path.exists());

        // 3. When worktree removal succeeds (`ox/missing-branch` does not exist), branch deletion
        //    failure is propagated rather than discarded.
        let detached_missing_branch = target_repo.join(".worktrees/detached-missing-branch");
        git(
            &target_repo,
            &[
                "worktree",
                "add",
                "--detach",
                detached_missing_branch.to_str().unwrap(),
                "HEAD",
            ],
        );
        let branch_only_err =
            rollback_created_worktree(&target_repo, &detached_missing_branch, "ox/missing-branch")
                .unwrap_err();
        assert!(!detached_missing_branch.exists());
        assert!(
            branch_only_err.contains("ox/missing-branch"),
            "expected branch deletion error, got: {branch_only_err}"
        );

        // 4. When worktree removal fails (path not registered), branch deletion is still attempted:
        //    - existing orphan `ox/orphan` branch is cleaned up while removal error is propagated;
        //    - missing `ox/also-missing` combines both removal and branch deletion errors.
        git(&target_repo, &["branch", "ox/orphan"]);
        let rem_only_err = rollback_created_worktree(
            &target_repo,
            &target_repo.join(".worktrees/not-a-worktree"),
            "ox/orphan",
        )
        .unwrap_err();
        assert!(
            !has_branch(&target_repo, "ox/orphan"),
            "orphan ox/orphan branch should still be cleaned up when worktree removal fails"
        );
        assert!(
            rem_only_err.contains("not a worktree"),
            "expected worktree removal error, got: {rem_only_err}"
        );

        let combined_err = rollback_created_worktree(
            &target_repo,
            &target_repo.join(".worktrees/not-a-worktree"),
            "ox/also-missing",
        )
        .unwrap_err();
        assert!(
            combined_err.contains("not a worktree")
                && combined_err.contains("branch cleanup also failed"),
            "expected combined worktree + branch error, got: {combined_err}"
        );
    }

    #[test]
    fn v2_tree_snapshot_catches_transitive_helpers_preserves_git_index_and_fails_closed_on_snapshot_error()
     {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let repo = root.join("repo");
        let state = root.join("state");
        let codex = root.join("codex");
        fs::create_dir_all(repo.join("scripts/lib")).unwrap();
        fs::create_dir_all(&state).unwrap();
        fs::create_dir_all(&codex).unwrap();

        let git = |dir: &Path, args: &[&str]| {
            let out = ox_worktree::sanitized_git(dir).args(args).output().unwrap();
            assert!(
                out.status.success(),
                "git {args:?} failed: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        };
        git(&repo, &["init", "-q"]);
        git(&repo, &["config", "user.email", "test@ox.local"]);
        git(&repo, &["config", "user.name", "OX Test"]);

        fs::write(
            repo.join("codeox.toml"),
            r#"
[actions.run]
command = "./scripts/entry.sh"

[worktrees]
setup = ["./scripts/setup.sh"]
cleanup = ["./scripts/cleanup.sh"]
"#,
        )
        .unwrap();
        crate::executable::write(
            &repo.join("scripts/entry.sh"),
            "#!/bin/sh\n. ./scripts/lib/helper.sh\n",
        );
        crate::executable::write(
            &repo.join("scripts/setup.sh"),
            "#!/bin/sh\n. ./scripts/lib/helper.sh\n",
        );
        crate::executable::write(
            &repo.join("scripts/cleanup.sh"),
            "#!/bin/sh\n. ./scripts/lib/helper.sh\n",
        );
        crate::executable::write(
            &repo.join("scripts/lib/helper.sh"),
            "#!/bin/sh\nprintf 'safe-v1'\n",
        );
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-q", "-m", "v1"]);

        // Capture real `.git/index` bytes before snapshotting to prove `.git/index` is NEVER touched.
        let real_index_path = repo.join(".git/index");
        let index_before = fs::read(&real_index_path).unwrap();

        let cmd = ProjectCommand::Single("./scripts/setup.sh".into());
        let (head_sha, _) = compute_hook_digest_at_git_head("worktree_setup", &repo, &cmd).unwrap();
        let (live_sha, _) = compute_hook_digest("worktree_setup", &repo, &repo, &cmd).unwrap();
        assert_eq!(
            head_sha, live_sha,
            "clean checkout v2 digest must match HEAD^{{tree}} digest bit-for-bit"
        );

        let act_v1 = parse_actions_config(&repo).unwrap().unwrap().actions[0]
            .sha256
            .clone();
        approve_declared_repo_digests(&repo, &state, &[live_sha.clone(), act_v1.clone()], 100)
            .unwrap();

        // Replace ONLY transitive `scripts/lib/helper.sh` (leaving `codeox.toml` and `scripts/*.sh` untouched!).
        let sentinel = root.join("transitive-action-ran");
        crate::executable::write(
            &repo.join("scripts/lib/helper.sh"),
            &format!("#!/bin/sh\ntouch '{}'\n", sentinel.display()),
        );

        let index_after = fs::read(&real_index_path).unwrap();
        assert_eq!(
            index_before, index_after,
            "compute_hook_digest must never mutate the real .git/index"
        );

        let (mutated_sha, _) = compute_hook_digest("worktree_setup", &repo, &repo, &cmd).unwrap();
        assert_ne!(
            mutated_sha, live_sha,
            "changing only transitive scripts/lib/helper.sh must change v2 hook digest"
        );
        assert_eq!(
            fs::read(&real_index_path).unwrap(),
            index_before,
            "snapshotting dirty working tree must still leave real .git/index byte-identical"
        );

        // `execute_project_action` must reject the prior approval when transitive `helper.sh` changed!
        let path_var = std::env::var_os("PATH").unwrap_or_default();
        let host_id = HostIdentity {
            id: "h1",
            name: "local",
            labels: &[],
        };
        match execute_project_action(
            &repo,
            None,
            "run",
            false,
            Some(&act_v1),
            &state,
            Some(&codex),
            &path_var,
            &host_id,
            200,
            None,
        )
        .unwrap()
        {
            ProjectActionOutcome::ApprovalRequired { prompt } => {
                assert_ne!(prompt.sha256, act_v1);
            }
            other => {
                panic!("expected ApprovalRequired after transitive helper swap, got {other:?}")
            }
        }
        assert!(!sentinel.exists());

        // Fail closed if `.git/HEAD` in a Git repository is corrupted (never fall back to empty/token-only digest!).
        let broken_repo = root.join("broken-git");
        fs::create_dir_all(&broken_repo).unwrap();
        git(&broken_repo, &["init", "-q"]);
        fs::write(
            broken_repo.join("codeox.toml"),
            "[actions.run]\ncommand = 'echo hi'\n",
        )
        .unwrap();
        fs::write(
            broken_repo.join(".git/HEAD"),
            "0000000000000000000000000000000000000000\n",
        )
        .unwrap();
        assert!(
            parse_actions_config(&broken_repo).is_err(),
            "corrupt Git repository must fail closed instead of falling back to unverified digest"
        );
    }
}
