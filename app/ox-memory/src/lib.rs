//! Fast, pure-Rust multi-host memory engine for OX.
//!
//! Stores concise, atomic memories (`routing_policy`, `preference`, `fact`) scoped to
//! `global`, `project:<canonical_id>`, or `host:<host_id>` with explicit sensitivity
//! boundaries (`public`, `private`, `local_only`).

mod search;
mod store;

pub use search::{DEFAULT_BRIEF_CHARS, RecallHit, RecallQuery, format_tier1_brief, rank_memories};
pub use store::{EditOutcome, MemoryStore, MergeStats, ReverifyOutcome, UpsertOutcome};

use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet, hash_map::RandomState},
    fmt,
    hash::BuildHasher,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

/// Model guidance shared by the MCP gateway and hosted first turns.
pub fn agent_guidance() -> &'static str {
    if std::env::var_os("OX_MEMORY_AUTO_LEARN").as_deref() == Some(std::ffi::OsStr::new("0")) {
        "Use recall_ox_memory for relevant saved context. Save to OX Memory only when the user asks."
    } else {
        "Use recall_ox_memory when saved context could guide the task. Use save_ox_memory as you learn lasting preferences from the user or verify reusable facts. Choose global for cross-project user preferences, project for repo conventions (set project_dir when working in another checkout), or host for machine facts. Pin only standing instructions needed at session start. Skip secrets, guesses and one-off task details."
    }
}

/// Model guidance for finding definitions in the current project on demand.
pub const ROUTINE_DISCOVERY_HINT: &str = "Use list_ox_routines to find routines for this project.";

/// Maximum characters allowed in a single memory entry.
pub const MAX_TEXT_CHARS: usize = 500;
/// Maximum number of tags stored on a single memory entry.
pub const MAX_TAGS: usize = 12;
/// Maximum characters allowed per tag.
pub const MAX_TAG_CHARS: usize = 32;
/// Maximum characters allowed in a provenance string (`source_run`, `verified_host`, `stale_reason`).
pub const MAX_PROVENANCE_CHARS: usize = 160;
/// Maximum characters allowed in `applies_to_capability`.
pub const MAX_CAPABILITY_CHARS: usize = 64;

/// Memory visibility and sync boundary.
///
/// Ordered from least sensitive to most sensitive so `entry.sensitivity <= ceiling`
/// safely gates both model injection and remote host synchronization.
#[derive(
    Clone, Copy, Debug, Default, Eq, PartialEq, Ord, PartialOrd, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum Sensitivity {
    /// Safe to inject into any provider route and sync across paired hosts.
    Public,
    /// Safe for trusted/private routes and paired hosts, excluded from public-only routes.
    #[default]
    Private,
    /// Strictly stays on this host; never synced to other hosts or sent to remote workers.
    LocalOnly,
}

impl Sensitivity {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Public => "public",
            Self::Private => "private",
            Self::LocalOnly => "local_only",
        }
    }

    pub fn parse(raw: &str) -> Result<Self, MemoryError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "public" => Ok(Self::Public),
            "private" => Ok(Self::Private),
            "local_only" | "local-only" | "local" => Ok(Self::LocalOnly),
            other => Err(MemoryError::InvalidInput(format!(
                "Unknown sensitivity '{other}'. Expected public, private, or local_only."
            ))),
        }
    }
}

impl fmt::Display for Sensitivity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Category of stored memory.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// Provider, model, or billing preference tied to data classes or tasks.
    RoutingPolicy,
    /// User workflow, coding style, or communication preference.
    Preference,
    /// Durable technical, repository, or environment fact.
    #[default]
    Fact,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::RoutingPolicy => "routing_policy",
            Self::Preference => "preference",
            Self::Fact => "fact",
        }
    }

    pub fn short_label(self) -> &'static str {
        match self {
            Self::RoutingPolicy => "policy",
            Self::Preference => "pref",
            Self::Fact => "fact",
        }
    }

    pub fn parse(raw: &str) -> Result<Self, MemoryError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "routing_policy" | "routing-policy" | "policy" | "routing" => Ok(Self::RoutingPolicy),
            "preference" | "pref" => Ok(Self::Preference),
            "fact" => Ok(Self::Fact),
            other => Err(MemoryError::InvalidInput(format!(
                "Unknown memory kind '{other}'. Expected routing_policy, preference, or fact."
            ))),
        }
    }
}

impl fmt::Display for Kind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Where a memory applies.
#[derive(Clone, Debug, Default, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(tag = "type", content = "value", rename_all = "snake_case")]
pub enum Scope {
    #[default]
    Global,
    Project(String),
    Host(String),
}

