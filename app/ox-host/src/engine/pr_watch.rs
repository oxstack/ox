//! Host-polled GitHub pull request watcher (`watch_ox_pr`) backed by local `gh`.
//!
//! Runs completely behind NAT without webhook ingress, stores active/paused watches
//! in a rollback-safe sidecar (`pr-watches-v1.json`) that preserves unknown versions,
//! top-level fields, per-watch fields, and unrecognized entries, deduplicates reported
//! events without FIFO churn, enforces a bounded wake cap, and never grants push or
//! merge authority to the woken session.
use crate::subproc::{self, SubprocCommand};
use ox_desk_core::{
    host_protocol::{Scope, Server},
    pr_watch::{
        DEFAULT_INTERVAL_SECS, DEFAULT_MAX_WAKES, PrFailedCheck, PrWatchCall, PrWatchSpec,
        PrWatchView, is_valid_github_repo, is_valid_pr_selector,
    },
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    ffi::{OsStr, OsString},
    fs, io,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

pub(crate) const SIDECAR_FILE: &str = "pr-watches-v1.json";
const SIDECAR_VERSION: u32 = 1;
const GH_TIMEOUT: Duration = Duration::from_secs(15);
const GH_INLINE_BUDGET: Duration = Duration::from_secs(10);
const GH_STDOUT_CAP: usize = 256 * 1024;
const GH_STDERR_CAP: usize = 16 * 1024;
const MAX_INLINE_COMMENT_PAGES: usize = 5;
const INLINE_COMMENTS_PER_PAGE: usize = 100;
const BASE_MAX_REPORTED_EVENTS: usize = 4096;
const HARD_MAX_REPORTED_EVENTS: usize = 16_384;
const WAKE_RETRY_BACKOFF: Duration = Duration::from_secs(30);

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct SidecarOnDisk {
    #[serde(default = "default_version")]
    version: u32,
    #[serde(default)]
    next_generation: u64,
    #[serde(default)]
    watches: Vec<Value>,
    #[serde(flatten)]
    extra: Map<String, Value>,
}

fn default_version() -> u32 {
    SIDECAR_VERSION
}

/// Durable pending wake delivery recorded before waking the owning session so
/// drain/update reservations, temporary missing project directories, or crashes
/// never silently drop a detected PR event or prematurely increment `wake_count`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct PendingPrWake {
    pub delivery_id: String,
    pub reasons: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub event_keys: Vec<String>,
    pub created_at: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct StoredPrWatch {
    pub scope: Scope,
    pub thread: String,
    #[serde(default)]
    pub generation: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selector: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo_override: Option<String>,
    pub interval_secs: u64,
    pub max_wakes: u32,
    #[serde(default)]
    pub wake_count: u32,
    #[serde(default)]
    pub watching: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paused_reason: Option<String>,
    #[serde(default)]
    pub was_in_merge_queue: bool,
    #[serde(default)]
    pub reported_events: VecDeque<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_wake: Option<PendingPrWake>,
    pub view: PrWatchView,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl StoredPrWatch {
    /// Record an event key with LRU refresh so active keys present in repeated
    /// snapshots stay at the tail and never suffer FIFO eviction churn.
    fn record_event_with_cap(&mut self, key: String, cap: usize) -> bool {
        if let Some(pos) = self
            .reported_events
            .iter()
            .position(|existing| existing == &key)
        {
            if let Some(existing) = self.reported_events.remove(pos) {
                self.reported_events.push_back(existing);
            }
            return false;
        }
        let effective_cap = cap.clamp(BASE_MAX_REPORTED_EVENTS, HARD_MAX_REPORTED_EVENTS);
        while self.reported_events.len() >= effective_cap {
            self.reported_events.pop_front();
        }
        self.reported_events.push_back(key);
        true
    }

    fn desired_event_cap(snapshot_events_len: usize) -> usize {
        snapshot_events_len
            .saturating_add(128)
            .clamp(BASE_MAX_REPORTED_EVENTS, HARD_MAX_REPORTED_EVENTS)
    }
}

/// Outcome of attempting to wake a cold or live session with an advisory message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum WakeOutcome {
    Accepted,
    DeferredDrain,
    ScopeUnavailable(String),
}

#[derive(Clone, Debug)]
struct PendingRegistration {
    generation: u64,
    selector_pr: Option<u64>,
    cancelled_prs: HashSet<u64>,
}

fn selector_pr_number(raw: &str) -> Option<u64> {
    let trimmed = raw.trim();
    if let Some(num) = trimmed.strip_prefix('#') {
        return num.parse::<u64>().ok().filter(|&n| n > 0);
    }
    if let Some(after_scheme) = trimmed
        .strip_prefix("https://")
        .or_else(|| trimmed.strip_prefix("http://"))
    {
        let path_part = after_scheme
            .split(['?', '#'])
            .next()
            .unwrap_or_default()
            .trim_end_matches('/');
        let parts: Vec<&str> = path_part.split('/').collect();
        if parts.len() == 5 && !parts[0].is_empty() && parts[3] == "pull" {
            return parts[4].parse::<u64>().ok().filter(|&n| n > 0);
        }
        return None;
    }
    if let Some((_, num_part)) = trimmed.split_once('#') {
        return num_part.parse::<u64>().ok().filter(|&n| n > 0);
    }
    if trimmed.bytes().all(|b| b.is_ascii_digit()) {
        return trimmed.parse::<u64>().ok().filter(|&n| n > 0);
    }
    None
}

/// Runtime state held by `Engine` for active PR watches.
pub(crate) struct PrWatchStore {
    state_dir: PathBuf,
    version: u32,
    next_generation: u64,
    entries: HashMap<(Scope, String), StoredPrWatch>,
    /// Latest expected generation per `(scope, thread)` so stale probes or polls
    /// after an `Unwatch` or newer `WatchPr` are discarded cleanly.
    target_generation: HashMap<(Scope, String), u64>,
    pending_registrations: HashMap<(Scope, String), PendingRegistration>,
    in_flight_registrations: usize,
    next_poll: HashMap<(Scope, String), Instant>,
    wake_retry_not_before: HashMap<(Scope, String), Instant>,
    polling_in_flight: bool,
    preserved_watches: Vec<Value>,
    extra: Map<String, Value>,
    fenced_error: Option<String>,
}

impl PrWatchStore {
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

        let now = Instant::now();
        let mut entries = HashMap::new();
        let mut target_generation = HashMap::new();
        let mut next_poll = HashMap::new();
        let mut preserved_watches = Vec::new();
        let mut max_gen = disk.next_generation;

        for raw in disk.watches {
            match serde_json::from_value::<StoredPrWatch>(raw.clone()) {
                Ok(mut watch) => {
                    if watch.generation == 0 {
                        max_gen = max_gen.saturating_add(1);
                        watch.generation = max_gen;
                    } else {
                        max_gen = max_gen.max(watch.generation);
                    }
                    let key = (watch.scope.clone(), watch.thread.clone());
                    target_generation.insert(key.clone(), watch.generation);
                    if watch.watching {
                        // Stagger initial post-restart check slightly so boot stays instant.
                        next_poll.insert(key.clone(), now + Duration::from_secs(5));
                    }
                    entries.insert(key, watch);
                }
                Err(_) => preserved_watches.push(raw),
            }
        }

        Self {
            state_dir: state_dir.to_path_buf(),
            version: disk.version.max(SIDECAR_VERSION),
            next_generation: max_gen,
            entries,
            target_generation,
            pending_registrations: HashMap::new(),
            in_flight_registrations: 0,
            next_poll,
            wake_retry_not_before: HashMap::new(),
            polling_in_flight: false,
            preserved_watches,
            extra: disk.extra,
            fenced_error,
        }
    }

    fn write_entries_to_disk(
        &self,
        entries: &HashMap<(Scope, String), StoredPrWatch>,
        next_generation: u64,
    ) -> io::Result<()> {
        if let Some(reason) = &self.fenced_error {
            return Err(io::Error::other(reason.clone()));
        }
        let path = self.state_dir.join(SIDECAR_FILE);
        if entries.is_empty()
            && self.preserved_watches.is_empty()
            && self.extra.is_empty()
            && self.version <= SIDECAR_VERSION
        {
            match fs::remove_file(&path) {
                Ok(()) => return Ok(()),
                Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
                Err(e) => return Err(e),
            }
        }
        let mut sorted: Vec<&StoredPrWatch> = entries.values().collect();
        sorted.sort_by(|a, b| {
            a.scope
                .project
                .cmp(&b.scope.project)
                .then_with(|| a.scope.route.label().cmp(&b.scope.route.label()))
                .then_with(|| a.thread.cmp(&b.thread))
        });
        let mut watches: Vec<Value> =
            Vec::with_capacity(sorted.len() + self.preserved_watches.len());
        for w in sorted {
            watches.push(serde_json::to_value(w).map_err(io::Error::other)?);
        }
        watches.extend(self.preserved_watches.iter().cloned());
        let disk = SidecarOnDisk {
            version: self.version.max(SIDECAR_VERSION),
            next_generation,
            watches,
            extra: self.extra.clone(),
        };
        ox_desk_core::state_file::write_json(&path, &disk)
    }

    pub(crate) fn in_flight_registrations(&self) -> usize {
        self.in_flight_registrations
    }

    #[cfg(test)]
    pub(crate) fn begin_registration(&mut self, scope: &Scope, thread: &str) -> u64 {
        self.begin_registration_for(scope, thread, None)
    }

    pub(crate) fn begin_registration_for(
        &mut self,
        scope: &Scope,
        thread: &str,
        selector: Option<&str>,
    ) -> u64 {
        self.next_generation = self.next_generation.saturating_add(1);
        let generation = self.next_generation;
        let key = (scope.clone(), thread.to_owned());
        self.target_generation.insert(key.clone(), generation);
        self.pending_registrations.insert(
            key,
            PendingRegistration {
                generation,
                selector_pr: selector.and_then(selector_pr_number),
                cancelled_prs: HashSet::new(),
            },
        );
        self.in_flight_registrations = self.in_flight_registrations.saturating_add(1);
        generation
    }

    pub(crate) fn cancel_registration(&mut self, scope: &Scope, thread: &str, generation: u64) {
        self.in_flight_registrations = self.in_flight_registrations.saturating_sub(1);
        let key = (scope.clone(), thread.to_owned());
        if self
            .pending_registrations
            .get(&key)
            .is_some_and(|p| p.generation == generation)
        {
            self.pending_registrations.remove(&key);
        }
        if self.target_generation.get(&key).copied() == Some(generation) {
            if let Some(existing) = self.entries.get(&key) {
                self.target_generation.insert(key, existing.generation);
            } else {
                self.target_generation.remove(&key);
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn finish_registration(
        &mut self,
        scope: &Scope,
        thread: &str,
        generation: u64,
    ) -> bool {
        self.finish_registration_for(scope, thread, generation, None)
    }

    pub(crate) fn finish_registration_for(
        &mut self,
        scope: &Scope,
        thread: &str,
        generation: u64,
        resolved_pr: Option<u64>,
    ) -> bool {
        self.in_flight_registrations = self.in_flight_registrations.saturating_sub(1);
        let key = (scope.clone(), thread.to_owned());
        let cancelled_by_pr = self
            .pending_registrations
            .get(&key)
            .filter(|p| p.generation == generation)
            .is_some_and(|p| {
                resolved_pr.is_some_and(|pr| p.cancelled_prs.contains(&pr))
                    || (resolved_pr.is_none()
                        && !p.cancelled_prs.is_empty()
                        && p.selector_pr.is_none())
            });
        if self
            .pending_registrations
            .get(&key)
            .is_some_and(|p| p.generation == generation)
        {
            self.pending_registrations.remove(&key);
        }
        if self.target_generation.get(&key).copied() != Some(generation) {
            return false;
        }
        if cancelled_by_pr {
            if let Some(existing) = self.entries.get(&key) {
                self.target_generation.insert(key, existing.generation);
            } else {
                self.target_generation.remove(&key);
            }
            return false;
        }
        true
    }

    pub(crate) fn get(&self, scope: &Scope, thread: &str) -> Option<&PrWatchView> {
        self.entries
            .get(&(scope.clone(), thread.to_owned()))
            .map(|w| &w.view)
    }

    pub(crate) fn list_for_session(&self, scope: &Scope, thread: &str) -> Vec<PrWatchView> {
        self.get(scope, thread).cloned().into_iter().collect()
    }

    pub(crate) fn list_for_project(&self, project: &Path) -> Vec<PrWatchView> {
        self.entries
            .values()
            .filter(|w| ox_desk_core::projects::contains(project, &w.scope.project))
            .map(|w| w.view.clone())
            .collect()
    }

    pub(crate) fn next_deadline(&self, now: Instant) -> Option<Instant> {
        let pending_wake_at = self
            .entries
            .iter()
            .filter(|(_, w)| w.pending_wake.is_some())
            .map(|(k, _)| {
                self.wake_retry_not_before
                    .get(k)
                    .copied()
                    .filter(|&at| at > now)
                    .unwrap_or(now)
            })
            .min();

        let poll_at = if self.polling_in_flight {
            None
        } else {
            self.entries
                .iter()
                .filter(|(_, w)| w.watching)
                .filter_map(|(k, _)| self.next_poll.get(k).copied())
                .min()
        };

        match (pending_wake_at, poll_at) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        }
    }

    pub(crate) fn due_batch(&mut self, now: Instant) -> Vec<PollJob> {
        if self.polling_in_flight {
            return Vec::new();
        }
        let mut jobs = Vec::new();
        for (key, watch) in &self.entries {
            if !watch.watching {
                continue;
            }
            let due = self.next_poll.get(key).copied().unwrap_or(now);
            if due <= now {
                jobs.push(PollJob {
                    scope: key.0.clone(),
                    thread: key.1.clone(),
                    generation: watch.generation,
                    expected_repo: watch.view.repo.clone(),
                    expected_number: watch.view.number,
                    cwd: key.0.project.clone(),
                    selector: watch
                        .selector
                        .clone()
                        .or_else(|| (watch.view.number > 0).then(|| watch.view.number.to_string())),
                    repo_override: watch
                        .repo_override
                        .clone()
                        .or_else(|| (!watch.view.repo.is_empty()).then(|| watch.view.repo.clone())),
                });
            }
        }
        if !jobs.is_empty() {
            self.polling_in_flight = true;
        }
        jobs
    }

    pub(crate) fn upsert_from_probe(
        &mut self,
        scope: Scope,
        thread: String,
        generation: u64,
        spec: &PrWatchSpec,
        probe: GhPrSnapshot,
        now_unix: i64,
    ) -> io::Result<PrWatchView> {
        let key = (scope.clone(), thread.clone());
        let next_gen = self.next_generation.max(generation);
        let interval_secs = spec.normalized_interval();
        let max_wakes = spec.normalized_max_wakes();
        let cap = StoredPrWatch::desired_event_cap(probe.events.len());
        let terminal = matches!(probe.view.state.as_str(), "MERGED" | "CLOSED");
        let paused_reason = terminal.then(|| format!("PR {}", probe.view.state.to_lowercase()));

        let mut entry = match self.entries.get(&key).cloned() {
            Some(mut existing)
                if existing.view.number == probe.view.number
                    && (existing.view.repo.is_empty()
                        || probe.view.repo.is_empty()
                        || existing.view.repo.eq_ignore_ascii_case(&probe.view.repo)) =>
            {
                existing.generation = generation;
                existing.interval_secs = interval_secs;
                existing.max_wakes = max_wakes;
                if spec.reset_wakes || !existing.watching {
                    existing.wake_count = 0;
                    existing.paused_reason = paused_reason.clone();
                }
                existing.watching = !terminal && existing.wake_count < max_wakes;
                existing.selector = spec
                    .pr
                    .clone()
                    .or(existing.selector)
                    .or_else(|| Some(probe.view.number.to_string()));
                existing.repo_override = spec.repo.clone().or(existing.repo_override);
                existing.was_in_merge_queue = probe.in_merge_queue;
                for ev in probe.events {
                    existing.record_event_with_cap(ev.key, cap);
                }
                existing.view = probe.view;
                existing
            }
            maybe_prev => {
                let mut reported = VecDeque::with_capacity(probe.events.len().min(cap));
                let mut seen = HashSet::with_capacity(probe.events.len());
                for event in probe.events {
                    if seen.insert(event.key.clone()) {
                        if reported.len() >= cap {
                            reported.pop_front();
                        }
                        reported.push_back(event.key);
                    }
                }
                StoredPrWatch {
                    scope: scope.clone(),
                    thread: thread.clone(),
                    generation,
                    selector: spec
                        .pr
                        .clone()
                        .or_else(|| Some(probe.view.number.to_string())),
                    repo_override: spec.repo.clone(),
                    interval_secs,
                    max_wakes,
                    wake_count: 0,
                    watching: !terminal,
                    paused_reason,
                    was_in_merge_queue: probe.in_merge_queue,
                    reported_events: reported,
                    pending_wake: None,
                    view: probe.view,
                    extra: maybe_prev.map(|p| p.extra).unwrap_or_default(),
                }
            }
        };
        entry.view.watching = entry.watching;
        entry.view.paused_reason.clone_from(&entry.paused_reason);
        entry.view.wake_count = entry.wake_count;
        entry.view.max_wakes = entry.max_wakes;
        entry.view.interval_secs = entry.interval_secs;
        entry.view.last_checked_at = Some(now_unix);
        entry.view.last_error = None;

        let view = entry.view.clone();
        let mut candidate = self.entries.clone();
        candidate.insert(key.clone(), entry);
        self.write_entries_to_disk(&candidate, next_gen)?;

        self.next_generation = next_gen;
        self.target_generation.insert(key.clone(), generation);
        self.wake_retry_not_before.remove(&key);
        if view.watching {
            self.next_poll.insert(
                key.clone(),
                Instant::now() + Duration::from_secs(view.interval_secs),
            );
        } else {
            self.next_poll.remove(&key);
        }
        self.entries = candidate;
        Ok(view)
    }

    pub(crate) fn remove(
        &mut self,
        scope: &Scope,
        thread: &str,
        pr: Option<u64>,
    ) -> io::Result<bool> {
        let key = (scope.clone(), thread.to_owned());
        if pr == Some(0) {
            return Ok(false);
        }

        let existing_gen = self.entries.get(&key).map(|e| e.generation);
        let existing_matches = match (self.entries.get(&key), pr) {
            (Some(_), None) => true,
            (Some(existing), Some(target_pr)) => existing.view.number == target_pr,
            (None, _) => false,
        };

        let mut keep_pending_gen_after_remove = None;
        match pr {
            None => {
                if self.pending_registrations.contains_key(&key)
                    || (!existing_matches && self.target_generation.contains_key(&key))
                {
                    self.pending_registrations.remove(&key);
                    self.next_generation = self.next_generation.saturating_add(1);
                    self.target_generation.remove(&key);
                }
            }
            Some(target_pr) => {
                if let Some(pending) = self.pending_registrations.get(&key) {
                    match pending.selector_pr {
                        Some(sel_pr) if sel_pr == target_pr => {
                            self.pending_registrations.remove(&key);
                            self.next_generation = self.next_generation.saturating_add(1);
                            match (!existing_matches).then_some(existing_gen).flatten() {
                                Some(generation) => {
                                    self.target_generation.insert(key.clone(), generation);
                                }
                                None => {
                                    self.target_generation.remove(&key);
                                }
                            }
                        }
                        Some(_) => {
                            if existing_matches {
                                keep_pending_gen_after_remove = Some(pending.generation);
                            }
                        }
                        None => {
                            if let Some(p) = self.pending_registrations.get_mut(&key) {
                                p.cancelled_prs.insert(target_pr);
                                if existing_matches {
                                    keep_pending_gen_after_remove = Some(p.generation);
                                }
                            }
                        }
                    }
                }
            }
        }

        if !existing_matches {
            return Ok(false);
        }
        let next_gen = self.next_generation.saturating_add(1);
        let mut candidate = self.entries.clone();
        candidate.remove(&key);
        self.write_entries_to_disk(&candidate, next_gen)?;

        self.entries = candidate;
        self.next_generation = next_gen;
        match keep_pending_gen_after_remove {
            Some(generation) => {
                self.target_generation.insert(key.clone(), generation);
            }
            None => {
                self.target_generation.remove(&key);
            }
        }
        self.next_poll.remove(&key);
        self.wake_retry_not_before.remove(&key);
        Ok(true)
    }

    /// Apply background poll results, persisting any newly detected wake reasons into
    /// `pending_wake` BEFORE wake dispatch so drain/update or cold-scope errors never
    /// lose a wake or prematurely increment `wake_count`.
    pub(crate) fn apply_poll_results(
        &mut self,
        results: Vec<PollOutcome>,
        now_unix: i64,
    ) -> io::Result<Vec<(Scope, String)>> {
        self.polling_in_flight = false;
        let mut touched = Vec::new();
        let mut candidate = self.entries.clone();
        let mut next_polls: Vec<((Scope, String), Option<Instant>)> = Vec::new();
        let mut dirty = false;

        for outcome in results {
            let key = (outcome.scope.clone(), outcome.thread.clone());
            let Some(entry) = candidate.get_mut(&key) else {
                continue;
            };
            // Discard stale poll outcomes whose registration generation or PR identity no longer matches.
            if !entry.watching
                || entry.generation != outcome.generation
                || entry.view.number != outcome.expected_number
                || entry.view.repo != outcome.expected_repo
            {
                continue;
            }
            let mut schedule_next =
                Some(Instant::now() + Duration::from_secs(entry.interval_secs.max(60)));

            if let Ok(snap) = &outcome.snapshot {
                if snap.view.number != entry.view.number {
                    next_polls.push((key, schedule_next));
                    continue;
                }
                if !entry.view.repo.is_empty()
                    && !snap.view.repo.is_empty()
                    && !snap.view.repo.eq_ignore_ascii_case(&entry.view.repo)
                {
                    next_polls.push((key, schedule_next));
                    continue;
                }
            }

            match outcome.snapshot {
                Err(err) => {
                    entry.view.last_checked_at = Some(now_unix);
                    entry.view.last_error = Some(err);
                    dirty = true;
                    next_polls.push((key, schedule_next));
                    touched.push((outcome.scope, outcome.thread));
                }
                Ok(mut snap) => {
                    dirty = true;
                    let cap = StoredPrWatch::desired_event_cap(snap.events.len() + 1);
                    let mut new_reasons = Vec::new();
                    let mut new_event_keys = Vec::new();
                    if entry.was_in_merge_queue && !snap.in_merge_queue && snap.view.state == "OPEN"
                    {
                        let mq_key = format!("mq_ejected:{}", snap.head_oid);
                        if entry.record_event_with_cap(mq_key.clone(), cap) {
                            new_event_keys.push(mq_key);
                            new_reasons.push(format!(
                                "Ejected from the merge queue (merge state: {}).",
                                snap.view
                                    .merge_state_status
                                    .as_deref()
                                    .unwrap_or("not queued")
                            ));
                        }
                    }
                    entry.was_in_merge_queue = snap.in_merge_queue;

                    for ev in snap.events.drain(..) {
                        if entry.record_event_with_cap(ev.key.clone(), cap) {
                            new_event_keys.push(ev.key);
                            new_reasons.push(ev.summary);
                        }
                    }

                    if matches!(snap.view.state.as_str(), "MERGED" | "CLOSED") {
                        entry.watching = false;
                        entry.paused_reason =
                            Some(format!("PR {}", snap.view.state.to_lowercase()));
                        schedule_next = None;
                    }

                    if !new_reasons.is_empty() && entry.wake_count < entry.max_wakes {
                        match &mut entry.pending_wake {
                            Some(pending) => {
                                for r in new_reasons {
                                    if !pending.reasons.contains(&r) {
                                        pending.reasons.push(r);
                                    }
                                }
                                for ek in new_event_keys {
                                    if !pending.event_keys.contains(&ek) {
                                        pending.event_keys.push(ek);
                                    }
                                }
                            }
                            None => {
                                entry.pending_wake = Some(PendingPrWake {
                                    delivery_id: format!(
                                        "pr-wake:{}:{}:{}:{}",
                                        entry.generation,
                                        entry.view.repo,
                                        entry.view.number,
                                        entry.wake_count + 1
                                    ),
                                    reasons: new_reasons,
                                    event_keys: new_event_keys,
                                    created_at: now_unix,
                                });
                            }
                        }
                    }

                    snap.view.watching = entry.watching;
                    snap.view.paused_reason.clone_from(&entry.paused_reason);
                    snap.view.wake_count = entry.wake_count;
                    snap.view.max_wakes = entry.max_wakes;
                    snap.view.interval_secs = entry.interval_secs;
                    snap.view.last_checked_at = Some(now_unix);
                    snap.view.last_error = None;
                    entry.view = snap.view;

                    next_polls.push((key, schedule_next));
                    touched.push((outcome.scope, outcome.thread));
                }
            }
        }

        if dirty {
            self.write_entries_to_disk(&candidate, self.next_generation)?;
            self.entries = candidate;
        }
        for (key, maybe_at) in next_polls {
            match maybe_at {
                Some(at) => {
                    self.next_poll.insert(key, at);
                }
                None => {
                    self.next_poll.remove(&key);
                }
            }
        }
        Ok(touched)
    }

    pub(crate) fn pending_wakes_due(
        &self,
        now: Instant,
    ) -> Vec<(Scope, String, u64, String, String)> {
        let mut due = Vec::new();
        for (key, entry) in &self.entries {
            let Some(pending) = &entry.pending_wake else {
                continue;
            };
            if self
                .wake_retry_not_before
                .get(key)
                .is_some_and(|&not_before| now < not_before)
            {
                continue;
            }
            let next_wake_count = entry.wake_count.saturating_add(1);
            let will_pause_at_cap = next_wake_count >= entry.max_wakes;
            let prompt = format_wake_prompt(
                &entry.view,
                &pending.reasons,
                next_wake_count,
                entry.max_wakes,
                will_pause_at_cap,
            );
            due.push((
                key.0.clone(),
                key.1.clone(),
                entry.generation,
                pending.delivery_id.clone(),
                prompt,
            ));
        }
        due
    }

    pub(crate) fn complete_pending_wake(
        &mut self,
        scope: &Scope,
        thread: &str,
        generation: u64,
        delivery_id: &str,
    ) -> io::Result<bool> {
        let key = (scope.clone(), thread.to_owned());
        let Some(existing) = self.entries.get(&key) else {
            return Ok(false);
        };
        if existing.generation != generation
            || existing
                .pending_wake
                .as_ref()
                .is_none_or(|p| p.delivery_id != delivery_id)
        {
            return Ok(false);
        }
        let mut candidate = self.entries.clone();
        let entry = candidate.get_mut(&key).expect("checked");
        entry.pending_wake = None;
        if entry.wake_count < entry.max_wakes {
            entry.wake_count += 1;
        }
        let paused_at_cap = entry.wake_count >= entry.max_wakes;
        if paused_at_cap && entry.watching {
            entry.watching = false;
            entry.paused_reason = Some(format!(
                "Paused at {}/{} wakes",
                entry.wake_count, entry.max_wakes
            ));
        }
        entry.view.watching = entry.watching;
        entry.view.paused_reason.clone_from(&entry.paused_reason);
        entry.view.wake_count = entry.wake_count;
        entry.view.last_error = None;

        self.write_entries_to_disk(&candidate, self.next_generation)?;
        self.entries = candidate;
        self.wake_retry_not_before.remove(&key);
        if paused_at_cap {
            self.next_poll.remove(&key);
        }
        Ok(true)
    }

    pub(crate) fn record_wake_delivery_error(
        &mut self,
        scope: &Scope,
        thread: &str,
        generation: u64,
        error: String,
        now: Instant,
    ) -> io::Result<bool> {
        let key = (scope.clone(), thread.to_owned());
        let Some(existing) = self.entries.get(&key) else {
            return Ok(false);
        };
        if existing.generation != generation {
            return Ok(false);
        }
        self.wake_retry_not_before
            .insert(key.clone(), now + WAKE_RETRY_BACKOFF);
        if existing.view.last_error.as_deref() == Some(error.as_str()) {
            return Ok(false);
        }
        let mut candidate = self.entries.clone();
        if let Some(entry) = candidate.get_mut(&key) {
            entry.view.last_error = Some(error);
        }
        self.write_entries_to_disk(&candidate, self.next_generation)?;
        self.entries = candidate;
        Ok(true)
    }
}

fn merge_duplicate_watch(ours: StoredPrWatch, theirs: StoredPrWatch) -> StoredPrWatch {
    let rank = |w: &StoredPrWatch| {
        (
            w.generation,
            w.view.last_checked_at.unwrap_or(i64::MIN),
            w.wake_count,
            u8::from(w.pending_wake.is_some()),
            w.pending_wake.as_ref().map_or(0, |pw| pw.reasons.len()),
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
    if winner.view.number == older.view.number
        && (winner.view.repo.is_empty()
            || older.view.repo.is_empty()
            || winner.view.repo.eq_ignore_ascii_case(&older.view.repo))
    {
        if let Some(mut loser_pw) = older.pending_wake {
            let winner_already_had_pending_events = if !loser_pw.event_keys.is_empty() {
                loser_pw
                    .event_keys
                    .iter()
                    .all(|k| winner.reported_events.contains(k))
            } else {
                !older.reported_events.is_empty()
                    && older
                        .reported_events
                        .iter()
                        .all(|k| winner.reported_events.contains(k))
            };
            let completion_proven = winner.generation == older.generation
                && winner.wake_count > older.wake_count
                && winner_already_had_pending_events;

            if !completion_proven {
                match &mut winner.pending_wake {
                    None => {
                        if winner.wake_count > older.wake_count {
                            loser_pw.delivery_id = format!(
                                "pr-wake:{}:{}:{}:{}",
                                winner.generation,
                                winner.view.repo,
                                winner.view.number,
                                winner.wake_count + 1
                            );
                        }
                        winner.pending_wake = Some(loser_pw);
                    }
                    Some(win_pw) => {
                        let mut added_reason = false;
                        for r in loser_pw.reasons {
                            if !win_pw.reasons.contains(&r) {
                                win_pw.reasons.push(r);
                                added_reason = true;
                            }
                        }
                        for ek in loser_pw.event_keys {
                            if !win_pw.event_keys.contains(&ek) {
                                win_pw.event_keys.push(ek);
                            }
                        }
                        win_pw.created_at = win_pw.created_at.min(loser_pw.created_at);
                        if win_pw.delivery_id.is_empty() {
                            win_pw.delivery_id = loser_pw.delivery_id;
                        } else if added_reason {
                            win_pw.delivery_id =
                                format!("{}:m{}", win_pw.delivery_id, win_pw.reasons.len());
                        }
                    }
                }
            }
        }

        let cap = StoredPrWatch::desired_event_cap(
            winner.reported_events.len() + older.reported_events.len(),
        );
        for ev in older.reported_events {
            winner.record_event_with_cap(ev, cap);
        }
        winner.wake_count = winner.wake_count.max(older.wake_count);
        winner.view.wake_count = winner.wake_count;
        if winner.wake_count >= winner.max_wakes {
            winner.watching = false;
            winner.view.watching = false;
            if winner.paused_reason.is_none() {
                let reason = format!("Paused at {}/{} wakes", winner.wake_count, winner.max_wakes);
                winner.paused_reason = Some(reason.clone());
                winner.view.paused_reason = Some(reason);
            }
            winner.pending_wake = None;
        }
    }
    winner
}

/// Merge `other/pr-watches-v1.json` into `state/pr-watches-v1.json` during dual-engine takeover.
pub(crate) fn absorb_sidecar(state: &Path, other: &Path) -> io::Result<()> {
    let other_path = other.join(SIDECAR_FILE);
    let theirs: SidecarOnDisk = match fs::File::open(&other_path) {
        Ok(f) => serde_json::from_reader(io::BufReader::new(f))
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    if theirs.watches.is_empty()
        && theirs.extra.is_empty()
        && theirs.version <= SIDECAR_VERSION
        && theirs.next_generation == 0
    {
        return Ok(());
    }
    let state_path = state.join(SIDECAR_FILE);
    let mut ours: SidecarOnDisk = match fs::File::open(&state_path) {
        Ok(f) => serde_json::from_reader(io::BufReader::new(f))
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?,
        Err(e) if e.kind() == io::ErrorKind::NotFound => SidecarOnDisk {
            version: SIDECAR_VERSION,
            next_generation: 0,
            watches: Vec::new(),
            extra: Map::new(),
        },
        Err(e) => return Err(e),
    };

    ours.version = ours.version.max(theirs.version).max(SIDECAR_VERSION);
    ours.next_generation = ours.next_generation.max(theirs.next_generation);
    for (k, v) in theirs.extra {
        ours.extra.entry(k).or_insert(v);
    }

    let mut by_key: HashMap<(Scope, String), StoredPrWatch> = HashMap::new();
    let mut preserved: Vec<Value> = Vec::new();

    for raw in ours.watches.drain(..) {
        match serde_json::from_value::<StoredPrWatch>(raw.clone()) {
            Ok(w) => {
                ours.next_generation = ours.next_generation.max(w.generation);
                by_key.insert((w.scope.clone(), w.thread.clone()), w);
            }
            Err(_) => preserved.push(raw),
        }
    }
    for raw in theirs.watches {
        match serde_json::from_value::<StoredPrWatch>(raw.clone()) {
            Ok(w) => {
                ours.next_generation = ours.next_generation.max(w.generation);
                let key = (w.scope.clone(), w.thread.clone());
                let merged = match by_key.remove(&key) {
                    Some(existing) => merge_duplicate_watch(existing, w),
                    None => w,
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

    let mut sorted: Vec<StoredPrWatch> = by_key.into_values().collect();
    sorted.sort_by(|a, b| {
        a.scope
            .project
            .cmp(&b.scope.project)
            .then_with(|| a.scope.route.label().cmp(&b.scope.route.label()))
            .then_with(|| a.thread.cmp(&b.thread))
    });
    for w in sorted {
        ours.watches
            .push(serde_json::to_value(w).map_err(io::Error::other)?);
    }
    ours.watches.extend(preserved);
    ox_desk_core::state_file::write_json(&state_path, &ours)
}

#[derive(Clone, Debug)]
pub(crate) struct PollJob {
    pub scope: Scope,
    pub thread: String,
    pub generation: u64,
    pub expected_repo: String,
    pub expected_number: u64,
    pub cwd: PathBuf,
    pub selector: Option<String>,
    pub repo_override: Option<String>,
}

#[derive(Debug)]
pub(crate) struct PollOutcome {
    pub scope: Scope,
    pub thread: String,
    pub generation: u64,
    pub expected_repo: String,
    pub expected_number: u64,
    pub snapshot: Result<GhPrSnapshot, String>,
}

#[derive(Clone, Debug)]
pub(crate) struct DetectedPrEvent {
    pub key: String,
    pub summary: String,
}

#[derive(Clone, Debug)]
pub(crate) struct GhPrSnapshot {
    pub view: PrWatchView,
    pub head_oid: String,
    pub in_merge_queue: bool,
    pub events: Vec<DetectedPrEvent>,
}

pub(crate) fn format_investigate_prompt(view: &PrWatchView) -> String {
    let mut lines = vec![format!(
        "[OX PR Watch · #{}] Operator requested immediate investigation of PR #{} ({}) — {}.",
        view.number,
        view.number,
        if view.title.is_empty() {
            "untitled"
        } else {
            &view.title
        },
        if view.url.is_empty() {
            &view.repo
        } else {
            &view.url
        }
    )];
    lines.push(format!(
        "Current state: {} · checks: {}/{} passed ({} failed, {} pending){}",
        if view.state.is_empty() {
            "OPEN"
        } else {
            &view.state
        },
        view.checks_passed,
        view.checks_total,
        view.checks_failed,
        view.checks_pending,
        if view.has_conflict() {
            " · CONFLICTING"
        } else {
            ""
        }
    ));
    if !view.failed_checks.is_empty() {
        lines.push("Failing checks:".into());
        for fc in &view.failed_checks {
            match &fc.url {
                Some(url) => lines.push(format!("- {} ({}): {url}", fc.name, fc.conclusion)),
                None => lines.push(format!("- {} ({})", fc.name, fc.conclusion)),
            }
        }
    }
    if let Some(summary) = &view.latest_review_summary {
        lines.push(format!("Latest review/comment: {summary}"));
    }
    lines.push(
        "Inspect the failing logs, review comments, or conflict locally and prepare a fix or report findings. Note: PR watching is advisory only and never grants git push or PR merge permission."
            .into(),
    );
    lines.join("\n")
}

fn format_wake_prompt(
    view: &PrWatchView,
    reasons: &[String],
    wake_count: u32,
    max_wakes: u32,
    paused_at_cap: bool,
) -> String {
    let mut lines = vec![format!(
        "[OX PR Watch · #{} ({}/{})] Update on PR #{}{}: {}",
        view.number,
        wake_count,
        max_wakes,
        view.number,
        if view.title.is_empty() {
            String::new()
        } else {
            format!(" ({})", view.title)
        },
        view.url
    )];
    const MAX_SHOWN_REASONS: usize = 24;
    if reasons.len() <= MAX_SHOWN_REASONS {
        for reason in reasons {
            lines.push(format!("- {reason}"));
        }
    } else {
        let head = MAX_SHOWN_REASONS / 2;
        let tail = MAX_SHOWN_REASONS - head;
        for reason in &reasons[..head] {
            lines.push(format!("- {reason}"));
        }
        lines.push(format!(
            "- … ({} additional events omitted) …",
            reasons.len() - MAX_SHOWN_REASONS
        ));
        for reason in &reasons[reasons.len() - tail..] {
            lines.push(format!("- {reason}"));
        }
    }
    if paused_at_cap {
        lines.push(format!(
            "Automatic PR watching is now paused after reaching the {max_wakes}-wake limit (re-arm with watch_ox_pr reset_wakes=true or from the PR header card if needed)."
        ));
    }
    lines.push(
        "Advisory notification only: watching never grants git push or PR merge permission.".into(),
    );
    lines.join("\n")
}

/// Probe a pull request via local `gh pr view` (and bounded multi-page `gh api` for inline review comments).
pub(crate) fn probe_gh_pr(
    path_var: &OsStr,
    cwd: &Path,
    selector: Option<&str>,
    repo_override: Option<&str>,
) -> Result<GhPrSnapshot, String> {
    if let Some(sel) = selector.map(str::trim).filter(|s| !s.is_empty())
        && !is_valid_pr_selector(sel)
    {
        return Err(
            "Invalid pull request selector: provide a positive PR number, `owner/repo#number`, PR URL, or branch name without leading `-` or `..`."
                .into(),
        );
    }
    if let Some(repo) = repo_override.map(str::trim).filter(|s| !s.is_empty())
        && !is_valid_github_repo(repo)
    {
        return Err(
            "Invalid GitHub repository slug: expected `owner/repo` using `[A-Za-z0-9_.-]` without leading `-` or `..`."
                .into(),
        );
    }

    let gh = subproc::find_executable(path_var, "gh").ok_or_else(|| {
        "GitHub CLI (`gh`) is not installed in the host PATH. Install `gh` and run `gh auth login`."
            .to_owned()
    })?;

    let (normalized_selector, inferred_repo) = split_selector(selector, repo_override)?;
    let mut args: Vec<OsString> = vec!["pr".into(), "view".into()];
    if let Some(repo) = &inferred_repo {
        args.push("--repo".into());
        args.push(repo.into());
    }
    args.push("--json".into());
    args.push(
        "number,title,url,state,isDraft,mergeable,mergeStateStatus,reviewDecision,statusCheckRollup,reviews,comments,headRefOid"
            .into(),
    );
    if let Some(sel) = &normalized_selector {
        args.push("--".into());
        args.push(sel.into());
    }

    let envs: [(&str, &OsStr); 3] = [
        ("PATH", path_var),
        ("GH_PROMPT_DISABLED", OsStr::new("1")),
        ("NO_COLOR", OsStr::new("1")),
    ];

    let exec_dir = if cwd.is_dir() { cwd } else { Path::new("/") };
    let out = subproc::run(
        SubprocCommand::Argv {
            program: gh.clone(),
            args,
        },
        exec_dir,
        &envs,
        GH_TIMEOUT,
        GH_STDOUT_CAP,
        GH_STDERR_CAP,
        None,
    )
    .map_err(|e| e.message(GH_TIMEOUT))?;

    if out.exit_code != Some(0) {
        let detail = subproc::combined_snippet(&out.stdout, &out.stderr, 400)
            .unwrap_or_else(|| "gh pr view exited with an error.".into());
        return Err(format!("Could not read pull request via `gh`: {detail}"));
    }

    let doc: Value = serde_json::from_slice(&out.stdout)
        .map_err(|e| format!("Could not parse `gh pr view` JSON output: {e}"))?;

    let number = doc["number"]
        .as_u64()
        .filter(|&n| n > 0)
        .ok_or("`gh pr view` returned no pull request number.")?;
    let url = doc["url"].as_str().unwrap_or_default().trim().to_owned();
    let repo = inferred_repo
        .or_else(|| repo_from_github_url(&url))
        .unwrap_or_default();

    // Best-effort bounded multi-page fetch of inline diff review comments via `gh api`
    // when `repo` is a verified `owner/repo` slug and `number > 0`.
    let inline_comments = if is_valid_github_repo(&repo) {
        fetch_paginated_inline_comments(&gh, exec_dir, &envs, &repo, number)
    } else {
        None
    };

    Ok(parse_gh_pr_json(&doc, repo, inline_comments.as_ref()))
}

fn fetch_paginated_inline_comments(
    gh: &Path,
    exec_dir: &Path,
    envs: &[(&str, &OsStr)],
    repo: &str,
    number: u64,
) -> Option<Value> {
    let started = Instant::now();
    let mut all = Vec::new();
    for page in 1..=MAX_INLINE_COMMENT_PAGES {
        let elapsed = started.elapsed();
        if elapsed >= GH_INLINE_BUDGET {
            break;
        }
        let remaining = (GH_INLINE_BUDGET - elapsed).max(Duration::from_secs(1));
        let endpoint = format!(
            "repos/{repo}/pulls/{number}/comments?per_page={INLINE_COMMENTS_PER_PAGE}&page={page}"
        );
        let Some(page_val) = subproc::run(
            SubprocCommand::Argv {
                program: gh.to_path_buf(),
                args: vec![
                    "api".into(),
                    "--method".into(),
                    "GET".into(),
                    "--".into(),
                    endpoint.into(),
                ],
            },
            exec_dir,
            envs,
            remaining,
            GH_STDOUT_CAP,
            GH_STDERR_CAP,
            None,
        )
        .ok()
        .filter(|res| res.exit_code == Some(0))
        .and_then(|res| serde_json::from_slice::<Value>(&res.stdout).ok()) else {
            break;
        };
        let Some(arr) = page_val.as_array() else {
            break;
        };
        let count = arr.len();
        all.extend(arr.iter().cloned());
        if count < INLINE_COMMENTS_PER_PAGE {
            break;
        }
    }
    (!all.is_empty()).then_some(Value::Array(all))
}

fn split_selector(
    selector: Option<&str>,
    repo_override: Option<&str>,
) -> Result<(Option<String>, Option<String>), String> {
    let repo_override = match repo_override.map(str::trim).filter(|s| !s.is_empty()) {
        Some(r) => {
            if !is_valid_github_repo(r) {
                return Err("Invalid GitHub repository slug.".into());
            }
            Some(r.to_owned())
        }
        None => None,
    };
    let Some(raw) = selector.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok((None, repo_override));
    };
    if !is_valid_pr_selector(raw) {
        return Err("Invalid pull request selector.".into());
    }
    if let Some(num) = raw.strip_prefix('#') {
        let parsed = num
            .trim()
            .parse::<u64>()
            .ok()
            .filter(|&n| n > 0)
            .ok_or("Pull request number must be greater than zero.")?;
        return Ok((Some(parsed.to_string()), repo_override));
    }
    if !raw.contains("://")
        && let Some((owner_repo, num)) = raw.split_once('#')
    {
        let owner_repo = owner_repo.trim();
        let parsed = num
            .trim()
            .parse::<u64>()
            .ok()
            .filter(|&n| n > 0)
            .ok_or("Pull request number must be greater than zero.")?;
        if !is_valid_github_repo(owner_repo) {
            return Err("Invalid `owner/repo#number` pull request selector.".into());
        }
        return Ok((
            Some(parsed.to_string()),
            repo_override.or_else(|| Some(owner_repo.to_owned())),
        ));
    }
    Ok((Some(raw.to_owned()), repo_override))
}

fn repo_from_github_url(url: &str) -> Option<String> {
    let after_scheme = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))?;
    let path_part = after_scheme.split(['?', '#']).next().unwrap_or_default();
    let parts: Vec<&str> = path_part.split('/').collect();
    if parts.len() >= 5 && parts[3] == "pull" {
        let candidate = format!("{}/{}", parts[1], parts[2]);
        is_valid_github_repo(&candidate).then_some(candidate)
    } else {
        None
    }
}

pub(crate) fn parse_gh_pr_json(
    doc: &Value,
    repo: String,
    inline_comments: Option<&Value>,
) -> GhPrSnapshot {
    let number = doc["number"].as_u64().unwrap_or(0);
    let title = doc["title"].as_str().unwrap_or_default().trim().to_owned();
    let url = doc["url"].as_str().unwrap_or_default().trim().to_owned();
    let raw_state = doc["state"].as_str().unwrap_or("OPEN").to_uppercase();
    let state = if raw_state == "OPEN" && doc["isDraft"] == true {
        "DRAFT".to_owned()
    } else {
        raw_state
    };
    let head_oid = doc["headRefOid"]
        .as_str()
        .unwrap_or("unknown")
        .trim()
        .to_owned();
    let mergeable = doc["mergeable"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(|s| s.to_uppercase());
    let merge_state_status = doc["mergeStateStatus"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(|s| s.to_uppercase());
    let review_decision = doc["reviewDecision"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(|s| s.to_uppercase());

    let mut checks_total = 0u32;
    let mut checks_passed = 0u32;
    let mut checks_failed = 0u32;
    let mut checks_pending = 0u32;
    let mut failed_checks = Vec::new();
    let mut events = Vec::new();

    for check in doc["statusCheckRollup"].as_array().into_iter().flatten() {
        checks_total += 1;
        let name = check["name"]
            .as_str()
            .or_else(|| check["context"].as_str())
            .unwrap_or("check")
            .trim()
            .to_owned();
        let details_url = check["detailsUrl"]
            .as_str()
            .or_else(|| check["targetUrl"].as_str())
            .filter(|s| !s.is_empty())
            .map(str::to_owned);

        // `CheckRun` uses `status` + `conclusion`; `StatusContext` uses `state`.
        let status = check["status"].as_str().unwrap_or_default().to_uppercase();
        let conclusion = check["conclusion"]
            .as_str()
            .or_else(|| check["state"].as_str())
            .unwrap_or_default()
            .to_uppercase();

        if (!status.is_empty() && status != "COMPLETED") || conclusion == "PENDING" {
            checks_pending += 1;
        } else if matches!(
            conclusion.as_str(),
            "SUCCESS" | "NEUTRAL" | "SKIPPED" | "EXPECTED"
        ) {
            checks_passed += 1;
        } else if matches!(
            conclusion.as_str(),
            "FAILURE" | "ERROR" | "TIMED_OUT" | "ACTION_REQUIRED" | "STARTUP_FAILURE"
        ) {
            checks_failed += 1;
            let summary = match &details_url {
                Some(u) => format!("CI check `{name}` failed ({conclusion}): {u}"),
                None => format!("CI check `{name}` failed ({conclusion})."),
            };
            events.push(DetectedPrEvent {
                key: format!("ci:{head_oid}:{name}:{conclusion}"),
                summary,
            });
            failed_checks.push(PrFailedCheck {
                name,
                conclusion,
                url: details_url,
            });
        } else {
            // Cancelled or unknown check run without completion failure
            checks_pending += 1;
        }
    }

    if mergeable.as_deref() == Some("CONFLICTING") || merge_state_status.as_deref() == Some("DIRTY")
    {
        events.push(DetectedPrEvent {
            key: format!("conflict:{head_oid}"),
            summary: "Pull request has a merge conflict (`CONFLICTING`).".into(),
        });
    }

    let mut in_merge_queue = merge_state_status.as_deref() == Some("QUEUED")
        || doc.get("mergeQueueEntry").is_some_and(|v| !v.is_null());
    let mut latest_review_summary: Option<String> = None;

    for review in doc["reviews"].as_array().into_iter().flatten() {
        let rev_state = review["state"].as_str().unwrap_or_default().to_uppercase();
        if !matches!(
            rev_state.as_str(),
            "APPROVED" | "CHANGES_REQUESTED" | "COMMENTED"
        ) {
            continue;
        }
        let author = review["author"]["login"]
            .as_str()
            .unwrap_or("reviewer")
            .trim();
        let id = review["id"]
            .as_str()
            .map(str::to_owned)
            .or_else(|| review["submittedAt"].as_str().map(str::to_owned))
            .unwrap_or_else(|| format!("{author}:{rev_state}"));
        let body = compact_one_line(review["body"].as_str().unwrap_or_default(), 160);
        if body.is_empty() && rev_state == "COMMENTED" {
            continue;
        }
        let summary = if body.is_empty() {
            format!("Review by @{author}: {rev_state}")
        } else {
            format!("Review by @{author} ({rev_state}): {body}")
        };
        latest_review_summary = Some(summary.clone());
        events.push(DetectedPrEvent {
            key: format!("review:{id}:{rev_state}"),
            summary,
        });
    }

    for comment in doc["comments"].as_array().into_iter().flatten() {
        let author = comment["author"]["login"]
            .as_str()
            .unwrap_or("commenter")
            .trim();
        let raw_body = comment["body"].as_str().unwrap_or_default();
        if raw_body.trim_start().starts_with("In line to merge") {
            in_merge_queue = true;
        }
        let id = comment["id"]
            .as_str()
            .map(str::to_owned)
            .or_else(|| comment["createdAt"].as_str().map(str::to_owned))
            .unwrap_or_else(|| format!("{author}:{}", raw_body.len()));
        let stamp = comment["updatedAt"]
            .as_str()
            .or_else(|| comment["createdAt"].as_str())
            .unwrap_or("");
        let body = compact_one_line(raw_body, 160);
        if body.is_empty() {
            continue;
        }
        let ejected = raw_body.contains("removed from the merge queue")
            || raw_body.trim_start().starts_with("Not in line to merge");
        let summary = if ejected {
            format!("Merge queue / gate update by @{author}: {body}")
        } else {
            format!("PR comment by @{author}: {body}")
        };
        latest_review_summary = Some(summary.clone());
        events.push(DetectedPrEvent {
            key: format!("comment:{id}:{stamp}"),
            summary,
        });
    }

    if let Some(arr) = inline_comments.and_then(Value::as_array) {
        for inline in arr {
            let author = inline["user"]["login"]
                .as_str()
                .unwrap_or("reviewer")
                .trim();
            let id = inline["id"]
                .as_u64()
                .map(|n| n.to_string())
                .or_else(|| inline["node_id"].as_str().map(str::to_owned))
                .unwrap_or_default();
            if id.is_empty() {
                continue;
            }
            let stamp = inline["updated_at"]
                .as_str()
                .or_else(|| inline["created_at"].as_str())
                .unwrap_or("");
            let path = inline["path"].as_str().unwrap_or("");
            let line = inline["line"]
                .as_u64()
                .or_else(|| inline["original_line"].as_u64());
            let body = compact_one_line(inline["body"].as_str().unwrap_or_default(), 160);
            if body.is_empty() {
                continue;
            }
            let loc = match (path.is_empty(), line) {
                (false, Some(l)) => format!(" on `{path}:{l}`"),
                (false, None) => format!(" on `{path}`"),
                _ => String::new(),
            };
            let summary = format!("Inline review comment by @{author}{loc}: {body}");
            latest_review_summary = Some(summary.clone());
            events.push(DetectedPrEvent {
                key: format!("inline:{id}:{stamp}"),
                summary,
            });
        }
    }

    let view = PrWatchView {
        number,
        repo,
        title,
        url,
        state,
        mergeable,
        merge_state_status,
        checks_total,
        checks_passed,
        checks_failed,
        checks_pending,
        failed_checks,
        review_decision,
        latest_review_summary,
        watching: true,
        paused_reason: None,
        wake_count: 0,
        max_wakes: DEFAULT_MAX_WAKES,
        interval_secs: DEFAULT_INTERVAL_SECS,
        last_checked_at: None,
        last_error: None,
    };

    GhPrSnapshot {
        view,
        head_oid,
        in_merge_queue,
        events,
    }
}

fn compact_one_line(raw: &str, max_chars: usize) -> String {
    let joined = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if joined.chars().count() <= max_chars {
        joined
    } else {
        let mut s: String = joined.chars().take(max_chars).collect();
        s.push('…');
        s
    }
}

pub(crate) enum WatchReply {
    Gateway(super::Replier),
    Client { client_id: u64, req_id: String },
}

/// Asynchronous message payloads sent back to `Engine`.
pub(crate) enum PrWatchAsync {
    Watched {
        scope: Scope,
        thread: String,
        generation: u64,
        spec: PrWatchSpec,
        reply: WatchReply,
        result: Box<Result<GhPrSnapshot, String>>,
    },
    Polled(Vec<PollOutcome>),
}

impl super::Engine {
    pub(super) fn pr_watch_deadline(&self) -> Option<Instant> {
        if self.draining.is_some() || self.update_reserved() {
            return None;
        }
        self.pr_watches.next_deadline(Instant::now())
    }

    pub(super) fn handle_pr_watch_parent_call(
        &mut self,
        caller: &crate::workers::Caller,
        request: PrWatchCall,
        reply: super::Replier,
    ) -> io::Result<()> {
        match request {
            PrWatchCall::List { project_wide } => {
                let views = match self.resolve(caller) {
                    Ok(crate::workers::Resolved::Hosted { scope, session }) => {
                        if project_wide {
                            self.pr_watches.list_for_project(&scope.project)
                        } else {
                            self.pr_watches.list_for_session(&scope, &session)
                        }
                    }
                    Ok(crate::workers::Resolved::Terminal { project, .. }) => {
                        self.pr_watches.list_for_project(&project)
                    }
                    Ok(crate::workers::Resolved::Linked { .. }) => Vec::new(),
                    Err(e) => return self.answer(reply, Err(e)),
                };
                self.answer(reply, Ok(json!({ "watches": views })))
            }
            PrWatchCall::Unwatch { pr } => {
                if pr == Some(0) {
                    return self.answer(
                        reply,
                        Err("pr must be a positive pull request number.".into()),
                    );
                }
                let crate::workers::Resolved::Hosted { scope, session } =
                    (match self.resolve(caller) {
                        Ok(r) => r,
                        Err(e) => return self.answer(reply, Err(e)),
                    })
                else {
                    return self.answer(
                        reply,
                        Err(
                            "unwatch_ox_pr requires a session managed by the OX session host."
                                .into(),
                        ),
                    );
                };
                let removed = self
                    .pr_watches
                    .remove(&scope, &session, pr)
                    .map_err(|e| e.to_string());
                match removed {
                    Ok(did_remove) => {
                        self.refresh_session_pr_watch(&scope, &session)?;
                        self.answer(
                            reply,
                            Ok(json!({ "removed": did_remove, "thread": session })),
                        )
                    }
                    Err(e) => self.answer(reply, Err(e)),
                }
            }
            PrWatchCall::Watch { spec } => {
                if self.draining.is_some() || self.update_reserved() {
                    return self.answer(reply, Err(crate::handover::REFUSAL.into()));
                }
                if !spec.is_valid() {
                    return self.answer(
                        reply,
                        Err("Provide a valid PR identifier, repo (`owner/repo`), interval (60-300s), and wake cap (1-100)."
                            .into()),
                    );
                }
                let crate::workers::Resolved::Hosted { scope, session } =
                    (match self.resolve(caller) {
                        Ok(r) => r,
                        Err(e) => return self.answer(reply, Err(e)),
                    })
                else {
                    return self.answer(
                        reply,
                        Err(
                            "watch_ox_pr wakes a session managed by the OX session host. Resume or open this thread in OX Desktop or OX Mobile."
                                .into(),
                        ),
                    );
                };
                self.spawn_pr_watch_probe(scope, session, spec, WatchReply::Gateway(reply))
            }
        }
    }

    fn answer_watch_reply(
        &mut self,
        reply: WatchReply,
        result: Result<Value, String>,
    ) -> io::Result<()> {
        match reply {
            WatchReply::Gateway(replier) => self.answer(replier, result),
            WatchReply::Client { client_id, req_id } => match result {
                Ok(val) if val.get("superseded").and_then(Value::as_bool) == Some(true) => self
                    .reply(
                        client_id,
                        Server::Error {
                            id: Some(req_id),
                            message: "PR watch request was superseded by a newer request.".into(),
                        },
                    ),
                Ok(_) => self.reply(client_id, Server::Ack { id: req_id }),
                Err(message) => self.reply(
                    client_id,
                    Server::Error {
                        id: Some(req_id),
                        message,
                    },
                ),
            },
        }
    }

    pub(super) fn spawn_pr_watch_probe(
        &mut self,
        scope: Scope,
        thread: String,
        spec: PrWatchSpec,
        reply: WatchReply,
    ) -> io::Result<()> {
        let generation =
            self.pr_watches
                .begin_registration_for(&scope, &thread, spec.pr.as_deref());
        let reply_slot = std::sync::Arc::new(std::sync::Mutex::new(Some(reply)));
        let worker_slot = reply_slot.clone();
        let tx = self.tx.clone();
        let path_var = self.config.path.clone();
        let cwd = scope.project.clone();
        let probe_scope = scope.clone();
        let probe_thread = thread.clone();
        match std::thread::Builder::new()
            .name("ox-pr-watch-probe".into())
            .spawn(move || {
                let Some(reply) = worker_slot.lock().unwrap_or_else(|p| p.into_inner()).take()
                else {
                    return;
                };
                let result = probe_gh_pr(&path_var, &cwd, spec.pr.as_deref(), spec.repo.as_deref());
                let _ = tx.send(super::Message::PrWatch(Box::new(PrWatchAsync::Watched {
                    scope: probe_scope,
                    thread: probe_thread,
                    generation,
                    spec,
                    reply,
                    result: Box::new(result),
                })));
            }) {
            Ok(_) => Ok(()),
            Err(err) => {
                self.pr_watches
                    .cancel_registration(&scope, &thread, generation);
                if let Some(reply) = reply_slot.lock().unwrap_or_else(|p| p.into_inner()).take() {
                    self.answer_watch_reply(
                        reply,
                        Err(format!("Could not start pull request probe: {err}")),
                    )?;
                }
                Ok(())
            }
        }
    }

    pub(super) fn tick_pr_watches(&mut self) -> io::Result<()> {
        if self.draining.is_some() || self.update_reserved() {
            return Ok(());
        }
        self.deliver_pending_pr_wakes()?;
        let due = self.pr_watches.due_batch(Instant::now());
        if due.is_empty() {
            return Ok(());
        }
        let tx = self.tx.clone();
        let path_var = self.config.path.clone();
        if std::thread::Builder::new()
            .name("ox-pr-watch-poll".into())
            .spawn(move || {
                let mut results = Vec::with_capacity(due.len());
                for job in due {
                    let snapshot = probe_gh_pr(
                        &path_var,
                        &job.cwd,
                        job.selector.as_deref(),
                        job.repo_override.as_deref(),
                    );
                    results.push(PollOutcome {
                        scope: job.scope,
                        thread: job.thread,
                        generation: job.generation,
                        expected_repo: job.expected_repo,
                        expected_number: job.expected_number,
                        snapshot,
                    });
                }
                let _ = tx.send(super::Message::PrWatch(Box::new(PrWatchAsync::Polled(
                    results,
                ))));
            })
            .is_err()
        {
            let _ = self
                .pr_watches
                .apply_poll_results(Vec::new(), super::now_unix());
        }
        Ok(())
    }

    pub(super) fn deliver_pending_pr_wakes(&mut self) -> io::Result<()> {
        if self.draining.is_some() || self.update_reserved() {
            return Ok(());
        }
        let due = self.pr_watches.pending_wakes_due(Instant::now());
        for (scope, thread, generation, delivery_id, prompt) in due {
            match self.wake_session_advisory(&scope, &thread, prompt, Some(delivery_id.clone()))? {
                WakeOutcome::Accepted => {
                    if self.pr_watches.complete_pending_wake(
                        &scope,
                        &thread,
                        generation,
                        &delivery_id,
                    )? {
                        self.refresh_session_pr_watch(&scope, &thread)?;
                    }
                }
                WakeOutcome::DeferredDrain => break,
                WakeOutcome::ScopeUnavailable(err) => {
                    ox_host_service::errlog::record(&format!(
                        "PR watch wakeup deferred for {}: {err}",
                        scope.project.display()
                    ));
                    if self.pr_watches.record_wake_delivery_error(
                        &scope,
                        &thread,
                        generation,
                        err,
                        Instant::now(),
                    )? {
                        self.refresh_session_pr_watch(&scope, &thread)?;
                    }
                }
            }
        }
        Ok(())
    }

    pub(super) fn finish_pr_watch_async(&mut self, msg: PrWatchAsync) -> io::Result<()> {
        let now = super::now_unix();
        match msg {
            PrWatchAsync::Watched {
                scope,
                thread,
                generation,
                spec,
                reply,
                result,
            } => {
                let resolved_pr = (*result).as_ref().ok().map(|s| s.view.number);
                let is_current = self.pr_watches.finish_registration_for(
                    &scope,
                    &thread,
                    generation,
                    resolved_pr,
                );
                if !is_current {
                    let message = if self.pr_watches.get(&scope, &thread).is_some() {
                        "PR watch request was superseded by a newer request."
                    } else {
                        "PR watch registration was superseded or cancelled."
                    };
                    return self.answer_watch_reply(reply, Err(message.into()));
                }
                match *result {
                    Ok(snapshot) => {
                        match self.pr_watches.upsert_from_probe(
                            scope.clone(),
                            thread.clone(),
                            generation,
                            &spec,
                            snapshot,
                            now,
                        ) {
                            Ok(view) => {
                                self.refresh_session_pr_watch(&scope, &thread)?;
                                self.answer_watch_reply(reply, Ok(json!({ "watch": view })))?;
                            }
                            Err(e) => {
                                self.answer_watch_reply(reply, Err(e.to_string()))?;
                            }
                        }
                    }
                    Err(err) => {
                        self.answer_watch_reply(reply, Err(err))?;
                    }
                }
            }
            PrWatchAsync::Polled(outcomes) => {
                let touched = self.pr_watches.apply_poll_results(outcomes, now)?;
                for (scope, thread) in touched {
                    self.refresh_session_pr_watch(&scope, &thread)?;
                }
                self.deliver_pending_pr_wakes()?;
            }
        }
        Ok(())
    }

    pub(super) fn refresh_session_pr_watch(
        &mut self,
        scope: &Scope,
        thread: &str,
    ) -> io::Result<()> {
        let mark_val = self
            .pr_watches
            .get(scope, thread)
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
                    obj.remove("pr_watch_state");
                }
            } else {
                row.detail["pr_watch_state"] = mark_val;
            }
            let updated = row.clone();
            self.broadcast(
                scope,
                vec![ox_desk_core::host_protocol::Change::Session { session: updated }],
            )?;
        }
        Ok(())
    }

    /// Wake an owning session with an advisory message (used by PR watch & Quota auto-resume).
    /// Reopens a cold scope safely if needed (never panicking if `ensure` fails) and queues
    /// an idempotent draft-preserving peer notice.
    pub(super) fn wake_session_advisory(
        &mut self,
        scope: &Scope,
        thread: &str,
        prompt: String,
        event_id: Option<String>,
    ) -> io::Result<WakeOutcome> {
        if self.draining.is_some() || self.update_reserved() {
            return Ok(WakeOutcome::DeferredDrain);
        }
        if !self.running.contains_key(scope)
            && let Err(err) = self.ensure(scope, self.config.prepare().ok())
        {
            return Ok(WakeOutcome::ScopeUnavailable(err.to_string()));
        }
        let Some(live) = self.running.get_mut(scope) else {
            return Ok(WakeOutcome::ScopeUnavailable(format!(
                "The project directory is unavailable: {}",
                scope.project.display()
            )));
        };
        if live.store.transcript(thread).is_none() {
            let _ = live
                .store
                .dispatch(ox_desk_core::actions::Action::SelectThread(
                    thread.to_owned(),
                ));
        }
        let (initial_after, initial_matches) = live
            .store
            .transcript(thread)
            .filter(|t| t.is_ready())
            .map(|t| (t.last_key(), Some(t.user_messages(&prompt, &[]))))
            .unwrap_or((None, None));
        let already_queued = event_id.as_deref().is_some_and(|eid| {
            self.ledger
                .data
                .worker_notices
                .pending
                .iter()
                .any(|n| n.event_id.as_deref() == Some(eid))
        });
        if !already_queued {
            let id = self.ledger.data.worker_notices.next + 1;
            self.ledger.change(|data| {
                let outbox = &mut data.worker_notices;
                outbox.next = id;
                outbox.pending.push(crate::worker_notices::Notice {
                    id,
                    scope: scope.clone(),
                    session: thread.to_owned(),
                    text: prompt,
                    job: 0,
                    status: String::new(),
                    peer: true,
                    submitted: false,
                    announced: true,
                    published_to_routines: false,
                    event_id,
                    submitted_after: initial_after,
                    baseline_matches: initial_matches,
                });
            })?;
        }
        self.process_scope(scope, vec![], true)?;
        self.deliver_worker_notices()?;
        Ok(WakeOutcome::Accepted)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ox_desk_core::runtime::Route;

    #[test]
    fn pr_watch_persists_pending_wake_enforces_wake_cap_and_preserves_future_sidecar_fields() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let bin = root.join("bin");
        let state = root.join("state");
        let proj = root.join("repo");
        fs::create_dir_all(&bin).unwrap();
        fs::create_dir_all(&state).unwrap();
        fs::create_dir_all(&proj).unwrap();

        let gh_fixture = root.join("gh.json");
        let inline_page1 = root.join("inline1.json");
        let inline_page2 = root.join("inline2.json");
        let gh_argv_log = root.join("gh_argv.log");
        fs::write(&inline_page1, "[]").unwrap();
        fs::write(&inline_page2, "[]").unwrap();
        crate::executable::write(
            &bin.join("gh"),
            &format!(
                "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\nif [ \"$1\" = 'api' ]; then\n  case \"$*\" in\n    *'&page=1') exec /bin/cat '{}' ;;\n    *) exec /bin/cat '{}' ;;\n  esac\nfi\nexec /bin/cat '{}'\n",
                gh_argv_log.display(),
                inline_page1.display(),
                inline_page2.display(),
                gh_fixture.display()
            ),
        );

        let write_pr = |conclusion: &str, mergeable: &str, merge_state: &str, reviews: Value| {
            fs::write(
                &gh_fixture,
                serde_json::to_string(&json!({
                    "number": 812,
                    "title": "Wave 2 PR babysitter",
                    "url": "https://github.com/oxstack/ox/pull/812",
                    "state": "OPEN",
                    "isDraft": false,
                    "headRefOid": "abc1234",
                    "mergeable": mergeable,
                    "mergeStateStatus": merge_state,
                    "reviewDecision": "REVIEW_REQUIRED",
                    "statusCheckRollup": [
                        {"__typename": "CheckRun", "name": "linux-fast", "status": "COMPLETED", "conclusion": "SUCCESS", "detailsUrl": "https://example.invalid/1"},
                        {"__typename": "CheckRun", "name": "mac-desktop", "status": "COMPLETED", "conclusion": conclusion, "detailsUrl": "https://example.invalid/2"}
                    ],
                    "reviews": reviews,
                    "comments": []
                }))
                .unwrap(),
            )
            .unwrap();
        };

        // 1. Initial attach baselines current state without waking and passes `--` before selector.
        write_pr("SUCCESS", "MERGEABLE", "CLEAN", json!([]));
        let path_var = bin.clone().into_os_string();
        let initial = probe_gh_pr(&path_var, &proj, Some("#812"), None).unwrap();
        let logged_args = fs::read_to_string(&gh_argv_log).unwrap();
        assert!(
            logged_args.contains("-- 812"),
            "expected `--` separator before positional selector: {logged_args}"
        );
        assert_eq!(initial.view.number, 812);
        assert_eq!(initial.view.repo, "oxstack/ox");
        assert_eq!(initial.view.checks_passed, 2);
        assert_eq!(initial.view.checks_total, 2);

        let scope = Scope {
            project: proj.clone(),
            route: Route::CODEX_SUBSCRIPTION,
        };
        let mut store = PrWatchStore::open(&state);
        let gen1 = store.begin_registration(&scope, "t1");
        assert_eq!(store.in_flight_registrations(), 1);
        assert!(store.finish_registration(&scope, "t1", gen1));
        assert_eq!(store.in_flight_registrations(), 0);

        let spec = PrWatchSpec {
            pr: Some("#812".into()),
            repo: None,
            interval_secs: Some(60),
            max_wakes: Some(2),
            reset_wakes: false,
        };
        let view = store
            .upsert_from_probe(scope.clone(), "t1".into(), gen1, &spec, initial, 1000)
            .unwrap();
        assert!(view.watching);
        assert_eq!(view.summary_line(), "#812 · 2/2 checks · Watching");

        // 2. Inject future version + unknown fields + unrecognized entry into pr-watches-v1.json.
        let mut raw: Value =
            serde_json::from_slice(&fs::read(state.join(SIDECAR_FILE)).unwrap()).unwrap();
        raw["version"] = json!(4);
        raw["future_top"] = json!("keep-me");
        raw["watches"][0]["future_watch_field"] = json!(42);
        raw["watches"]
            .as_array_mut()
            .unwrap()
            .push(json!({"future_only_entry": true}));
        fs::write(state.join(SIDECAR_FILE), serde_json::to_vec(&raw).unwrap()).unwrap();

        let mut store = PrWatchStore::open(&state);

        // 3. CI check fails -> persists `pending_wake` with wake_count still 0 until delivered!
        write_pr("FAILURE", "MERGEABLE", "QUEUED", json!([]));
        let snap1 = probe_gh_pr(&path_var, &proj, Some("812"), Some("oxstack/ox")).unwrap();
        let touched = store
            .apply_poll_results(
                vec![PollOutcome {
                    scope: scope.clone(),
                    thread: "t1".into(),
                    generation: gen1,
                    expected_repo: "oxstack/ox".into(),
                    expected_number: 812,
                    snapshot: Ok(snap1),
                }],
                1060,
            )
            .unwrap();
        assert_eq!(touched.len(), 1);
        assert_eq!(
            store.get(&scope, "t1").unwrap().wake_count,
            0,
            "wake_count must remain 0 while delivery is deferred (e.g. during drain)"
        );

        // Simulate restart/takeover during drain: reopening from disk retains the pending wake!
        let mut store = PrWatchStore::open(&state);
        let due_wakes = store.pending_wakes_due(Instant::now());
        assert_eq!(due_wakes.len(), 1);
        let (_, _, wake_gen, delivery_id1, wake1_prompt) = &due_wakes[0];
        assert!(wake1_prompt.contains("mac-desktop"));
        assert!(wake1_prompt.contains("https://example.invalid/2"));
        assert!(wake1_prompt.contains("never grants git push or PR merge permission"));
        assert!(
            store
                .complete_pending_wake(&scope, "t1", *wake_gen, delivery_id1)
                .unwrap()
        );
        assert_eq!(store.get(&scope, "t1").unwrap().wake_count, 1);

        // 4. Duplicate poll with exact same failure -> zero duplicate pending wake!
        let snap_dup = probe_gh_pr(&path_var, &proj, Some("812"), Some("oxstack/ox")).unwrap();
        store
            .apply_poll_results(
                vec![PollOutcome {
                    scope: scope.clone(),
                    thread: "t1".into(),
                    generation: gen1,
                    expected_repo: "oxstack/ox".into(),
                    expected_number: 812,
                    snapshot: Ok(snap_dup),
                }],
                1120,
            )
            .unwrap();
        assert!(
            store.pending_wakes_due(Instant::now()).is_empty(),
            "already-reported CI failure must not spam-wake"
        );

        // 5. Multi-page inline comments (>100 across page 1 + page 2) + merge-queue ejection + conflict + review -> wake #2 pauses at cap!
        let mut p1_comments = Vec::new();
        for idx in 1..=100 {
            p1_comments.push(json!({
                "id": idx,
                "updated_at": "2026-12-31T01:00:00Z",
                "path": "src/lib.rs",
                "line": idx,
                "user": {"login": "astra"},
                "body": format!("Page 1 comment #{idx}")
            }));
        }
        fs::write(&inline_page1, serde_json::to_string(&p1_comments).unwrap()).unwrap();
        fs::write(
            &inline_page2,
            serde_json::to_string(&json!([{
                "id": 101,
                "updated_at": "2026-12-31T01:05:00Z",
                "path": "src/page2.rs",
                "line": 42,
                "user": {"login": "astra"},
                "body": "Page 2 inline finding #101"
            }]))
            .unwrap(),
        )
        .unwrap();

        write_pr(
            "FAILURE",
            "CONFLICTING",
            "DIRTY",
            json!([{"id": "rev-1", "state": "CHANGES_REQUESTED", "author": {"login": "chatgpt-codex-connector"}, "body": "P1: handle null field"}]),
        );
        let snap2 = probe_gh_pr(&path_var, &proj, Some("812"), Some("oxstack/ox")).unwrap();
        store
            .apply_poll_results(
                vec![PollOutcome {
                    scope: scope.clone(),
                    thread: "t1".into(),
                    generation: gen1,
                    expected_repo: "oxstack/ox".into(),
                    expected_number: 812,
                    snapshot: Ok(snap2),
                }],
                1180,
            )
            .unwrap();
        let due2 = store.pending_wakes_due(Instant::now());
        assert_eq!(due2.len(), 1);
        let (_, _, gen_due2, del_id2, wake2) = &due2[0];
        assert!(wake2.contains("Ejected from the merge queue"));
        assert!(wake2.contains("CONFLICTING"));
        assert!(wake2.contains("chatgpt-codex-connector"));
        assert!(
            wake2.contains("Page 2 inline finding #101"),
            "must paginate inline review comments beyond page 1; wake2={wake2}\nlog={}",
            fs::read_to_string(&gh_argv_log).unwrap_or_default()
        );
        assert!(
            store
                .complete_pending_wake(&scope, "t1", *gen_due2, del_id2)
                .unwrap()
        );
        let paused_view = store.get(&scope, "t1").unwrap();
        assert!(!paused_view.watching);
        assert_eq!(paused_view.wake_count, 2);

        // Verify future version, unknown fields, and unrecognized entries survived rewrites!
        let reloaded: Value =
            serde_json::from_slice(&fs::read(state.join(SIDECAR_FILE)).unwrap()).unwrap();
        assert_eq!(reloaded["version"], json!(4));
        assert_eq!(reloaded["future_top"], json!("keep-me"));
        assert_eq!(reloaded["watches"][0]["future_watch_field"], json!(42));
        assert!(
            reloaded["watches"]
                .as_array()
                .unwrap()
                .iter()
                .any(|w| w["future_only_entry"] == true)
        );

        // 6. Re-arming with reset_wakes=true resets wake_count to 0 and resumes watching.
        let gen2 = store.begin_registration(&scope, "t1");
        assert!(store.finish_registration(&scope, "t1", gen2));
        let reset_spec = PrWatchSpec {
            reset_wakes: true,
            ..spec
        };
        let snap3 = probe_gh_pr(&path_var, &proj, Some("812"), Some("oxstack/ox")).unwrap();
        let resumed = store
            .upsert_from_probe(scope.clone(), "t1".into(), gen2, &reset_spec, snap3, 1240)
            .unwrap();
        assert!(resumed.watching);
        assert_eq!(resumed.wake_count, 0);
    }

    #[test]
    fn discards_stale_generations_mismatched_pr_identities_invalid_selectors_and_fifo_churn() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let state = root.join("state");
        let proj = root.join("repo");
        fs::create_dir_all(&state).unwrap();
        fs::create_dir_all(&proj).unwrap();

        // 1. Strict gh argument injection rejection
        for bad_repo in [
            "-flag/repo",
            "owner/-repo",
            "owner/../etc",
            "owner/repo/extra",
            "owner/repo with space",
            "../escape",
        ] {
            assert!(
                !is_valid_github_repo(bad_repo),
                "must reject repo {bad_repo:?}"
            );
        }
        for bad_sel in [
            "--web",
            "-R",
            "0",
            "#0",
            "oxstack/ox#0",
            "main..HEAD",
            "https://github.com/oxstack/../../etc/pull/1",
            "branch with spaces",
        ] {
            assert!(
                !is_valid_pr_selector(bad_sel),
                "must reject selector {bad_sel:?}"
            );
        }
        assert!(is_valid_github_repo("oxstack/ox"));
        assert!(is_valid_pr_selector("#812"));
        assert!(is_valid_pr_selector("oxstack/ox#812"));
        assert!(is_valid_pr_selector(
            "https://github.com/oxstack/ox/pull/812"
        ));
        assert!(is_valid_pr_selector("feat/wave2-pr-watch"));

        // 2. Corrupt sidecar is never overwritten with empty v1
        fs::write(state.join(SIDECAR_FILE), b"corrupt-sidecar!").unwrap();
        let mut corrupt = PrWatchStore::open(&state);
        let scope = Scope {
            project: proj.clone(),
            route: Route::CODEX_SUBSCRIPTION,
        };
        let dummy_snap = |number: u64, repo: &str, event_count: usize| GhPrSnapshot {
            view: PrWatchView {
                number,
                repo: repo.into(),
                title: format!("PR {number}"),
                url: format!("https://github.com/{repo}/pull/{number}"),
                state: "OPEN".into(),
                watching: true,
                max_wakes: 10,
                interval_secs: 60,
                ..Default::default()
            },
            head_oid: "sha1".into(),
            in_merge_queue: false,
            events: (0..event_count)
                .map(|i| DetectedPrEvent {
                    key: format!("ev:{i}"),
                    summary: format!("Event {i}"),
                })
                .collect(),
        };
        assert!(
            corrupt
                .upsert_from_probe(
                    scope.clone(),
                    "t1".into(),
                    1,
                    &PrWatchSpec::default(),
                    dummy_snap(10, "oxstack/ox", 0),
                    100
                )
                .is_err()
        );
        assert_eq!(
            fs::read(state.join(SIDECAR_FILE)).unwrap(),
            b"corrupt-sidecar!"
        );
        fs::remove_file(state.join(SIDECAR_FILE)).unwrap();

        // 3. Stale generation & mismatched `(repo, number)` polls are discarded, and >500 events never FIFO-churn!
        let mut store = PrWatchStore::open(&state);
        let g1 = store.begin_registration(&scope, "t1");
        let g2 = store.begin_registration(&scope, "t1");
        assert!(
            !store.finish_registration(&scope, "t1", g1),
            "older probe generation g1 must be superseded by g2"
        );
        assert!(store.finish_registration(&scope, "t1", g2));

        // Seed 600 baseline events (> old 256 cap) on PR #900 in oxstack/ox.
        store
            .upsert_from_probe(
                scope.clone(),
                "t1".into(),
                g2,
                &PrWatchSpec::default(),
                dummy_snap(900, "oxstack/ox", 600),
                200,
            )
            .unwrap();

        // Poll with stale generation g1 (carrying a brand-new event) -> discarded!
        let mut stale_snap = dummy_snap(900, "oxstack/ox", 1);
        stale_snap.events.push(DetectedPrEvent {
            key: "stale:new".into(),
            summary: "From stale poll".into(),
        });
        store
            .apply_poll_results(
                vec![PollOutcome {
                    scope: scope.clone(),
                    thread: "t1".into(),
                    generation: g1,
                    expected_repo: "oxstack/ox".into(),
                    expected_number: 900,
                    snapshot: Ok(stale_snap),
                }],
                260,
            )
            .unwrap();
        assert!(store.pending_wakes_due(Instant::now()).is_empty());

        // Poll with wrong PR number (#812) despite generation g2 -> discarded!
        let mut wrong_pr = dummy_snap(812, "oxstack/ox", 0);
        wrong_pr.events.push(DetectedPrEvent {
            key: "wrong:pr".into(),
            summary: "Wrong PR".into(),
        });
        store
            .apply_poll_results(
                vec![PollOutcome {
                    scope: scope.clone(),
                    thread: "t1".into(),
                    generation: g2,
                    expected_repo: "oxstack/ox".into(),
                    expected_number: 900,
                    snapshot: Ok(wrong_pr),
                }],
                270,
            )
            .unwrap();
        assert_eq!(store.get(&scope, "t1").unwrap().number, 900);
        assert!(store.pending_wakes_due(Instant::now()).is_empty());

        // Repeated polls with the exact same 600 events -> zero FIFO eviction churn!
        for tick in 0..3 {
            store
                .apply_poll_results(
                    vec![PollOutcome {
                        scope: scope.clone(),
                        thread: "t1".into(),
                        generation: g2,
                        expected_repo: "oxstack/ox".into(),
                        expected_number: 900,
                        snapshot: Ok(dummy_snap(900, "oxstack/ox", 600)),
                    }],
                    300 + tick * 60,
                )
                .unwrap();
            assert!(
                store.pending_wakes_due(Instant::now()).is_empty(),
                "600-event snapshot churned on poll {tick}"
            );
        }

        // 4. Dual-engine absorb reconciles duplicate `(scope, thread)` by generation & wake progress.
        let secondary = root.join("secondary");
        fs::create_dir_all(&secondary).unwrap();
        let mut sec_store = PrWatchStore::open(&secondary);
        let sec_gen = 99;
        sec_store
            .upsert_from_probe(
                scope.clone(),
                "t1".into(),
                sec_gen,
                &PrWatchSpec::default(),
                dummy_snap(900, "oxstack/ox", 601),
                500,
            )
            .unwrap();
        let mut sec_poll_snap = dummy_snap(900, "oxstack/ox", 601);
        sec_poll_snap.events.push(DetectedPrEvent {
            key: "ev:secondary-wake".into(),
            summary: "Secondary detected failure".into(),
        });
        sec_store
            .apply_poll_results(
                vec![PollOutcome {
                    scope: scope.clone(),
                    thread: "t1".into(),
                    generation: sec_gen,
                    expected_repo: "oxstack/ox".into(),
                    expected_number: 900,
                    snapshot: Ok(sec_poll_snap),
                }],
                560,
            )
            .unwrap();
        assert_eq!(sec_store.pending_wakes_due(Instant::now()).len(), 1);

        absorb_sidecar(&state, &secondary).unwrap();
        let merged = PrWatchStore::open(&state);
        assert_eq!(merged.get(&scope, "t1").unwrap().last_checked_at, Some(560));
        assert_eq!(
            merged.pending_wakes_due(Instant::now()).len(),
            1,
            "absorb must preserve secondary's pending wake progress rather than dropping duplicate (scope, thread)"
        );
    }

    #[test]
    fn targeted_stop_cancels_pending_registration_and_mismatched_poll_advances_next_poll_at() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let state = root.join("state");
        let proj = root.join("repo");
        fs::create_dir_all(&state).unwrap();
        fs::create_dir_all(&proj).unwrap();

        let scope = Scope {
            project: proj,
            route: Route::CODEX_SUBSCRIPTION,
        };
        let make_snap = |number: u64, repo: &str| GhPrSnapshot {
            view: PrWatchView {
                number,
                repo: repo.into(),
                title: format!("PR {number}"),
                url: format!("https://github.com/{repo}/pull/{number}"),
                state: "OPEN".into(),
                watching: true,
                max_wakes: 5,
                interval_secs: 120,
                ..Default::default()
            },
            head_oid: "sha1".into(),
            in_merge_queue: false,
            events: Vec::new(),
        };

        // 1. P1-04(a): `WatchPr(42)` -> `remove(Some(42))` while registration is in flight -> rejected!
        let mut store = PrWatchStore::open(&state);
        let g_42 = store.begin_registration_for(&scope, "t1", Some("#42"));
        assert!(!store.remove(&scope, "t1", Some(42)).unwrap());
        assert!(
            !store.finish_registration_for(&scope, "t1", g_42, Some(42)),
            "in-flight registration for #42 must be invalidated by targeted StopWatchingPr(Some(42))"
        );
        assert!(store.get(&scope, "t1").is_none());

        // 2. P1-04(b): Mismatched poll snapshot (wrong PR number OR wrong repo) STILL advances `next_poll_at`!
        let spec = PrWatchSpec {
            pr: Some("900".into()),
            repo: Some("oxstack/ox".into()),
            interval_secs: Some(120),
            max_wakes: Some(5),
            reset_wakes: false,
        };
        let g_ok = store.begin_registration_for(&scope, "t1", spec.pr.as_deref());
        assert!(store.finish_registration_for(&scope, "t1", g_ok, Some(900)));
        store
            .upsert_from_probe(
                scope.clone(),
                "t1".into(),
                g_ok,
                &spec,
                make_snap(900, "oxstack/ox"),
                1_000,
            )
            .unwrap();

        // Force the watch to be overdue right now:
        let key = (scope.clone(), "t1".to_owned());
        let overdue = Instant::now() - Duration::from_secs(10);
        store.next_poll.insert(key.clone(), overdue);
        let jobs = store.due_batch(Instant::now());
        assert_eq!(jobs.len(), 1);

        // Poll resolves to mismatched PR #901: discarded, yet `next_poll` advances by ~120s!
        let before_apply = Instant::now();
        store
            .apply_poll_results(
                vec![PollOutcome {
                    scope: scope.clone(),
                    thread: "t1".into(),
                    generation: g_ok,
                    expected_repo: "oxstack/ox".into(),
                    expected_number: 900,
                    snapshot: Ok(make_snap(901, "oxstack/ox")),
                }],
                1_060,
            )
            .unwrap();
        assert_eq!(store.get(&scope, "t1").unwrap().number, 900);
        assert!(
            store.due_batch(Instant::now()).is_empty(),
            "overdue watch must not immediately re-poll after discarding a mismatched PR number"
        );
        let scheduled = store
            .next_deadline(before_apply)
            .expect("watching PR has a next_poll deadline");
        assert!(
            scheduled >= before_apply + Duration::from_secs(115),
            "expected next_poll to advance by 120s interval, got delta {:?}",
            scheduled.saturating_duration_since(before_apply)
        );

        // Repeat for mismatched repo (`other/fork#900`):
        store.next_poll.insert(key, overdue);
        assert_eq!(store.due_batch(Instant::now()).len(), 1);
        let before_repo_mismatch = Instant::now();
        store
            .apply_poll_results(
                vec![PollOutcome {
                    scope: scope.clone(),
                    thread: "t1".into(),
                    generation: g_ok,
                    expected_repo: "oxstack/ox".into(),
                    expected_number: 900,
                    snapshot: Ok(make_snap(900, "other/fork")),
                }],
                1_120,
            )
            .unwrap();
        assert_eq!(store.get(&scope, "t1").unwrap().repo, "oxstack/ox");
        assert!(store.due_batch(Instant::now()).is_empty());
        assert!(
            store.next_deadline(before_repo_mismatch).unwrap()
                >= before_repo_mismatch + Duration::from_secs(115)
        );
    }

    #[test]
    fn merge_duplicate_watch_preserves_and_unions_undelivered_pending_wakes() {
        let scope = Scope {
            project: PathBuf::from("/work/repo"),
            route: Route::CODEX_SUBSCRIPTION,
        };
        let make_watch = |last_checked_at: i64,
                          wake_count: u32,
                          reported: &[&str],
                          pending: Option<(&str, &[&str], &[&str])>| {
            StoredPrWatch {
                scope: scope.clone(),
                thread: "t1".into(),
                generation: 7,
                selector: Some("42".into()),
                repo_override: Some("oxstack/ox".into()),
                interval_secs: 90,
                max_wakes: 5,
                wake_count,
                watching: true,
                paused_reason: None,
                was_in_merge_queue: false,
                reported_events: reported.iter().map(|s| (*s).to_owned()).collect(),
                pending_wake: pending.map(|(id, reasons, keys)| PendingPrWake {
                    delivery_id: id.to_owned(),
                    reasons: reasons.iter().map(|s| (*s).to_owned()).collect(),
                    event_keys: keys.iter().map(|s| (*s).to_owned()).collect(),
                    created_at: last_checked_at,
                }),
                view: PrWatchView {
                    repo: "oxstack/ox".into(),
                    number: 42,
                    url: "https://github.com/oxstack/ox/pull/42".into(),
                    title: "PR 42".into(),
                    state: "OPEN".into(),
                    watching: true,
                    wake_count,
                    max_wakes: 5,
                    interval_secs: 90,
                    last_checked_at: Some(last_checked_at),
                    ..Default::default()
                },
                extra: Map::new(),
            }
        };

        // 1. P1-15 core regression: newer snapshot (`last_checked_at = 2000`, `pending_wake = None`,
        //    same `wake_count = 0`) merges with older snapshot (`1000`) holding an undelivered `pending_wake`!
        let older_with_wake = make_watch(
            1_000,
            0,
            &["ev:base", "ev:ci-fail"],
            Some(("pr-wake:7:oxstack/ox:42:1", &["CI failed"], &["ev:ci-fail"])),
        );
        let newer_without_wake = make_watch(2_000, 0, &["ev:base"], None);

        for (a, b) in [
            (older_with_wake.clone(), newer_without_wake.clone()),
            (newer_without_wake, older_with_wake),
        ] {
            let merged = merge_duplicate_watch(a, b);
            assert_eq!(merged.view.last_checked_at, Some(2_000));
            let pw = merged
                .pending_wake
                .expect("undelivered pending_wake from older snapshot must be preserved");
            assert_eq!(pw.reasons, vec!["CI failed"]);
            assert!(merged.reported_events.contains(&"ev:ci-fail".to_owned()));
        }

        // 2. Both snapshots hold distinct undelivered `pending_wake` events -> reasons & keys union cleanly!
        let wake_a = make_watch(
            1_000,
            0,
            &["ev:a"],
            Some(("pr-wake:7:oxstack/ox:42:1", &["Check A failed"], &["ev:a"])),
        );
        let wake_b = make_watch(
            1_050,
            0,
            &["ev:b"],
            Some(("pr-wake:7:oxstack/ox:42:1", &["Check B failed"], &["ev:b"])),
        );
        let merged_both = merge_duplicate_watch(wake_a, wake_b);
        let pw_both = merged_both.pending_wake.expect("merged pending_wake");
        assert!(pw_both.reasons.contains(&"Check A failed".to_owned()));
        assert!(pw_both.reasons.contains(&"Check B failed".to_owned()));
        assert!(pw_both.event_keys.contains(&"ev:a".to_owned()));
        assert!(pw_both.event_keys.contains(&"ev:b".to_owned()));

        // 3. `winner.wake_count > loser.wake_count` AND `winner.reported_events` ALREADY included
        //    the pending event key BEFORE unioning -> completion is proven, so `pending_wake` stays `None`!
        let before_delivery = make_watch(
            1_000,
            0,
            &["ev:delivered"],
            Some((
                "pr-wake:7:oxstack/ox:42:1",
                &["Delivered failure"],
                &["ev:delivered"],
            )),
        );
        let after_delivery = make_watch(1_060, 1, &["ev:delivered"], None);
        let merged_completed = merge_duplicate_watch(before_delivery, after_delivery);
        assert_eq!(merged_completed.wake_count, 1);
        assert!(
            merged_completed.pending_wake.is_none(),
            "already-completed wake must not be re-queued when completion is proven"
        );

        // 4. `winner.wake_count > loser.wake_count`, `winner.pending_wake = None`, yet `loser` has
        //    a pending event key NOT in `winner.reported_events` -> NOT proven complete, preserved!
        let loser_unseen = make_watch(
            1_020,
            0,
            &["ev:unseen"],
            Some((
                "pr-wake:7:oxstack/ox:42:1",
                &["Unseen failure"],
                &["ev:unseen"],
            )),
        );
        let winner_other_wake = make_watch(1_060, 1, &["ev:other"], None);
        let merged_unseen = merge_duplicate_watch(loser_unseen, winner_other_wake);
        let pw_unseen = merged_unseen.pending_wake.expect(
            "unseen event must preserve pending_wake even when winner has higher wake_count",
        );
        assert_eq!(pw_unseen.reasons, vec!["Unseen failure"]);
        assert_eq!(pw_unseen.delivery_id, "pr-wake:7:oxstack/ox:42:2");

        // 5. Cross-generation takeover for the SAME `(repo, number)`: newer registration
        //    (`generation = 8`) must preserve/union older generation's (`generation = 7`)
        //    undelivered `pending_wake` instead of discarding it while absorbing `reported_events`
        //    (including when the newer registration seeded `ev:ci-fail` in its initial probe
        //    baseline and subsequently delivered an unrelated wake!).
        let older_gen_with_wake = make_watch(
            1_000,
            0,
            &["ev:base", "ev:ci-fail"],
            Some(("pr-wake:7:oxstack/ox:42:1", &["CI failed"], &["ev:ci-fail"])),
        );
        let mut newer_gen_without_wake = make_watch(2_000, 0, &["ev:base"], None);
        newer_gen_without_wake.generation = 8;
        for (a, b) in [
            (older_gen_with_wake.clone(), newer_gen_without_wake.clone()),
            (newer_gen_without_wake, older_gen_with_wake.clone()),
        ] {
            let merged = merge_duplicate_watch(a, b);
            assert_eq!(merged.generation, 8);
            let pw = merged
                .pending_wake
                .expect("cross-generation takeover must preserve older undelivered pending_wake");
            assert_eq!(pw.reasons, vec!["CI failed"]);
            assert_eq!(pw.event_keys, vec!["ev:ci-fail"]);
            assert!(merged.reported_events.contains(&"ev:ci-fail".to_owned()));
        }

        let mut newer_gen_seeded_and_woke_other =
            make_watch(2_100, 1, &["ev:base", "ev:ci-fail", "ev:other"], None);
        newer_gen_seeded_and_woke_other.generation = 8;
        let merged_seeded =
            merge_duplicate_watch(older_gen_with_wake.clone(), newer_gen_seeded_and_woke_other);
        assert_eq!(merged_seeded.generation, 8);
        let pw_seeded = merged_seeded.pending_wake.expect(
            "newer generation baseline seeding + unrelated wake does not prove older wake completed",
        );
        assert_eq!(pw_seeded.reasons, vec!["CI failed"]);
        assert_eq!(pw_seeded.delivery_id, "pr-wake:8:oxstack/ox:42:2");

        let mut newer_gen_with_wake = make_watch(
            2_200,
            0,
            &["ev:review"],
            Some((
                "pr-wake:8:oxstack/ox:42:1",
                &["Review requested changes"],
                &["ev:review"],
            )),
        );
        newer_gen_with_wake.generation = 8;
        let merged_cross_union = merge_duplicate_watch(older_gen_with_wake, newer_gen_with_wake);
        let pw_cross_union = merged_cross_union
            .pending_wake
            .expect("cross-generation pending_wakes must union");
        assert!(
            pw_cross_union
                .reasons
                .contains(&"Review requested changes".to_owned())
        );
        assert!(pw_cross_union.reasons.contains(&"CI failed".to_owned()));
        assert!(pw_cross_union.event_keys.contains(&"ev:review".to_owned()));
        assert!(pw_cross_union.event_keys.contains(&"ev:ci-fail".to_owned()));
        assert_eq!(pw_cross_union.delivery_id, "pr-wake:8:oxstack/ox:42:1:m2");
    }
}
