//! Quota-reset auto-resume (`quota-resumes-v1.json`) and prompt-cache TTL idle compaction.
use ox_desk_core::{
    actions::Action,
    host_protocol::Scope,
    quota_resume::{
        CACHE_COMPACT_MIN_TOKENS, CACHE_TTL_SECS, CacheCompactionView, QuotaResumeState,
        QuotaResumeView,
    },
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::{
    collections::{HashMap, HashSet},
    fs, io,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
use uuid::Uuid;

pub(crate) const SIDECAR_FILE: &str = "quota-resumes-v1.json";
const SIDECAR_VERSION: u32 = 1;
const DELIVERY_RETRY_BACKOFF: Duration = Duration::from_secs(30);
/// `(busy, has_quota_error, prompt_tokens, cached_tokens, tracker_last_unix, supports_native_compact)`
pub(crate) type Wave2RowMeta = (bool, bool, Option<i64>, Option<i64>, Option<i64>, bool);

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct SidecarOnDisk {
    #[serde(default = "default_version")]
    version: u32,
    #[serde(default)]
    armed: Vec<Value>,
    #[serde(flatten)]
    extra: Map<String, Value>,
}

fn default_version() -> u32 {
    SIDECAR_VERSION
}

/// Durable delivery marker persisted BEFORE dispatching the resume prompt so an
/// interruption or cold-scope error never drops due items.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct PendingQuotaDelivery {
    pub delivery_id: String,
    pub started_at: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct StoredQuotaResume {
    pub scope: Scope,
    pub thread: String,
    pub resets_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_label: Option<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub harness: String,
    pub armed_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_delivery: Option<PendingQuotaDelivery>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl StoredQuotaResume {
    pub(crate) fn to_view(&self) -> QuotaResumeView {
        QuotaResumeView {
            state: QuotaResumeState::Armed,
            resets_at: self.resets_at,
            window_label: self.window_label.clone(),
            harness: self.harness.clone(),
            armed_at: Some(self.armed_at),
        }
    }
}

pub(crate) struct QuotaResumeStore {
    state_dir: PathBuf,
    version: u32,
    armed: HashMap<(Scope, String), StoredQuotaResume>,
    available: HashMap<(Scope, String), QuotaResumeView>,
    /// Dismissed available offers keyed by `(scope, thread, resets_at)` so dismissing
    /// doesn't immediately re-pop for the exact same exhausted window.
    dismissed: HashSet<(Scope, String, i64)>,
    retry_not_before: HashMap<(Scope, String), Instant>,
    preserved_entries: Vec<Value>,
    extra: Map<String, Value>,
    fenced_error: Option<String>,
}

impl QuotaResumeStore {
    pub(crate) fn open(state_dir: &Path) -> Self {
        let path = state_dir.join(SIDECAR_FILE);
        let (disk, fenced_error) = match fs::read(&path) {
            Ok(bytes) => match serde_json::from_slice::<SidecarOnDisk>(&bytes) {
                Ok(parsed) => (parsed, None),
                Err(err) => {
                    let msg = format!("Refusing to overwrite unreadable {}: {err}", path.display());
                    ox_host_service::errlog::record(&msg);
                    (SidecarOnDisk::default(), Some(msg))
                }
            },
            Err(e) if e.kind() == io::ErrorKind::NotFound => (SidecarOnDisk::default(), None),
            Err(e) => {
                let msg = format!("Could not read {}: {e}", path.display());
                ox_host_service::errlog::record(&msg);
                (SidecarOnDisk::default(), Some(msg))
            }
        };

        let mut armed = HashMap::new();
        let mut preserved_entries = Vec::new();
        for raw in disk.armed {
            match serde_json::from_value::<StoredQuotaResume>(raw.clone()) {
                Ok(entry) => {
                    armed.insert((entry.scope.clone(), entry.thread.clone()), entry);
                }
                Err(_) => preserved_entries.push(raw),
            }
        }
        Self {
            state_dir: state_dir.to_path_buf(),
            version: disk.version.max(SIDECAR_VERSION),
            armed,
            available: HashMap::new(),
            dismissed: HashSet::new(),
            retry_not_before: HashMap::new(),
            preserved_entries,
            extra: disk.extra,
            fenced_error,
        }
    }

    fn write_armed_to_disk(
        &self,
        armed_map: &HashMap<(Scope, String), StoredQuotaResume>,
    ) -> io::Result<()> {
        if let Some(reason) = &self.fenced_error {
            return Err(io::Error::other(reason.clone()));
        }
        let path = self.state_dir.join(SIDECAR_FILE);
        if armed_map.is_empty()
            && self.preserved_entries.is_empty()
            && self.extra.is_empty()
            && self.version <= SIDECAR_VERSION
        {
            match fs::remove_file(&path) {
                Ok(()) => return Ok(()),
                Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
                Err(e) => return Err(e),
            }
        }
        let mut sorted: Vec<&StoredQuotaResume> = armed_map.values().collect();
        sorted.sort_by(|a, b| {
            a.scope
                .project
                .cmp(&b.scope.project)
                .then_with(|| a.scope.route.label().cmp(&b.scope.route.label()))
                .then_with(|| a.thread.cmp(&b.thread))
        });
        let mut armed: Vec<Value> = Vec::with_capacity(sorted.len() + self.preserved_entries.len());
        for item in sorted {
            armed.push(serde_json::to_value(item).map_err(io::Error::other)?);
        }
        armed.extend(self.preserved_entries.iter().cloned());
        let disk = SidecarOnDisk {
            version: self.version.max(SIDECAR_VERSION),
            armed,
            extra: self.extra.clone(),
        };
        ox_desk_core::state_file::write_json(&path, &disk)
    }

    pub(crate) fn view_for(&self, scope: &Scope, thread: &str) -> Option<QuotaResumeView> {
        let key = (scope.clone(), thread.to_owned());
        if let Some(armed) = self.armed.get(&key) {
            return Some(armed.to_view());
        }
        self.available.get(&key).cloned()
    }

    pub(crate) fn update_available(
        &mut self,
        scope: &Scope,
        thread: &str,
        detected: Option<QuotaResumeView>,
    ) {
        let key = (scope.clone(), thread.to_owned());
        if self.armed.contains_key(&key) {
            return;
        }
        match detected {
            Some(offer)
                if !self.dismissed.contains(&(
                    scope.clone(),
                    thread.to_owned(),
                    offer.resets_at,
                )) =>
            {
                self.available.insert(key, offer);
            }
            _ => {
                self.available.remove(&key);
            }
        }
    }

    /// Arm auto-resume, persisting to disk BEFORE mutating in-memory state so a failed
    /// save never leaves memory inconsistent with disk.
    pub(crate) fn arm(
        &mut self,
        scope: Scope,
        thread: String,
        override_resets_at: Option<i64>,
        fallback_window: Option<(i64, Option<String>)>,
        now_unix: i64,
    ) -> Result<QuotaResumeView, String> {
        let key = (scope.clone(), thread.clone());
        let existing_avail = self.available.get(&key).cloned();
        let (resets_at, window_label) =
            if let Some(ts) = override_resets_at.filter(|&t| t > now_unix) {
                (
                    ts,
                    existing_avail
                        .and_then(|v| v.window_label)
                        .or_else(|| fallback_window.and_then(|(_, l)| l)),
                )
            } else if let Some(avail) = existing_avail.filter(|v| v.resets_at > now_unix) {
                (avail.resets_at, avail.window_label)
            } else if let Some((ts, label)) = fallback_window.filter(|(t, _)| *t > now_unix) {
                (ts, label)
            } else {
                return Err(
                    "No active subscription quota reset timestamp is known for this session."
                        .to_owned(),
                );
            };

        let preserved_extra = self
            .armed
            .get(&key)
            .map(|prev| prev.extra.clone())
            .unwrap_or_default();
        let stored = StoredQuotaResume {
            harness: scope.route.runtime.executable().to_owned(),
            scope,
            thread,
            resets_at,
            window_label,
            armed_at: now_unix,
            pending_delivery: None,
            extra: preserved_extra,
        };
        let view = stored.to_view();
        let mut candidate = self.armed.clone();
        candidate.insert(key.clone(), stored);
        self.write_armed_to_disk(&candidate)
            .map_err(|e| e.to_string())?;

        self.armed = candidate;
        self.available.remove(&key);
        self.retry_not_before.remove(&key);
        Ok(view)
    }

    /// Cancel an armed or available offer, persisting disk removal BEFORE mutating memory.
    pub(crate) fn cancel(
        &mut self,
        scope: &Scope,
        thread: &str,
        mark_dismissed: bool,
    ) -> io::Result<bool> {
        let key = (scope.clone(), thread.to_owned());
        let mut changed = false;
        if let Some(existing) = self.armed.get(&key) {
            let resets_at = existing.resets_at;
            let mut candidate = self.armed.clone();
            candidate.remove(&key);
            self.write_armed_to_disk(&candidate)?;

            self.armed = candidate;
            self.retry_not_before.remove(&key);
            if mark_dismissed {
                self.dismissed
                    .insert((scope.clone(), thread.to_owned(), resets_at));
            }
            changed = true;
        }
        if let Some(avail) = self.available.remove(&key) {
            if mark_dismissed {
                self.dismissed
                    .insert((scope.clone(), thread.to_owned(), avail.resets_at));
            }
            changed = true;
        }
        Ok(changed)
    }

    pub(crate) fn next_deadline(&self, now_unix: i64, now_instant: Instant) -> Option<Instant> {
        self.armed
            .iter()
            .map(|(k, e)| {
                let wait_secs = e.resets_at.saturating_sub(now_unix).max(0) as u64;
                let due_at = now_instant + Duration::from_secs(wait_secs);
                match self.retry_not_before.get(k).copied() {
                    Some(backoff) if backoff > due_at => backoff,
                    _ => due_at,
                }
            })
            .min()
    }

    /// Transition all currently due armed entries into durable `pending_delivery` state
    /// with stable `delivery_id`s BEFORE any wake prompt is dispatched.
    pub(crate) fn prepare_due(
        &mut self,
        now_unix: i64,
        now_instant: Instant,
    ) -> io::Result<Vec<StoredQuotaResume>> {
        let mut due_keys: Vec<(Scope, String)> = self
            .armed
            .iter()
            .filter(|(k, e)| {
                e.resets_at <= now_unix
                    && self
                        .retry_not_before
                        .get(*k)
                        .is_none_or(|&not_before| now_instant >= not_before)
            })
            .map(|(k, _)| k.clone())
            .collect();
        if due_keys.is_empty() {
            return Ok(Vec::new());
        }
        due_keys.sort_by(|a, b| {
            a.0.project
                .cmp(&b.0.project)
                .then_with(|| a.0.route.label().cmp(&b.0.route.label()))
                .then_with(|| a.1.cmp(&b.1))
        });

        let mut candidate = self.armed.clone();
        let mut dirty = false;
        let mut out = Vec::with_capacity(due_keys.len());
        for key in &due_keys {
            if let Some(entry) = candidate.get_mut(key) {
                if entry.pending_delivery.is_none() {
                    entry.pending_delivery = Some(PendingQuotaDelivery {
                        delivery_id: format!(
                            "quota-resume:{}:{}:{}",
                            entry.armed_at,
                            entry.resets_at,
                            Uuid::new_v4()
                        ),
                        started_at: now_unix,
                    });
                    dirty = true;
                }
                out.push(entry.clone());
            }
        }
        if dirty {
            self.write_armed_to_disk(&candidate)?;
            self.armed = candidate;
        }
        Ok(out)
    }

    /// Clear a single entry AFTER its resume notice has been durably committed to the ledger.
    pub(crate) fn complete_delivery(
        &mut self,
        scope: &Scope,
        thread: &str,
        delivery_id: &str,
    ) -> io::Result<bool> {
        let key = (scope.clone(), thread.to_owned());
        let Some(existing) = self.armed.get(&key) else {
            return Ok(false);
        };
        if existing
            .pending_delivery
            .as_ref()
            .is_none_or(|p| p.delivery_id != delivery_id)
        {
            return Ok(false);
        }
        let resets_at = existing.resets_at;
        let mut candidate = self.armed.clone();
        candidate.remove(&key);
        self.write_armed_to_disk(&candidate)?;

        self.armed = candidate;
        self.retry_not_before.remove(&key);
        self.dismissed
            .insert((scope.clone(), thread.to_owned(), resets_at));
        Ok(true)
    }

    pub(crate) fn defer_retry(&mut self, scope: &Scope, thread: &str, not_before: Instant) {
        self.retry_not_before
            .insert((scope.clone(), thread.to_owned()), not_before);
    }
}

fn merge_duplicate_quota_resume(
    ours: StoredQuotaResume,
    theirs: StoredQuotaResume,
) -> StoredQuotaResume {
    let rank = |e: &StoredQuotaResume| {
        (
            e.armed_at,
            u8::from(e.pending_delivery.is_some()),
            e.resets_at,
        )
    };
    let (mut winner, older) = if rank(&theirs) >= rank(&ours) {
        (theirs, ours)
    } else {
        (ours, theirs)
    };
    for (k, v) in older.extra {
        winner.extra.entry(k).or_insert(v);
    }
    winner
}

/// Merge `other/quota-resumes-v1.json` into `state/quota-resumes-v1.json` during dual-engine takeover.
pub(crate) fn absorb_sidecar(state: &Path, other: &Path) -> io::Result<()> {
    let other_path = other.join(SIDECAR_FILE);
    let theirs: SidecarOnDisk = match fs::File::open(&other_path) {
        Ok(f) => serde_json::from_reader(io::BufReader::new(f))
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    if theirs.armed.is_empty() && theirs.extra.is_empty() && theirs.version <= SIDECAR_VERSION {
        return Ok(());
    }
    let state_path = state.join(SIDECAR_FILE);
    let mut ours: SidecarOnDisk = match fs::File::open(&state_path) {
        Ok(f) => serde_json::from_reader(io::BufReader::new(f))
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?,
        Err(e) if e.kind() == io::ErrorKind::NotFound => SidecarOnDisk {
            version: SIDECAR_VERSION,
            armed: Vec::new(),
            extra: Map::new(),
        },
        Err(e) => return Err(e),
    };
    ours.version = ours.version.max(theirs.version).max(SIDECAR_VERSION);
    for (k, v) in theirs.extra {
        ours.extra.entry(k).or_insert(v);
    }

    let mut by_key: HashMap<(Scope, String), StoredQuotaResume> = HashMap::new();
    let mut preserved: Vec<Value> = Vec::new();
    for raw in ours.armed.drain(..) {
        match serde_json::from_value::<StoredQuotaResume>(raw.clone()) {
            Ok(item) => {
                by_key.insert((item.scope.clone(), item.thread.clone()), item);
            }
            Err(_) => preserved.push(raw),
        }
    }
    for raw in theirs.armed {
        match serde_json::from_value::<StoredQuotaResume>(raw.clone()) {
            Ok(item) => {
                let key = (item.scope.clone(), item.thread.clone());
                let merged = match by_key.remove(&key) {
                    Some(existing) => merge_duplicate_quota_resume(existing, item),
                    None => item,
                };
                by_key.insert(key, merged);
            }
            Err(_) => {
                if !preserved.contains(&raw) {
                    preserved.push(raw);
                }
            }
        }
    }

    let mut sorted: Vec<StoredQuotaResume> = by_key.into_values().collect();
    sorted.sort_by(|a, b| {
        a.scope
            .project
            .cmp(&b.scope.project)
            .then_with(|| a.scope.route.label().cmp(&b.scope.route.label()))
            .then_with(|| a.thread.cmp(&b.thread))
    });
    for item in sorted {
        ours.armed
            .push(serde_json::to_value(item).map_err(io::Error::other)?);
    }
    ours.armed.extend(preserved);
    ox_desk_core::state_file::write_json(&state_path, &ours)
}

/// Compute strictly prompt tokens (uncached input + cached input, never output or reasoning
/// output tokens) across Codex, Claude Code, Antigravity, and OpenCode `TokenCounts`.
pub(crate) fn prompt_tokens_of(counts: &ox_desk_core::usage::TokenCounts) -> i64 {
    if counts.total_tokens > 0 {
        let without_output = counts
            .total_tokens
            .saturating_sub(counts.output_tokens.max(0));
        let reasoning_excess = if counts.input_tokens > 0 {
            without_output
                .saturating_sub(counts.input_tokens.max(0))
                .min(counts.reasoning_output_tokens.max(0))
        } else {
            counts.reasoning_output_tokens.max(0)
        };
        without_output
            .saturating_sub(reasoning_excess)
            .max(counts.input_tokens)
            .max(counts.cached_input_tokens)
            .max(0)
    } else {
        counts.input_tokens.max(counts.cached_input_tokens).max(0)
    }
}

pub(crate) fn looks_like_quota_error(error_msg: &str) -> bool {
    let lower = error_msg.to_lowercase();
    if [
        "usage limit",
        "rate limit",
        "rate_limit",
        "quota",
        "too many requests",
        "limit reached",
        "hit your limit",
        "exceeded your current",
        "credit_balance_exhausted",
        "insufficient_quota",
    ]
    .iter()
    .any(|kw| lower.contains(kw))
    {
        return true;
    }
    // Match HTTP status 429 as a standalone token (`429`) without matching arbitrary substrings like `14290`.
    let has_429_token = lower
        .split(|c: char| !c.is_ascii_alphanumeric())
        .any(|tok| tok == "429");
    if has_429_token {
        return true;
    }
    // Only match reset phrasing when paired with explicit limit/try-again language (never bare "connection resets").
    (lower.contains("try again at") || lower.contains("try again in"))
        && (lower.contains("limit") || lower.contains("resets"))
}

impl super::Engine {
    pub(super) fn quota_resume_deadline(&self, now_unix: i64) -> Option<Instant> {
        if self.draining.is_some() || self.update_reserved() {
            return None;
        }
        self.quota_resumes.next_deadline(now_unix, Instant::now())
    }

    /// Find the active blocking subscription reset window `(resets_at, label)` for `scope`.
    pub(super) fn blocking_subscription_window(
        &self,
        scope: &Scope,
        store: &ox_desk_core::store::Store,
        has_quota_error: bool,
        now_unix: i64,
    ) -> Option<(i64, Option<String>)> {
        if scope.route.is_api() {
            return None;
        }
        // `(exhausted, near_exhausted, resets_at, label)`
        let mut candidates: Vec<(bool, bool, i64, Option<String>)> = Vec::new();

        // 1. Live scope `store.usage.limits`
        for limits in store.usage.limits.values() {
            let name = limits.limit_name.clone();
            for win in limits.windows() {
                if let Some(resets_at) = win.resets_at.filter(|&at| at > now_unix) {
                    let exhausted = win.used_percent >= 100;
                    let near_exhausted = win.used_percent >= 80;
                    if exhausted || has_quota_error {
                        candidates.push((exhausted, near_exhausted, resets_at, name.clone()));
                    }
                }
            }
        }

        // 2. Host-wide `self.subscription_limits` (`ReportedLimits`)
        let harness = scope.route.runtime.executable();
        if let Some(windows) = self.subscription_limits.current(now_unix).get(harness) {
            for win in windows {
                if let Some(resets_at) = win.resets_at.filter(|&at| at > now_unix) {
                    let rejected = win
                        .status
                        .as_deref()
                        .is_some_and(|s| s.contains("rejected"));
                    let pct = win.used_percent.unwrap_or(0);
                    let exhausted = rejected || pct >= 100;
                    let near_exhausted = exhausted || pct >= 80;
                    if exhausted || has_quota_error {
                        candidates.push((
                            exhausted,
                            near_exhausted,
                            resets_at,
                            Some(win.label.clone()),
                        ));
                    }
                }
            }
        }

        // Prefer explicitly exhausted (100% / rejected) windows first, then >=80% windows, then earliest reset.
        candidates.sort_by(|a, b| {
            b.0.cmp(&a.0)
                .then_with(|| b.1.cmp(&a.1))
                .then_with(|| a.2.cmp(&b.2))
        });
        candidates
            .into_iter()
            .next()
            .map(|(_, _, resets_at, label)| (resets_at, label))
    }

    pub(super) fn tick_quota_resumes(&mut self) -> io::Result<()> {
        if self.draining.is_some() || self.update_reserved() {
            return Ok(());
        }
        let now = super::now_unix();
        let due = self.quota_resumes.prepare_due(now, Instant::now())?;
        if due.is_empty() {
            return Ok(());
        }
        self.read_subscription_usage_if_due(false);
        for entry in due {
            let delivery_id = entry
                .pending_delivery
                .as_ref()
                .expect("prepare_due sets pending_delivery")
                .delivery_id
                .clone();
            match self.wake_session_advisory(
                &entry.scope,
                &entry.thread,
                "Continue from where the previous turn paused at the subscription usage limit."
                    .into(),
                Some(delivery_id.clone()),
            )? {
                super::pr_watch::WakeOutcome::Accepted => {
                    if let Some(live) = self.running.get_mut(&entry.scope) {
                        let _ = live
                            .store
                            .dispatch(Action::DismissError(entry.thread.clone()));
                    }
                    self.quota_resumes.complete_delivery(
                        &entry.scope,
                        &entry.thread,
                        &delivery_id,
                    )?;
                    self.refresh_session_quota_mark(&entry.scope, &entry.thread)?;
                }
                super::pr_watch::WakeOutcome::DeferredDrain => break,
                super::pr_watch::WakeOutcome::ScopeUnavailable(err) => {
                    ox_host_service::errlog::record(&format!(
                        "quota auto-resume deferred for {}: {err}",
                        entry.scope.project.display()
                    ));
                    self.quota_resumes.defer_retry(
                        &entry.scope,
                        &entry.thread,
                        Instant::now() + DELIVERY_RETRY_BACKOFF,
                    );
                }
            }
        }
        Ok(())
    }

    pub(super) fn refresh_session_quota_mark(
        &mut self,
        scope: &Scope,
        thread: &str,
    ) -> io::Result<()> {
        let mark_val = self
            .quota_resumes
            .view_for(scope, thread)
            .and_then(|v| serde_json::to_value(v).ok())
            .unwrap_or(Value::Null);
        if self.running.contains_key(scope) {
            self.process_scope(scope, vec![], true)?;
        } else if let Some(state) = self.cold.get_mut(scope)
            && let Some(row) = state.sessions.iter_mut().find(|r| r.id == thread)
        {
            if !row.detail.is_object() {
                row.detail = json!({});
            }
            if mark_val.is_null() {
                if let Some(obj) = row.detail.as_object_mut() {
                    obj.remove("quota_resume_state");
                }
            } else {
                row.detail["quota_resume_state"] = mark_val;
            }
            let updated = row.clone();
            self.broadcast(
                scope,
                vec![ox_desk_core::host_protocol::Change::Session { session: updated }],
            )?;
        }
        Ok(())
    }

    /// Decorate a single `SessionView` inside `host_project_rows` so `Store` diffing
    /// automatically emits `Change::Session` whenever `pr_watch_state`, `quota_resume_state`,
    /// or `cache_compaction` changes.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn project_wave2_row(
        scope: &Scope,
        row: &mut ox_desk_core::host_protocol::SessionView,
        pr_watches: &super::pr_watch::PrWatchStore,
        quota_resumes: &mut QuotaResumeStore,
        blocking_window_if_error: Option<(i64, Option<String>)>,
        blocking_window_exhausted: Option<(i64, Option<String>)>,
        thread_meta: Option<&Wave2RowMeta>,
    ) {
        let thread = row.id.clone();
        let pr_view = pr_watches.get(scope, &thread).cloned();

        let (busy, has_quota_err, prompt_tokens, cached_tokens, tracker_last_unix, native_compact) =
            thread_meta
                .copied()
                .unwrap_or((false, false, None, None, None, false));

        let detected_quota = if busy || scope.route.is_api() {
            None
        } else {
            let win = if has_quota_err {
                blocking_window_if_error
            } else {
                blocking_window_exhausted
            };
            win.and_then(|(resets_at, label)| {
                let has_turn = row.last_result().is_some() || has_quota_err;
                has_turn.then(|| QuotaResumeView {
                    state: QuotaResumeState::Available,
                    resets_at,
                    window_label: label,
                    harness: scope.route.runtime.executable().to_owned(),
                    armed_at: None,
                })
            })
        };
        quota_resumes.update_available(scope, &thread, detected_quota);
        let quota_view = quota_resumes.view_for(scope, &thread);

        let compaction_view = if !busy
            && row.parent.is_none()
            && row.detail["worker"] != true
            && let Some(ptok) = prompt_tokens.filter(|&p| p >= CACHE_COMPACT_MIN_TOKENS)
        {
            let last_active_at = row
                .last_result()
                .map(|r| r.completed_at)
                .filter(|&t| t > 0)
                .or_else(|| (row.updated_at > 0).then_some(row.updated_at))
                .or(tracker_last_unix)
                .unwrap_or(0);
            (last_active_at > 0).then(|| CacheCompactionView {
                prompt_tokens: ptok,
                cached_tokens: cached_tokens.unwrap_or(0).max(0),
                last_active_at,
                cache_expires_at: last_active_at + CACHE_TTL_SECS,
                supports_native_compact: native_compact,
            })
        } else {
            None
        };

        if pr_view.is_none() && quota_view.is_none() && compaction_view.is_none() {
            if let Some(obj) = row.detail.as_object_mut() {
                obj.remove("pr_watch_state");
                obj.remove("quota_resume_state");
                obj.remove("cache_compaction");
            }
            return;
        }
        if !row.detail.is_object() {
            row.detail = json!({});
        }
        let obj = row.detail.as_object_mut().expect("object");
        match pr_view.and_then(|v| serde_json::to_value(v).ok()) {
            Some(v) => {
                obj.insert("pr_watch_state".into(), v);
            }
            None => {
                obj.remove("pr_watch_state");
            }
        }
        match quota_view.and_then(|v| serde_json::to_value(v).ok()) {
            Some(v) => {
                obj.insert("quota_resume_state".into(), v);
            }
            None => {
                obj.remove("quota_resume_state");
            }
        }
        match compaction_view.and_then(|v| serde_json::to_value(v).ok()) {
            Some(v) => {
                obj.insert("cache_compaction".into(), v);
            }
            None => {
                obj.remove("cache_compaction");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ox_desk_core::{runtime::Route, usage::TokenCounts};

    #[test]
    fn quota_resume_arms_persists_prepares_due_recovers_and_preserves_unknown_sidecar_fields() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let state = root.join("state");
        let proj = root.join("proj");
        fs::create_dir_all(&state).unwrap();
        fs::create_dir_all(&proj).unwrap();

        let scope = Scope {
            project: proj,
            route: Route::CODEX_SUBSCRIPTION,
        };
        let mut store = QuotaResumeStore::open(&state);
        store.update_available(
            &scope,
            "t-quota",
            Some(QuotaResumeView {
                state: QuotaResumeState::Available,
                resets_at: 2000,
                window_label: Some("Session · 5h".into()),
                harness: "codex".into(),
                armed_at: None,
            }),
        );
        assert_eq!(
            store.view_for(&scope, "t-quota").unwrap().state,
            QuotaResumeState::Available
        );

        let armed = store
            .arm(scope.clone(), "t-quota".into(), None, None, 1500)
            .unwrap();
        assert!(armed.is_armed());
        assert_eq!(armed.resets_at, 2000);

        // Inject future version + unknown fields + unrecognized entry into quota-resumes-v1.json.
        let mut raw: Value =
            serde_json::from_slice(&fs::read(state.join(SIDECAR_FILE)).unwrap()).unwrap();
        raw["version"] = json!(3);
        raw["future_root"] = json!("ok");
        raw["armed"][0]["future_item"] = json!(99);
        raw["armed"]
            .as_array_mut()
            .unwrap()
            .push(json!({"future_variant_only": "keep-verbatim"}));
        fs::write(state.join(SIDECAR_FILE), serde_json::to_vec(&raw).unwrap()).unwrap();

        let mut reloaded = QuotaResumeStore::open(&state);
        assert!(reloaded.view_for(&scope, "t-quota").unwrap().is_armed());
        assert!(
            reloaded
                .prepare_due(1999, Instant::now())
                .unwrap()
                .is_empty()
        );

        // Re-arming t-quota preserves its unknown `future_item` field!
        reloaded
            .arm(scope.clone(), "t-quota".into(), Some(2005), None, 1550)
            .unwrap();

        // Arm a second thread.
        reloaded
            .arm(
                scope.clone(),
                "t-second".into(),
                Some(3000),
                Some((3000, Some("Weekly".into()))),
                1600,
            )
            .unwrap();

        // Transition 1: prepare_due persists `pending_delivery` BEFORE dispatch.
        let prepared = reloaded.prepare_due(2005, Instant::now()).unwrap();
        assert_eq!(prepared.len(), 1);
        assert_eq!(prepared[0].thread, "t-quota");
        let delivery_id = prepared[0]
            .pending_delivery
            .as_ref()
            .unwrap()
            .delivery_id
            .clone();

        // Simulate crash right after prepare_due (before complete_delivery):
        // reopening from disk retains t-quota with the exact same `delivery_id`!
        let mut after_crash = QuotaResumeStore::open(&state);
        let recovered = after_crash.prepare_due(2006, Instant::now()).unwrap();
        assert_eq!(recovered.len(), 1);
        assert_eq!(
            recovered[0].pending_delivery.as_ref().unwrap().delivery_id,
            delivery_id
        );

        // Transition 2: complete_delivery clears t-quota while keeping t-second, version=3,
        // unknown root fields, and unrecognized future entries intact!
        assert!(
            after_crash
                .complete_delivery(&scope, "t-quota", &delivery_id)
                .unwrap()
        );
        assert!(after_crash.view_for(&scope, "t-quota").is_none());
        assert!(after_crash.view_for(&scope, "t-second").is_some());

        let disk_after: Value =
            serde_json::from_slice(&fs::read(state.join(SIDECAR_FILE)).unwrap()).unwrap();
        assert_eq!(disk_after["version"], json!(3));
        assert_eq!(disk_after["future_root"], json!("ok"));
        assert!(
            disk_after["armed"]
                .as_array()
                .unwrap()
                .iter()
                .any(|e| e["future_variant_only"] == "keep-verbatim")
        );

        // Manual cancel removes t-second cleanly; file remains on disk because version=3 + extra + future entry!
        assert!(after_crash.cancel(&scope, "t-second", true).unwrap());
        assert!(after_crash.view_for(&scope, "t-second").is_none());
        assert!(state.join(SIDECAR_FILE).is_file());
    }

    #[test]
    fn failed_persistence_keeps_in_memory_quota_state_consistent_and_refuses_corrupt_overwrite() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let state = root.join("state");
        let proj = root.join("proj");
        fs::create_dir_all(&state).unwrap();
        fs::create_dir_all(&proj).unwrap();

        let scope = Scope {
            project: proj,
            route: Route::CODEX_SUBSCRIPTION,
        };

        // 1. Corrupt sidecar file is fenced, never overwritten with empty v1.
        fs::write(state.join(SIDECAR_FILE), b"{not-valid-json").unwrap();
        let mut corrupt_store = QuotaResumeStore::open(&state);
        assert!(
            corrupt_store
                .arm(scope.clone(), "t1".into(), Some(2000), None, 1000)
                .is_err()
        );
        assert!(corrupt_store.view_for(&scope, "t1").is_none());
        assert_eq!(
            fs::read(state.join(SIDECAR_FILE)).unwrap(),
            b"{not-valid-json"
        );
        fs::remove_file(state.join(SIDECAR_FILE)).unwrap();

        // 2. Disk write failure during `arm` keeps `Available` in memory; failure during `cancel` keeps `Armed`.
        let mut store = QuotaResumeStore::open(&state);
        store.update_available(
            &scope,
            "t1",
            Some(QuotaResumeView {
                state: QuotaResumeState::Available,
                resets_at: 2500,
                window_label: Some("5h".into()),
                harness: "codex".into(),
                armed_at: None,
            }),
        );

        // Replace `quota-resumes-v1.json` target path with a non-empty directory so atomic rename fails!
        let blocker_dir = state.join(SIDECAR_FILE);
        fs::create_dir_all(blocker_dir.join("child")).unwrap();
        assert!(
            store
                .arm(scope.clone(), "t1".into(), None, None, 1000)
                .is_err()
        );
        assert_eq!(
            store.view_for(&scope, "t1").unwrap().state,
            QuotaResumeState::Available,
            "failed arm save must not flip memory to Armed"
        );

        fs::remove_dir_all(&blocker_dir).unwrap();
        store
            .arm(scope.clone(), "t1".into(), None, None, 1000)
            .unwrap();
        assert!(store.view_for(&scope, "t1").unwrap().is_armed());

        // Now make state_dir read-only (`0500`) so `cancel` cannot write a temp file (if non-root).
        if unsafe { libc::geteuid() } != 0 {
            use std::os::unix::fs::PermissionsExt as _;
            fs::set_permissions(&state, fs::Permissions::from_mode(0o500)).unwrap();
            let res = store.cancel(&scope, "t1", true);
            fs::set_permissions(&state, fs::Permissions::from_mode(0o700)).unwrap();
            assert!(res.is_err());
            assert!(
                store.view_for(&scope, "t1").unwrap().is_armed(),
                "failed cancel save must preserve Armed state in memory matching disk"
            );
            let reloaded = QuotaResumeStore::open(&state);
            assert!(reloaded.view_for(&scope, "t1").unwrap().is_armed());
        }
    }

    #[test]
    fn absorb_reconciles_duplicate_quota_entries_by_revision_and_delivery_progress() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let primary = root.join("primary");
        let secondary = root.join("secondary");
        let proj = root.join("proj");
        fs::create_dir_all(&primary).unwrap();
        fs::create_dir_all(&secondary).unwrap();
        fs::create_dir_all(&proj).unwrap();

        let scope = Scope {
            project: proj,
            route: Route::CODEX_SUBSCRIPTION,
        };
        let mut p_store = QuotaResumeStore::open(&primary);
        p_store
            .arm(scope.clone(), "t-shared".into(), Some(2000), None, 1000)
            .unwrap();

        // Secondary re-armed later for a newer window and started delivery.
        let mut s_store = QuotaResumeStore::open(&secondary);
        s_store
            .arm(scope.clone(), "t-shared".into(), Some(3000), None, 1500)
            .unwrap();
        let due = s_store.prepare_due(3000, Instant::now()).unwrap();
        let expected_id = due[0]
            .pending_delivery
            .as_ref()
            .unwrap()
            .delivery_id
            .clone();

        absorb_sidecar(&primary, &secondary).unwrap();
        let mut merged = QuotaResumeStore::open(&primary);
        assert_eq!(merged.view_for(&scope, "t-shared").unwrap().resets_at, 3000);
        let merged_due = merged.prepare_due(3000, Instant::now()).unwrap();
        assert_eq!(
            merged_due[0].pending_delivery.as_ref().unwrap().delivery_id,
            expected_id
        );
    }

    #[test]
    fn quota_detector_and_prompt_tokens_exclude_false_positives_and_output_tokens() {
        assert!(!looks_like_quota_error("TCP connection resets by peer"));
        assert!(!looks_like_quota_error("test resets local fixture"));
        assert!(!looks_like_quota_error("failed on line 14290"));
        assert!(looks_like_quota_error("HTTP 429: Too Many Requests"));
        assert!(looks_like_quota_error(
            "You've hit your usage limit; try again at 4:00 PM"
        ));

        // 145k input + 10k output = 155k total -> prompt tokens is strictly 145k (< 150k threshold!).
        let codex_counts = TokenCounts {
            total_tokens: 155_000,
            input_tokens: 145_000,
            output_tokens: 10_000,
            cached_input_tokens: 120_000,
            reasoning_output_tokens: 4_000,
        };
        assert_eq!(prompt_tokens_of(&codex_counts), 145_000);

        // OpenCode counts: total = input(152_000) + output(2_000) + reasoning(1_000) = 155_000 -> 152_000.
        let opencode_counts = TokenCounts {
            total_tokens: 155_000,
            input_tokens: 152_000,
            output_tokens: 2_000,
            cached_input_tokens: 100_000,
            reasoning_output_tokens: 1_000,
        };
        assert_eq!(prompt_tokens_of(&opencode_counts), 152_000);

        // Antigravity history counts: input(40_000) + cached(115_000) + output(3_000) = 158_000 -> 155_000.
        let agy_counts = TokenCounts {
            total_tokens: 158_000,
            input_tokens: 40_000,
            output_tokens: 3_000,
            cached_input_tokens: 115_000,
            reasoning_output_tokens: 0,
        };
        assert_eq!(prompt_tokens_of(&agy_counts), 155_000);
    }
}