impl Scope {
    /// Whether a memory applies to the active session without searching other scopes.
    pub fn applies_to(&self, project: Option<&str>, host: Option<&str>) -> bool {
        match self {
            Self::Global => true,
            Self::Project(id) => project == Some(id),
            Self::Host(id) => host == Some(id),
        }
    }

    pub fn short_label(&self) -> &'static str {
        match self {
            Self::Global => "global",
            Self::Project(_) => "project",
            Self::Host(_) => "host",
        }
    }

    pub fn display_key(&self) -> String {
        match self {
            Self::Global => "global".to_string(),
            Self::Project(p) => format!("project:{p}"),
            Self::Host(h) => format!("host:{h}"),
        }
    }
}

impl fmt::Display for Scope {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.display_key())
    }
}

/// The outcome of an agent's memory call, safe to show with its session.
/// These variants carry counts and scope categories, without entry data.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum Receipt {
    Recalled { count: u8 },
    Saved { scope: ScopeKind },
    Updated { scope: ScopeKind },
    Deduplicated { scope: ScopeKind },
    Forgotten { scope: ScopeKind },
}

impl Receipt {
    pub fn label(self) -> String {
        match self {
            Self::Recalled { count: 0 } => "No eligible memories found".into(),
            Self::Recalled { count: 1 } => "Recalled 1 memory".into(),
            Self::Recalled { count } => format!("Recalled {count} memories"),
            Self::Saved { scope } => format!("Saved a {} memory", scope.label()),
            Self::Updated { scope } => format!("Updated a {} memory", scope.label()),
            Self::Deduplicated { scope } => format!("{} already saved", scope.memory_label()),
            Self::Forgotten { scope } => format!("Forgot a {} memory", scope.label()),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScopeKind {
    Global,
    Project,
    Host,
}

impl ScopeKind {
    fn label(self) -> &'static str {
        match self {
            Self::Global => "global",
            Self::Project => "project",
            Self::Host => "host",
        }
    }

    fn memory_label(self) -> &'static str {
        match self {
            Self::Global => "Global memory",
            Self::Project => "Project memory",
            Self::Host => "Host memory",
        }
    }
}

impl From<&Scope> for ScopeKind {
    fn from(scope: &Scope) -> Self {
        match scope {
            Scope::Global => Self::Global,
            Scope::Project(_) => Self::Project,
            Scope::Host(_) => Self::Host,
        }
    }
}

/// A single atomic memory record.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct MemoryEntry {
    pub id: String,
    pub scope: Scope,
    pub kind: Kind,
    #[serde(default)]
    pub sensitivity: Sensitivity,
    pub text: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    #[serde(default)]
    pub pin: bool,
    pub created_at_ms: u64,
    pub updated_at_ms: u64,
    pub source_host: String,
    /// Strictly increasing local change sequence assigned under the store write lock.
    #[serde(default)]
    pub seq: u64,
    #[serde(default, skip_serializing_if = "is_false")]
    pub deleted: bool,
    /// Optional run/session/turn identifier that produced or verified this memory.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_run: Option<String>,
    /// Unix timestamp (seconds) when this fact/policy was last verified.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verified_at: Option<i64>,
    /// Host ID or name where this memory was last verified.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verified_host: Option<String>,
    /// Optional host capability required for this memory to remain valid
    /// (e.g. `"ios-simulator"`, `"docker"`, `"codex"`, `"gpu"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub applies_to_capability: Option<String>,
    /// Why this memory is currently flagged stale, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stale_reason: Option<String>,
    /// Unix timestamp (seconds) when this memory became stale.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stale_since: Option<i64>,
    /// Explicit field-clear tombstones for provenance/freshness metadata
    /// (`"source_run"`, `"verified"`, `"applies_to_capability"`, `"stale"`) so peers can
    /// distinguish an explicit clear by a provenance-aware release from field omission by
    /// an older release.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub cleared_provenance: BTreeSet<String>,
    /// Unknown persisted fields from newer OX releases, preserved across rewrites and sync.
    #[serde(default, flatten, skip_serializing_if = "BTreeMap::is_empty")]
    pub extra: BTreeMap<String, serde_json::Value>,
}

impl MemoryEntry {
    /// This is the narrow project preference shape editable by a paired device.
    pub fn is_editable_project_preference(&self, project: &str, host: &str) -> bool {
        !self.deleted
            && matches!(&self.scope, Scope::Project(id) if id == project)
            && self.kind == Kind::Preference
            && self.sensitivity == Sensitivity::Private
            && self.source_host == host
    }

