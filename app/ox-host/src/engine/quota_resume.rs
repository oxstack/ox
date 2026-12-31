//! Quota-reset auto-resume (`quota-resumes-v1.json`) and prompt-cache TTL idle compaction.
use ox_desk_core::{
    actions::Action,
    host_protocol::Scope,
    quota_resume::{
        CACHE_COMPACT_MIN_TOKENS, CACHE_TTL_SECS, CacheCompactionView, QuotaResumeState,
        QuotaResumeView,
    },
    runtime::Runtime,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::{
    collections::{HashMap, HashSet},
    fs, io,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

pub(crate) const SIDECAR_FILE: &str = "quota-resumes-v1.json";
const SIDECAR_VERSION: u32 = 1;
pub(crate) type Wave2RowMeta = (bool, bool, Option<i64>, Option<i64>, Option<i64>);

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct SidecarOnDisk {
    #[serde(default = "default_version")]
    version: u32,
    #[serde(default)]
    armed: Vec<StoredQuotaResume>,
    #[serde(flatten)]
    extra: Map<String, Value>,
}

fn default_version() -> u32 {
    SIDECAR_VERSION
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
    armed: HashMap<(Scope, String), StoredQuotaResume>,
    available: HashMap<(Scope, String), QuotaResumeView>,
    /// Dismissed available offers keyed by `(scope, thread, resets_at)` so dismissing
    /// doesn't immediately re-pop for the exact same exhausted window.
    dismissed: HashSet<(Scope, String, i64)>,
    extra: Map<String, Value>,
}

impl QuotaResumeStore {
    pub(crate) fn open(state_dir: &Path) -> Self {
        let path = state_dir.join(SIDECAR_FILE);
        let disk: SidecarOnDisk = fs::read(&path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        let mut armed = HashMap::new();
        for entry in disk.armed {
            armed.insert((entry.scope.clone(), entry.thread.clone()), entry);
        }
        Self {
            state_dir: state_dir.to_path_buf(),
            armed,
            available: HashMap::new(),
            dismissed: HashSet::new(),
            extra: disk.extra,
        }
    }

    pub(crate) fn save(&self) -> io::Result<()> {
        let path = self.state_dir.join(SIDECAR_FILE);
        if self.armed.is_empty() && self.extra.is_empty() {
            match fs::remove_file(&path) {
                Ok(()) => return Ok(()),
                Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
                Err(e) => return Err(e),
            }
        }
        let mut armed: Vec<StoredQuotaResume> = self.armed.values().cloned().collect();
        armed.sort_by(|a, b| {
            a.scope
                .project
                .cmp(&b.scope.project)
                .then_with(|| a.scope.route.label().cmp(&b.scope.route.label()))
                .then_with(|| a.thread.cmp(&b.thread))
        });
        let disk = SidecarOnDisk {
            version: SIDECAR_VERSION,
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

    pub(crate) fn arm(
        &mut self,
        scope: Scope,
        thread: String,
        override_resets_at: Option<i64>,
        fallback_window: Option<(i64, Option<String>)>,
        now_unix: i64,
    ) -> Result<QuotaResumeView, String> {
        let key = (scope.clone(), thread.clone());
        let existing_avail = self.available.remove(&key);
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

        let stored = StoredQuotaResume {
            harness: scope.route.runtime.executable().to_owned(),
            scope,
            thread,
            resets_at,
            window_label,
            armed_at: now_unix,
            extra: Map::new(),
        };
        let view = stored.to_view();
        self.armed.insert(key, stored);
        self.save().map_err(|e| e.to_string())?;
        Ok(view)
    }

    pub(crate) fn cancel(
        &mut self,
        scope: &Scope,
        thread: &str,
        mark_dismissed: bool,
    ) -> io::Result<bool> {
        let key = (scope.clone(), thread.to_owned());
        let mut changed = false;
        if let Some(removed) = self.armed.remove(&key) {
            if mark_dismissed {
                self.dismissed
                    .insert((scope.clone(), thread.to_owned(), removed.resets_at));
            }
            self.save()?;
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

    pub(crate) fn next_deadline(&self, now_unix: i64) -> Option<Instant> {
        let earliest = self.armed.values().map(|e| e.resets_at).min()?;
        let wait_secs = earliest.saturating_sub(now_unix).max(0) as u64;
        Some(Instant::now() + Duration::from_secs(wait_secs))
    }

    pub(crate) fn take_due(&mut self, now_unix: i64) -> io::Result<Vec<StoredQuotaResume>> {
        let due_keys: Vec<(Scope, String)> = self
            .armed
            .iter()
            .filter(|(_, e)| e.resets_at <= now_unix)
            .map(|(k, _)| k.clone())
            .collect();
        if due_keys.is_empty() {
            return Ok(Vec::new());
        }
        let mut due = Vec::with_capacity(due_keys.len());
        for key in due_keys {
            if let Some(entry) = self.armed.remove(&key) {
                self.dismissed
                    .insert((entry.scope.clone(), entry.thread.clone(), entry.resets_at));
                due.push(entry);
            }
        }
        self.save()?;
        Ok(due)
    }
}

/// Merge `other/quota-resumes-v1.json` into `state/quota-resumes-v1.json` during dual-engine takeover.
pub(crate) fn absorb_sidecar(state: &Path, other: &Path) -> io::Result<()> {
    let other_path = other.join(SIDECAR_FILE);
    let theirs: SidecarOnDisk = match fs::File::open(&other_path) {
        Ok(f) => serde_json::from_reader(io::BufReader::new(f))?,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    if theirs.armed.is_empty() && theirs.extra.is_empty() {
        return Ok(());
    }
    let state_path = state.join(SIDECAR_FILE);
    let mut ours: SidecarOnDisk = match fs::File::open(&state_path) {
        Ok(f) => serde_json::from_reader(io::BufReader::new(f))?,
        Err(e) if e.kind() == io::ErrorKind::NotFound => SidecarOnDisk {
            version: SIDECAR_VERSION,
            armed: Vec::new(),
            extra: Map::new(),
        },
        Err(e) => return Err(e),
    };
    for (k, v) in theirs.extra {
        ours.extra.entry(k).or_insert(v);
    }
    for item in theirs.armed {
        if !ours
            .armed
            .iter()
            .any(|e| e.scope == item.scope && e.thread == item.thread)
        {
            ours.armed.push(item);
        }
    }
    ox_desk_core::state_file::write_json(&state_path, &ours)
}

pub(crate) fn looks_like_quota_error(error_msg: &str) -> bool {
    let lower = error_msg.to_lowercase();
    [
        "usage limit",
        "rate limit",
        "rate_limit",
        "quota",
        "too many requests",
        "429",
        "limit reached",
        "hit your limit",
        "exceeded your current",
        "try again at",
        "resets",
    ]
    .iter()
    .any(|kw| lower.contains(kw))
}

impl super::Engine {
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
        let mut candidates: Vec<(bool, i64, Option<String>)> = Vec::new();

        // 1. Live scope `store.usage.limits`
        for limits in store.usage.limits.values() {
            let name = limits.limit_name.clone();
            for win in limits.windows() {
                if let Some(resets_at) = win.resets_at.filter(|&at| at > now_unix) {
                    let exhausted = win.used_percent >= 100;
                    if exhausted || (has_quota_error && win.used_percent >= 80) || has_quota_error {
                        candidates.push((exhausted, resets_at, name.clone()));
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
                    let exhausted = rejected || win.used_percent.unwrap_or(0) >= 100;
                    if exhausted || has_quota_error {
                        candidates.push((exhausted, resets_at, Some(win.label.clone())));
                    }
                }
            }
        }

        // Prefer explicitly exhausted (100% / rejected) windows first, then earliest reset.
        candidates.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        candidates
            .into_iter()
            .next()
            .map(|(_, resets_at, label)| (resets_at, label))
    }

    pub(super) fn tick_quota_resumes(&mut self) -> io::Result<()> {
        if self.draining.is_some() || self.update_reserved() {
            return Ok(());
        }
        let now = super::now_unix();
        let due = self.quota_resumes.take_due(now)?;
        if due.is_empty() {
            return Ok(());
        }
        self.read_subscription_usage_if_due(false);
        for entry in due {
            if let Some(live) = self.running.get_mut(&entry.scope) {
                let _ = live
                    .store
                    .dispatch(Action::DismissError(entry.thread.clone()));
            }
            self.refresh_session_quota_mark(&entry.scope, &entry.thread)?;
            self.wake_session_advisory(
                &entry.scope,
                &entry.thread,
                "Continue from where the previous turn paused at the subscription usage limit."
                    .into(),
            )?;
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

        let (busy, has_quota_err, prompt_tokens, cached_tokens, tracker_last_unix) = thread_meta
            .copied()
            .unwrap_or((false, false, None, None, None));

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
                supports_native_compact: matches!(
                    scope.route.runtime,
                    Runtime::Codex | Runtime::Claude | Runtime::Antigravity
                ),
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
    use ox_desk_core::runtime::Route;

    #[test]
    fn quota_resume_arms_persists_cancels_and_preserves_unknown_sidecar_fields() {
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

        // Inject unknown fields into quota-resumes-v1.json and reload.
        let mut raw: Value =
            serde_json::from_slice(&fs::read(state.join(SIDECAR_FILE)).unwrap()).unwrap();
        raw["future_root"] = json!("ok");
        raw["armed"][0]["future_item"] = json!(99);
        fs::write(state.join(SIDECAR_FILE), serde_json::to_vec(&raw).unwrap()).unwrap();

        let mut reloaded = QuotaResumeStore::open(&state);
        assert!(reloaded.view_for(&scope, "t-quota").unwrap().is_armed());
        assert!(reloaded.take_due(1999).unwrap().is_empty());

        // Arm a second thread so the file remains on disk after t-quota fires, verifying unknown fields.
        reloaded
            .arm(
                scope.clone(),
                "t-second".into(),
                Some(3000),
                Some((3000, Some("Weekly".into()))),
                1600,
            )
            .unwrap();
        let due = reloaded.take_due(2000).unwrap();
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].thread, "t-quota");

        let disk_after: Value =
            serde_json::from_slice(&fs::read(state.join(SIDECAR_FILE)).unwrap()).unwrap();
        assert_eq!(disk_after["future_root"], json!("ok"));

        // Manual cancel removes t-second cleanly.
        assert!(reloaded.cancel(&scope, "t-second", true).unwrap());
        assert!(reloaded.view_for(&scope, "t-second").is_none());
    }
}