    /// Whether this entry currently carries or evaluates to a stale state.
    pub fn is_stale(&self, ctx: Option<&FreshnessContext>) -> bool {
        match ctx {
            Some(ctx) => evaluate_freshness(self, ctx).is_some(),
            None => self
                .stale_reason
                .as_deref()
                .is_some_and(|r| !r.trim().is_empty()),
        }
    }

    /// Return a read-projected copy with live capability / age staleness populated.
    pub fn with_evaluated_freshness(&self, ctx: &FreshnessContext) -> Self {
        let mut copy = self.clone();
        if let Some(reason) = evaluate_freshness(self, ctx)
            && copy
                .stale_reason
                .as_deref()
                .is_none_or(|r| r.trim().is_empty())
        {
            copy.stale_reason = Some(reason);
            copy.stale_since = Some(copy.stale_since.unwrap_or(ctx.now_secs));
        }
        copy
    }

    /// Explicitly clear named provenance/freshness fields and record field-level tombstones
    /// so peers know the clear was intentional rather than omitted by an older OX release.
    pub fn clear_provenance_fields(&mut self, fields: &[&str]) {
        for &field in fields {
            match field {
                "source_run" => {
                    self.source_run = None;
                    self.cleared_provenance.insert("source_run".into());
                }
                "verified" | "verified_at" | "verified_host" => {
                    self.verified_at = None;
                    self.verified_host = None;
                    self.cleared_provenance.insert("verified".into());
                }
                "applies_to_capability" => {
                    self.applies_to_capability = None;
                    self.cleared_provenance
                        .insert("applies_to_capability".into());
                }
                "stale" | "stale_reason" | "stale_since" => {
                    self.stale_reason = None;
                    self.stale_since = None;
                    self.cleared_provenance.insert("stale".into());
                }
                _ => {}
            }
        }
    }

    /// Clear all payload and provenance fields when tombstoning an entry.
    pub(crate) fn scrub_for_tombstone(&mut self) {
        self.deleted = true;
        self.pin = false;
        self.text.clear();
        self.tags.clear();
        self.source_run = None;
        self.verified_at = None;
        self.verified_host = None;
        self.applies_to_capability = None;
        self.stale_reason = None;
        self.stale_since = None;
        self.cleared_provenance.clear();
        self.extra.clear();
    }
}

/// Optional evidence and capability metadata attached when saving or updating a memory.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct MemoryProvenance {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_run: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verified_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verified_host: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub applies_to_capability: Option<String>,
}

impl MemoryProvenance {
    pub fn normalized(self) -> Self {
        Self {
            source_run: self
                .source_run
                .as_deref()
                .and_then(|s| normalize_provenance_field(s, MAX_PROVENANCE_CHARS)),
            verified_at: self.verified_at.filter(|ts| *ts > 0),
            verified_host: self
                .verified_host
                .as_deref()
                .and_then(|s| normalize_provenance_field(s, MAX_PROVENANCE_CHARS)),
            applies_to_capability: self
                .applies_to_capability
                .as_deref()
                .and_then(normalize_capability),
        }
    }
}

/// Inputs for evaluating whether a memory entry has become stale.
#[derive(Clone, Debug, Default)]
pub struct FreshnessContext {
    /// Active host identifier or display name.
    pub current_host: String,
    /// Normalized lowercase capability tags available on `current_host`.
    pub current_capabilities: BTreeSet<String>,
    /// Known capabilities for other linked hosts, keyed by lowercase host ID or name.
    pub known_host_capabilities: BTreeMap<String, BTreeSet<String>>,
    /// Optional user-configured max age in days (`0` = age expiry disabled by default).
    pub max_age_days: u64,
    /// Current wall-clock timestamp in Unix seconds.
    pub now_secs: i64,
}

impl FreshnessContext {
    /// Build a freshness context for `current_host` using local capability detection
    /// and `OX_MEMORY_STALE_DAYS` (default `0` = disabled).
    pub fn for_local_host(
        current_host: impl Into<String>,
        extra_capabilities: impl IntoIterator<Item = String>,
    ) -> Self {
        Self {
            current_host: current_host.into(),
            current_capabilities: detect_local_capabilities(extra_capabilities),
            known_host_capabilities: BTreeMap::new(),
            max_age_days: configured_stale_days(),
            now_secs: now_secs(),
        }
    }
}

/// Pure freshness evaluation for a memory entry.
///
/// Flags an entry stale when:
/// 1. It already carries an explicit `stale_reason` (e.g. a verified command/fact failed), OR
/// 2. Its `applies_to_capability` is missing on the applicable host, OR
/// 3. Optional `max_age_days` (`OX_MEMORY_STALE_DAYS`, default `0`) is exceeded.
pub fn evaluate_freshness(entry: &MemoryEntry, ctx: &FreshnessContext) -> Option<String> {
    if entry.deleted {
        return None;
    }
    if let Some(reason) = entry
        .stale_reason
        .as_deref()
        .map(str::trim)
        .filter(|r| !r.is_empty())
    {
        return Some(reason.to_owned());
    }
    if let Some(cap) = entry
        .applies_to_capability
        .as_deref()
        .and_then(normalize_capability)
    {
        let host_target = match &entry.scope {
            Scope::Host(h) if !h.trim().is_empty() => Some(h.trim()),
            _ => entry
                .verified_host
                .as_deref()
                .map(str::trim)
                .filter(|h| !h.is_empty()),
        };
        let current_trimmed = ctx.current_host.trim();
        let check_set: Option<(&str, &BTreeSet<String>)> = match host_target {
            Some(target)
                if !current_trimmed.is_empty() && target.eq_ignore_ascii_case(current_trimmed) =>
            {
                (!ctx.current_capabilities.is_empty())
                    .then_some((current_trimmed, &ctx.current_capabilities))
            }
            Some(target) => {
                if let Some(peer_caps) = ctx
                    .known_host_capabilities
                    .get(&target.to_ascii_lowercase())
                {
                    Some((target, peer_caps))
                } else if !matches!(entry.scope, Scope::Host(_))
                    && !ctx.current_capabilities.is_empty()
                {
                    let label = if current_trimmed.is_empty() {
                        "this host"
                    } else {
                        current_trimmed
                    };
                    Some((label, &ctx.current_capabilities))
                } else {
                    None
                }
            }
            None if !ctx.current_capabilities.is_empty() => {
                let label = if current_trimmed.is_empty() {
                    "this host"
                } else {
                    current_trimmed
                };
                Some((label, &ctx.current_capabilities))
            }
            None => None,
        };
        if let Some((host_label, caps)) = check_set
            && !capability_satisfied(&cap, caps)
        {
            return Some(format!(
                "Capability '{cap}' is no longer available on {host_label}."
            ));
        }
    }
    if ctx.max_age_days > 0 && ctx.now_secs > 0 {
        let basis_secs = entry
            .verified_at
            .filter(|ts| *ts > 0)
            .unwrap_or((entry.updated_at_ms / 1000) as i64);
        let age_secs = ctx.now_secs.saturating_sub(basis_secs);
        let max_secs = (ctx.max_age_days as i64).saturating_mul(86_400);
        if max_secs > 0 && age_secs > max_secs {
            return Some(format!("Not reverified in over {} days.", ctx.max_age_days));
        }
    }
    None
}

fn capability_satisfied(cap: &str, caps: &BTreeSet<String>) -> bool {
    if caps.contains(cap) {
        return true;
    }
    match cap {
        "antigravity" | "agy" => caps.contains("antigravity") || caps.contains("agy"),
        "ios-simulator" | "simulator" | "simctl" => {
            caps.contains("ios-simulator") || caps.contains("simctl")
        }
        "android" | "android-sdk" | "adb" => {
            caps.contains("android-sdk") || caps.contains("adb") || caps.contains("android")
        }
        _ => false,
    }
}

/// Optional user-configured memory staleness window in days (`OX_MEMORY_STALE_DAYS`).
/// Defaults to `0` (disabled) per `AGENTS.md`.
pub fn configured_stale_days() -> u64 {
    std::env::var("OX_MEMORY_STALE_DAYS")
        .ok()
        .and_then(|raw| raw.trim().parse::<u64>().ok())
        .unwrap_or(0)
}

/// Lightweight, non-blocking local capability inventory (OS, arch, GPU device presence,
/// and developer tools on `PATH` without spawning subprocesses).
pub fn detect_local_capabilities(extra: impl IntoIterator<Item = String>) -> BTreeSet<String> {
    let mut caps = BTreeSet::new();
    caps.insert(std::env::consts::OS.to_ascii_lowercase());
    caps.insert(std::env::consts::ARCH.to_ascii_lowercase());
    if cfg!(target_os = "macos")
        || Path::new("/dev/dri/renderD128").exists()
        || Path::new("/dev/nvidia0").exists()
    {
        caps.insert("gpu".into());
    }
    if cfg!(target_os = "macos")
        && Path::new("/usr/bin/xcrun").is_file()
        && (Path::new("/Applications/Xcode.app").exists()
            || Path::new("/Library/Developer/CommandLineTools").exists())
    {
        caps.insert("ios-simulator".into());
    }
    if let Some(path_var) = std::env::var_os("PATH") {
        let probes = [
            ("docker", "docker"),
            ("podman", "podman"),
            ("git", "git"),
            ("gh", "gh"),
            ("cargo", "cargo"),
            ("rustc", "rustc"),
            ("python3", "python3"),
            ("node", "node"),
            ("npm", "npm"),
            ("codex", "codex"),
            ("claude", "claude"),
            ("agy", "antigravity"),
            ("agy", "agy"),
            ("opencode", "opencode"),
            ("oxa", "oxa"),
            ("adb", "android-sdk"),
            ("sway", "sway"),
        ];
        let dirs: Vec<PathBuf> = std::env::split_paths(&path_var).collect();
        for (bin, cap) in probes {
            if dirs.iter().any(|dir| is_executable_file(&dir.join(bin))) {
                caps.insert(cap.into());
            }
        }
    }
    for item in extra {
        if let Some(norm) = normalize_capability(&item) {
            caps.insert(norm);
        }
    }
    caps
}

fn is_executable_file(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(path).is_ok_and(|m| m.is_file() && (m.permissions().mode() & 0o111 != 0))
    }
    #[cfg(not(unix))]
    {
        std::fs::metadata(path).is_ok_and(|m| m.is_file())
    }
}

/// Normalize a capability name (e.g. `"iOS Simulator"` -> `"ios-simulator"`).
pub fn normalize_capability(raw: &str) -> Option<String> {
    let mut out = String::new();
    let mut prev_sep = false;
    for ch in raw.trim().chars() {
        let lower = ch.to_ascii_lowercase();
        if lower.is_ascii_alphanumeric() || matches!(lower, '_' | '.' | ':' | '/') {
            out.push(lower);
            prev_sep = false;
        } else if (ch == '-' || ch.is_whitespace()) && !out.is_empty() && !prev_sep {
            out.push('-');
            prev_sep = true;
        }
        if out.len() >= MAX_CAPABILITY_CHARS {
            break;
        }
    }
    let trimmed = out.trim_matches('-');
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

/// Normalize a bounded single-line provenance field (`source_run`, `verified_host`, `stale_reason`).
pub fn normalize_provenance_field(raw: &str, max_chars: usize) -> Option<String> {
    let cleaned: String = raw
        .trim()
        .chars()
        .filter(|c| !c.is_control())
        .take(max_chars)
        .collect();
    let trimmed = cleaned.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

fn is_false(value: &bool) -> bool {
    !*value
}

/// Input payload for creating or updating a memory.
#[derive(Clone, Debug)]
pub struct NewMemory {
    pub id: Option<String>,
    pub scope: Scope,
    pub kind: Kind,
    pub sensitivity: Sensitivity,
    pub text: String,
    pub tags: Vec<String>,
    pub pin: bool,
    pub source_host: String,
}

/// Errors returned by memory operations.
#[derive(Debug)]
pub enum MemoryError {
    InvalidInput(String),
    NotFound(String),
    Io(std::io::Error),
    Serde(serde_json::Error),
}

impl fmt::Display for MemoryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidInput(msg) => f.write_str(msg),
            Self::NotFound(msg) => f.write_str(msg),
            Self::Io(err) => write!(f, "memory storage I/O error: {err}"),
            Self::Serde(err) => write!(f, "memory storage JSON error: {err}"),
        }
    }
}

impl std::error::Error for MemoryError {}

impl From<std::io::Error> for MemoryError {
    fn from(value: std::io::Error) -> Self {
        Self::Io(value)
    }
}

impl From<serde_json::Error> for MemoryError {
    fn from(value: serde_json::Error) -> Self {
        Self::Serde(value)
    }
}

/// Current wall-clock timestamp in milliseconds since UNIX epoch.
pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Current wall-clock timestamp in seconds since UNIX epoch.
pub fn now_secs() -> i64 {
    (now_ms() / 1000) as i64
}

/// Generate a collision-resistant 12-character lowercase hex identifier using OS-seeded hashing.
pub fn generate_id() -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(1);
    let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
    let state = RandomState::new();
    let hash = state.hash_one((now_ms(), std::process::id(), seq));
    format!("{:012x}", hash & 0x0000_ffff_ffff_ffff)
}

/// Normalize and validate memory text.
pub fn normalize_text(raw: &str) -> Result<String, MemoryError> {
    let collapsed = raw
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    if collapsed.is_empty() {
        return Err(MemoryError::InvalidInput(
            "Memory text cannot be empty.".to_string(),
        ));
    }
    if collapsed.chars().count() > MAX_TEXT_CHARS {
        return Err(MemoryError::InvalidInput(format!(
            "Memory text must be at most {MAX_TEXT_CHARS} characters; save concise atomic facts."
        )));
    }
    Ok(collapsed)
}

/// Normalize, deduplicate, and bound memory tags.
pub fn normalize_tags(tags: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for raw in tags {
        let tag = raw
            .trim()
            .to_ascii_lowercase()
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '/' | ':'))
            .take(MAX_TAG_CHARS)
            .collect::<String>();
        if !tag.is_empty() && !out.contains(&tag) {
            out.push(tag);
            if out.len() >= MAX_TAGS {
                break;
            }
        }
    }
    out
}

/// Resolve the default on-disk memory store path.
///
/// Precedence:
/// 1. `OX_MEMORY_PATH` (explicit file path, useful for tests or custom setups)
/// 2. `OX_HOST_STATE_DIR/memory.json` (aligns with `ox-host` state isolation)
/// 3. `$XDG_STATE_HOME/ox/host/memory.json` (or OS default state dir)
pub fn default_store_path() -> Result<PathBuf, MemoryError> {
    if let Some(path) = non_empty_env_path("OX_MEMORY_PATH") {
        return Ok(path);
    }
    if let Some(state_dir) = absolute_env_path("OX_HOST_STATE_DIR") {
        return Ok(state_dir.join("memory.json"));
    }
    let base = if let Some(xdg) = absolute_env_path("XDG_STATE_HOME") {
        xdg
    } else {
        let home = absolute_env_path("HOME").ok_or_else(|| {
            MemoryError::InvalidInput("Set HOME or OX_MEMORY_PATH to locate OX memory.".to_string())
        })?;
        if cfg!(target_os = "macos") {
            home.join("Library/Application Support")
        } else {
            home.join(".local/state")
        }
    };
    Ok(base.join("ox/host/memory.json"))
}

/// Resolve the memory store path for a given host state directory, honoring `OX_MEMORY_PATH`.
pub fn store_path_for(state_dir: &Path) -> PathBuf {
    non_empty_env_path("OX_MEMORY_PATH").unwrap_or_else(|| state_dir.join("memory.json"))
}

fn non_empty_env_path(key: &str) -> Option<PathBuf> {
    std::env::var_os(key)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

fn absolute_env_path(key: &str) -> Option<PathBuf> {
    non_empty_env_path(key).filter(|p| p.is_absolute())
}

/// Best-effort stable local host label for `source_host` when `ox-host` identity is not supplied.
pub fn default_host_id() -> String {
    if let Ok(explicit) = std::env::var("OX_HOST_ID") {
        let trimmed = explicit.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    if let Ok(store_path) = default_store_path()
        && let Some(dir) = store_path.parent()
        && let Ok(host_id) = std::fs::read_to_string(dir.join("host-id"))
    {
        let trimmed = host_id.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    if let Ok(hostname) = std::fs::read_to_string("/etc/hostname") {
        let trimmed = hostname.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    for key in ["HOSTNAME", "COMPUTERNAME"] {
        if let Ok(value) = std::env::var(key) {
            let trimmed = value.trim();
            if !trimmed.is_empty() {
                return trimmed.to_string();
            }
        }
    }
    "local".to_string()
}

/// Derive a cross-host stable canonical project identifier from a working directory.
///
/// If `cwd` is inside a git repository (including linked worktrees) with a configured
/// `origin` remote, returns the normalized remote slug (e.g. `github.com/oxstack/ox`)
/// so Linux, macOS, and worktree checkouts share the same project memory scope.
/// Otherwise falls back to the canonicalized repository root or `cwd`.
pub fn canonical_project_id(cwd: &Path) -> String {
    if let Some((repo_root, git_common_dir)) = find_git_dirs(cwd) {
        if let Some(remote) = read_git_origin_url(&git_common_dir)
            && let Some(normalized) = normalize_git_remote(&remote)
        {
            return normalized;
        }
        return std::fs::canonicalize(&repo_root)
            .unwrap_or(repo_root)
            .to_string_lossy()
            .into_owned();
    }
    std::fs::canonicalize(cwd)
        .unwrap_or_else(|_| cwd.to_path_buf())
        .to_string_lossy()
        .into_owned()
}

fn find_git_dirs(start: &Path) -> Option<(PathBuf, PathBuf)> {
    let mut dir = start.to_path_buf();
    loop {
        let dot_git = dir.join(".git");
        if dot_git.is_dir() && (dot_git.join("HEAD").is_file() || dot_git.join("config").is_file())
        {
            return Some((dir, dot_git));
        }
        if dot_git.is_file()
            && let Ok(contents) = std::fs::read_to_string(&dot_git)
            && let Some(raw_gitdir) = contents.lines().find_map(|line| {
                line.trim()
                    .strip_prefix("gitdir:")
                    .map(|rest| rest.trim().to_string())
            })
        {
            let gitdir = {
                let p = PathBuf::from(raw_gitdir);
                if p.is_absolute() { p } else { dir.join(p) }
            };
            let common = gitdir
                .join("commondir")
                .is_file()
                .then(|| std::fs::read_to_string(gitdir.join("commondir")).ok())
                .flatten()
                .map(|rel| {
                    let rel = rel.trim();
                    let p = PathBuf::from(rel);
                    if p.is_absolute() { p } else { gitdir.join(p) }
                })
                .unwrap_or(gitdir);
            return Some((dir, common));
        }
        if !dir.pop() {
            return None;
        }
    }
}

fn read_git_origin_url(git_common_dir: &Path) -> Option<String> {
    let config = std::fs::read_to_string(git_common_dir.join("config")).ok()?;
    let mut in_origin = false;
    for raw_line in config.lines() {
        let line = raw_line.trim();
        if line.starts_with('[') && line.ends_with(']') {
            in_origin = line.eq_ignore_ascii_case("[remote \"origin\"]");
            continue;
        }
        if in_origin
            && let Some((key, val)) = line.split_once('=')
            && key.trim().eq_ignore_ascii_case("url")
        {
            let url = val.trim();
            if !url.is_empty() {
                return Some(url.to_string());
            }
        }
    }
    None
}

/// Normalize SSH/HTTPS git remotes to a host/path slug (e.g. `github.com/oxstack/ox`).
pub fn normalize_git_remote(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return None;
    }
    let stripped = trimmed
        .strip_prefix("https://")
        .or_else(|| trimmed.strip_prefix("http://"))
        .or_else(|| trimmed.strip_prefix("ssh://"))
        .or_else(|| trimmed.strip_prefix("git://"));
    let host_and_path = if let Some(rest) = stripped {
        let rest = rest.split_once('@').map_or(rest, |(_, after)| after);
        rest.to_string()
    } else if let Some((left, right)) = trimmed.split_once(':') {
        // SCP-like syntax: git@github.com:org/repo.git
        let host = left.split_once('@').map_or(left, |(_, after)| after);
        format!("{host}/{right}")
    } else {
        return None;
    };
    let without_query = host_and_path
        .split(['?', '#'])
        .next()
        .unwrap_or(&host_and_path);
    let cleaned = without_query
        .trim_end_matches(".git")
        .trim_end_matches('/')
        .to_ascii_lowercase();
    (!cleaned.is_empty()).then_some(cleaned)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_common_git_remotes_to_same_slug() {
        assert_eq!(
            normalize_git_remote("git@github.com:oxstack/ox.git").as_deref(),
            Some("github.com/oxstack/ox")
        );
        assert_eq!(
            normalize_git_remote("https://github.com/oxstack/ox.git").as_deref(),
            Some("github.com/oxstack/ox")
        );
        assert_eq!(
            normalize_git_remote("https://user@github.com/OxStack/OX/").as_deref(),
            Some("github.com/oxstack/ox")
        );
        assert_eq!(
            normalize_git_remote("ssh://git@gitlab.com/team/sub/repo.git").as_deref(),
            Some("gitlab.com/team/sub/repo")
        );
    }

    #[test]
    fn sensitivity_ordering_is_monotonic() {
        assert!(Sensitivity::Public < Sensitivity::Private);
        assert!(Sensitivity::Private < Sensitivity::LocalOnly);
    }

    #[test]
    fn normalize_text_rejects_empty_and_overlong() {
        assert!(normalize_text("   \n\t  ").is_err());
        let long = "a".repeat(MAX_TEXT_CHARS + 1);
        assert!(normalize_text(&long).is_err());
        assert_eq!(
            normalize_text("  line one \n  line two ").unwrap(),
            "line one line two"
        );
    }

    #[test]
    fn canonical_project_id_ignores_empty_parent_dot_git_directory() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir(root.path().join(".git")).unwrap();
        let a = root.path().join("alpha");
        let b = root.path().join("beta");
        std::fs::create_dir(&a).unwrap();
        std::fs::create_dir(&b).unwrap();
        assert_ne!(canonical_project_id(&a), canonical_project_id(&b));
    }

    #[test]
    fn canonical_project_id_resolves_linked_worktree_with_relative_commondir() {
        let root = tempfile::tempdir().unwrap();
        let main_repo = root.path().join("main-repo");
        let git_dir = main_repo.join(".git");
        let wt_git_dir = git_dir.join("worktrees/feature-wt");
        std::fs::create_dir_all(&wt_git_dir).unwrap();
        std::fs::write(git_dir.join("HEAD"), "ref: refs/heads/main\n").unwrap();
        std::fs::write(
            git_dir.join("config"),
            "[core]\n\trepositoryformatversion = 0\n[remote \"origin\"]\n\turl = git@github.com:OxStack/OX.git\n",
        )
        .unwrap();
        // Relative `commondir` inside `.git/worktrees/<name>`, matching `git worktree add`.
        std::fs::write(wt_git_dir.join("commondir"), "../..\n").unwrap();
        std::fs::write(wt_git_dir.join("HEAD"), "ref: refs/heads/feat\n").unwrap();

        let linked_wt = root.path().join("worktrees/feature-wt");
        let nested_dir = linked_wt.join("src/nested");
        std::fs::create_dir_all(&nested_dir).unwrap();
        // Relative `gitdir:` pointer from linked worktree back to main `.git/worktrees/feature-wt`.
        std::fs::write(
            linked_wt.join(".git"),
            "gitdir: ../../main-repo/.git/worktrees/feature-wt\n",
        )
        .unwrap();

        assert_eq!(canonical_project_id(&main_repo), "github.com/oxstack/ox");
        assert_eq!(canonical_project_id(&linked_wt), "github.com/oxstack/ox");
        assert_eq!(canonical_project_id(&nested_dir), "github.com/oxstack/ox");
    }

    #[test]
    fn freshness_evaluates_missing_capability_command_failure_and_optional_age() {
        let entry = MemoryEntry {
            id: "mem-sim".into(),
            scope: Scope::Project("github.com/oxstack/ox".into()),
            kind: Kind::Fact,
            sensitivity: Sensitivity::Private,
            text: "Run iOS simulator smoke tests via xcrun simctl.".into(),
            verified_at: Some(1_700_000_000),
            verified_host: Some("mac-studio".into()),
            applies_to_capability: Some("ios-simulator".into()),
            updated_at_ms: 1_700_000_000_000,
            source_host: "mac-studio".into(),
            ..Default::default()
        };

        let mut ctx = FreshnessContext {
            current_host: "linux-box".into(),
            current_capabilities: BTreeSet::from(["linux".into(), "docker".into()]),
            known_host_capabilities: BTreeMap::from([(
                "mac-studio".into(),
                BTreeSet::from(["macos".into(), "ios-simulator".into()]),
            )]),
            max_age_days: 0,
            now_secs: 1_800_000_000,
        };
        // Verified host still has ios-simulator and age expiry is disabled (0): fresh!
        assert_eq!(evaluate_freshness(&entry, &ctx), None);

        // Verified host loses ios-simulator: flagged stale!
        ctx.known_host_capabilities
            .insert("mac-studio".into(), BTreeSet::from(["macos".into()]));
        let reason = evaluate_freshness(&entry, &ctx).unwrap();
        assert!(reason.contains("ios-simulator"), "{reason}");

        // Restore capability, enable age expiry (30 days): flagged stale due to age!
        ctx.known_host_capabilities.insert(
            "mac-studio".into(),
            BTreeSet::from(["macos".into(), "ios-simulator".into()]),
        );
        ctx.max_age_days = 30;
        let age_reason = evaluate_freshness(&entry, &ctx).unwrap();
        assert!(age_reason.contains("30 days"), "{age_reason}");

        // Explicit command-failure stale reason always surfaces even when capability is present.
        ctx.max_age_days = 0;
        let mut failed = entry;
        failed.stale_reason = Some("Verification command `xcrun simctl list` exited 72.".into());
        assert_eq!(
            evaluate_freshness(&failed, &ctx).as_deref(),
            Some("Verification command `xcrun simctl list` exited 72.")
        );
    }

    #[test]
    fn legacy_json_and_unknown_future_fields_round_trip_cleanly() {
        let legacy = serde_json::json!({
            "id": "001122334455",
            "scope": {"type": "global"},
            "kind": "fact",
            "sensitivity": "private",
            "text": "Legacy memory without provenance.",
            "pin": true,
            "created_at_ms": 10,
            "updated_at_ms": 20,
            "source_host": "host-a",
            "seq": 3,
            "future_release_badge": {"tier": 2}
        });
        let parsed: MemoryEntry = serde_json::from_value(legacy).unwrap();
        assert_eq!(parsed.source_run, None);
        assert_eq!(parsed.applies_to_capability, None);
        assert_eq!(parsed.stale_reason, None);
        assert_eq!(
            parsed.extra.get("future_release_badge"),
            Some(&serde_json::json!({"tier": 2}))
        );
        let reencoded = serde_json::to_value(&parsed).unwrap();
        assert_eq!(
            reencoded["future_release_badge"],
            serde_json::json!({"tier": 2})
        );
        assert!(reencoded.get("source_run").is_none());
        assert!(reencoded.get("stale_reason").is_none());
    }
}
