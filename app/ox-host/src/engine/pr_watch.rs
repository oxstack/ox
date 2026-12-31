//! Host-polled GitHub pull request watcher (`watch_ox_pr`) backed by local `gh`.
//!
//! Runs completely behind NAT without webhook ingress, stores active/paused watches
//! in a rollback-safe sidecar (`pr-watches-v1.json`) that preserves unknown fields,
//! deduplicates reported events, enforces a bounded wake cap, and never grants
//! push or merge authority to the woken session.
use crate::subproc::{self, SubprocCommand};
use ox_desk_core::{
    host_protocol::Scope,
    pr_watch::{
        DEFAULT_INTERVAL_SECS, DEFAULT_MAX_WAKES, PrFailedCheck, PrWatchCall, PrWatchSpec,
        PrWatchView,
    },
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::{
    collections::{HashMap, VecDeque},
    ffi::{OsStr, OsString},
    fs, io,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

pub(crate) const SIDECAR_FILE: &str = "pr-watches-v1.json";
const SIDECAR_VERSION: u32 = 1;
const GH_TIMEOUT: Duration = Duration::from_secs(15);
const GH_STDOUT_CAP: usize = 256 * 1024;
const GH_STDERR_CAP: usize = 16 * 1024;
const MAX_REPORTED_EVENTS: usize = 256;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct SidecarOnDisk {
    #[serde(default = "default_version")]
    version: u32,
    #[serde(default)]
    watches: Vec<StoredPrWatch>,
    #[serde(flatten)]
    extra: Map<String, Value>,
}

fn default_version() -> u32 {
    SIDECAR_VERSION
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct StoredPrWatch {
    pub scope: Scope,
    pub thread: String,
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
    pub view: PrWatchView,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl StoredPrWatch {
    fn record_event(&mut self, key: String) -> bool {
        if self.reported_events.iter().any(|existing| existing == &key) {
            return false;
        }
        if self.reported_events.len() >= MAX_REPORTED_EVENTS {
            self.reported_events.pop_front();
        }
        self.reported_events.push_back(key);
        true
    }
}

/// Runtime state held by `Engine` for active PR watches.
pub(crate) struct PrWatchStore {
    state_dir: PathBuf,
    entries: HashMap<(Scope, String), StoredPrWatch>,
    next_poll: HashMap<(Scope, String), Instant>,
    polling_in_flight: bool,
    extra: Map<String, Value>,
}

impl PrWatchStore {
    pub(crate) fn open(state_dir: &Path) -> Self {
        let path = state_dir.join(SIDECAR_FILE);
        let disk: SidecarOnDisk = fs::read(&path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        let now = Instant::now();
        let mut entries = HashMap::new();
        let mut next_poll = HashMap::new();
        for watch in disk.watches {
            let key = (watch.scope.clone(), watch.thread.clone());
            if watch.watching {
                // Stagger initial post-restart check slightly so boot stays instant.
                next_poll.insert(key.clone(), now + Duration::from_secs(5));
            }
            entries.insert(key, watch);
        }
        Self {
            state_dir: state_dir.to_path_buf(),
            entries,
            next_poll,
            polling_in_flight: false,
            extra: disk.extra,
        }
    }

    pub(crate) fn save(&self) -> io::Result<()> {
        let path = self.state_dir.join(SIDECAR_FILE);
        if self.entries.is_empty() && self.extra.is_empty() {
            match fs::remove_file(&path) {
                Ok(()) => return Ok(()),
                Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
                Err(e) => return Err(e),
            }
        }
        let mut watches: Vec<StoredPrWatch> = self.entries.values().cloned().collect();
        watches.sort_by(|a, b| {
            a.scope
                .project
                .cmp(&b.scope.project)
                .then_with(|| a.scope.route.label().cmp(&b.scope.route.label()))
                .then_with(|| a.thread.cmp(&b.thread))
        });
        let disk = SidecarOnDisk {
            version: SIDECAR_VERSION,
            watches,
            extra: self.extra.clone(),
        };
        ox_desk_core::state_file::write_json(&path, &disk)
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

    pub(crate) fn next_deadline(&self) -> Option<Instant> {
        if self.polling_in_flight {
            return None;
        }
        self.entries
            .iter()
            .filter(|(_, w)| w.watching)
            .filter_map(|(k, _)| self.next_poll.get(k).copied())
            .min()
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
        spec: &PrWatchSpec,
        probe: GhPrSnapshot,
        now_unix: i64,
    ) -> io::Result<PrWatchView> {
        let key = (scope.clone(), thread.clone());
        let interval_secs = spec.normalized_interval();
        let max_wakes = spec.normalized_max_wakes();
        let mut reported = VecDeque::new();
        for event in &probe.events {
            if reported.len() < MAX_REPORTED_EVENTS {
                reported.push_back(event.key.clone());
            }
        }
        let terminal = matches!(probe.view.state.as_str(), "MERGED" | "CLOSED");
        let paused_reason = terminal.then(|| format!("PR {}", probe.view.state.to_lowercase()));
        let mut entry = match self.entries.remove(&key) {
            Some(mut existing) if existing.view.number == probe.view.number => {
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
                    existing.record_event(ev.key);
                }
                existing.view = probe.view;
                existing
            }
            _ => StoredPrWatch {
                scope: scope.clone(),
                thread: thread.clone(),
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
                view: probe.view,
                extra: Map::new(),
            },
        };
        entry.view.watching = entry.watching;
        entry.view.paused_reason.clone_from(&entry.paused_reason);
        entry.view.wake_count = entry.wake_count;
        entry.view.max_wakes = entry.max_wakes;
        entry.view.interval_secs = entry.interval_secs;
        entry.view.last_checked_at = Some(now_unix);
        entry.view.last_error = None;

        let view = entry.view.clone();
        if entry.watching {
            self.next_poll.insert(
                key.clone(),
                Instant::now() + Duration::from_secs(entry.interval_secs),
            );
        } else {
            self.next_poll.remove(&key);
        }
        self.entries.insert(key, entry);
        self.save()?;
        Ok(view)
    }

    pub(crate) fn remove(
        &mut self,
        scope: &Scope,
        thread: &str,
        pr: Option<u64>,
    ) -> io::Result<bool> {
        let key = (scope.clone(), thread.to_owned());
        if let Some(target_pr) = pr
            && self
                .entries
                .get(&key)
                .is_some_and(|existing| existing.view.number != target_pr)
        {
            return Ok(false);
        }
        let removed = self.entries.remove(&key).is_some();
        self.next_poll.remove(&key);
        if removed {
            self.save()?;
        }
        Ok(removed)
    }

    /// Apply background poll results, returning `(scope, thread, optional_wake_prompt)`.
    pub(crate) fn apply_poll_results(
        &mut self,
        results: Vec<PollOutcome>,
        now_unix: i64,
    ) -> io::Result<Vec<(Scope, String, Option<String>)>> {
        self.polling_in_flight = false;
        let mut updates = Vec::new();
        let mut dirty = false;

        for outcome in results {
            let key = (outcome.scope.clone(), outcome.thread.clone());
            let Some(entry) = self.entries.get_mut(&key) else {
                continue;
            };
            if !entry.watching {
                continue;
            }
            let next_at = Instant::now() + Duration::from_secs(entry.interval_secs.max(60));
            self.next_poll.insert(key.clone(), next_at);

            match outcome.snapshot {
                Err(err) => {
                    entry.view.last_checked_at = Some(now_unix);
                    entry.view.last_error = Some(err);
                    dirty = true;
                    updates.push((outcome.scope, outcome.thread, None));
                }
                Ok(mut snap) => {
                    dirty = true;
                    let mut new_reasons = Vec::new();
                    if entry.was_in_merge_queue && !snap.in_merge_queue && snap.view.state == "OPEN"
                    {
                        let mq_key = format!("mq_ejected:{}", snap.head_oid);
                        if entry.record_event(mq_key) {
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
                        if entry.record_event(ev.key) {
                            new_reasons.push(ev.summary);
                        }
                    }

                    if matches!(snap.view.state.as_str(), "MERGED" | "CLOSED") {
                        entry.watching = false;
                        entry.paused_reason =
                            Some(format!("PR {}", snap.view.state.to_lowercase()));
                        self.next_poll.remove(&key);
                    }

                    let wake_prompt =
                        if !new_reasons.is_empty() && entry.wake_count < entry.max_wakes {
                            entry.wake_count += 1;
                            if entry.wake_count >= entry.max_wakes {
                                entry.watching = false;
                                entry.paused_reason = Some(format!(
                                    "Paused at {}/{} wakes",
                                    entry.wake_count, entry.max_wakes
                                ));
                                self.next_poll.remove(&key);
                            }
                            Some(format_wake_prompt(
                                &snap.view,
                                &new_reasons,
                                entry.wake_count,
                                entry.max_wakes,
                                !entry.watching,
                            ))
                        } else {
                            None
                        };

                    snap.view.watching = entry.watching;
                    snap.view.paused_reason.clone_from(&entry.paused_reason);
                    snap.view.wake_count = entry.wake_count;
                    snap.view.max_wakes = entry.max_wakes;
                    snap.view.interval_secs = entry.interval_secs;
                    snap.view.last_checked_at = Some(now_unix);
                    snap.view.last_error = None;
                    entry.view = snap.view;

                    updates.push((outcome.scope, outcome.thread, wake_prompt));
                }
            }
        }
        if dirty {
            self.save()?;
        }
        Ok(updates)
    }
}

/// Merge `other/pr-watches-v1.json` into `state/pr-watches-v1.json` during dual-engine takeover.
pub(crate) fn absorb_sidecar(state: &Path, other: &Path) -> io::Result<()> {
    let other_path = other.join(SIDECAR_FILE);
    let theirs: SidecarOnDisk = match fs::File::open(&other_path) {
        Ok(f) => serde_json::from_reader(io::BufReader::new(f))?,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    if theirs.watches.is_empty() && theirs.extra.is_empty() {
        return Ok(());
    }
    let state_path = state.join(SIDECAR_FILE);
    let mut ours: SidecarOnDisk = match fs::File::open(&state_path) {
        Ok(f) => serde_json::from_reader(io::BufReader::new(f))?,
        Err(e) if e.kind() == io::ErrorKind::NotFound => SidecarOnDisk {
            version: SIDECAR_VERSION,
            watches: Vec::new(),
            extra: Map::new(),
        },
        Err(e) => return Err(e),
    };
    for (k, v) in theirs.extra {
        ours.extra.entry(k).or_insert(v);
    }
    for watch in theirs.watches {
        if !ours
            .watches
            .iter()
            .any(|w| w.scope == watch.scope && w.thread == watch.thread)
        {
            ours.watches.push(watch);
        }
    }
    ox_desk_core::state_file::write_json(&state_path, &ours)
}

#[derive(Clone, Debug)]
pub(crate) struct PollJob {
    pub scope: Scope,
    pub thread: String,
    pub cwd: PathBuf,
    pub selector: Option<String>,
    pub repo_override: Option<String>,
}

#[derive(Debug)]
pub(crate) struct PollOutcome {
    pub scope: Scope,
    pub thread: String,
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
    for reason in reasons {
        lines.push(format!("- {reason}"));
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

/// Probe a pull request via local `gh pr view` (and `gh api` for inline review comments).
pub(crate) fn probe_gh_pr(
    path_var: &OsStr,
    cwd: &Path,
    selector: Option<&str>,
    repo_override: Option<&str>,
) -> Result<GhPrSnapshot, String> {
    let gh = subproc::find_executable(path_var, "gh").ok_or_else(|| {
        "GitHub CLI (`gh`) is not installed in the host PATH. Install `gh` and run `gh auth login`."
            .to_owned()
    })?;

    let (normalized_selector, inferred_repo) = split_selector(selector, repo_override);
    let mut args: Vec<OsString> = vec!["pr".into(), "view".into()];
    if let Some(sel) = &normalized_selector {
        args.push(sel.into());
    }
    if let Some(repo) = &inferred_repo {
        args.push("--repo".into());
        args.push(repo.into());
    }
    args.push("--json".into());
    args.push(
        "number,title,url,state,isDraft,mergeable,mergeStateStatus,reviewDecision,statusCheckRollup,reviews,comments,headRefOid"
            .into(),
    );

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

    // Best-effort fetch of inline diff review comments via `gh api` when `owner/repo` is known.
    let inline_comments = if repo.contains('/') {
        let endpoint = format!("repos/{repo}/pulls/{number}/comments?per_page=30");
        subproc::run(
            SubprocCommand::Argv {
                program: gh,
                args: vec!["api".into(), endpoint.into()],
            },
            exec_dir,
            &envs,
            Duration::from_secs(10),
            GH_STDOUT_CAP,
            GH_STDERR_CAP,
            None,
        )
        .ok()
        .filter(|res| res.exit_code == Some(0))
        .and_then(|res| serde_json::from_slice::<Value>(&res.stdout).ok())
    } else {
        None
    };

    Ok(parse_gh_pr_json(&doc, repo, inline_comments.as_ref()))
}

fn split_selector(
    selector: Option<&str>,
    repo_override: Option<&str>,
) -> (Option<String>, Option<String>) {
    let repo_override = repo_override
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let Some(raw) = selector.map(str::trim).filter(|s| !s.is_empty()) else {
        return (None, repo_override);
    };
    if let Some(num) = raw.strip_prefix('#') {
        return (Some(num.trim().to_owned()), repo_override);
    }
    if !raw.contains("://")
        && let Some((owner_repo, num)) = raw.split_once('#')
        && owner_repo.contains('/')
        && !num.trim().is_empty()
    {
        return (
            Some(num.trim().to_owned()),
            repo_override.or_else(|| Some(owner_repo.trim().to_owned())),
        );
    }
    (Some(raw.to_owned()), repo_override)
}

fn repo_from_github_url(url: &str) -> Option<String> {
    let after_scheme = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))?;
    let parts: Vec<&str> = after_scheme.split('/').collect();
    if parts.len() >= 5 && parts[3] == "pull" {
        Some(format!("{}/{}", parts[1], parts[2]))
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

/// Asynchronous message payloads sent back to `Engine`.
pub(crate) enum PrWatchAsync {
    Watched {
        scope: Scope,
        thread: String,
        spec: PrWatchSpec,
        reply: Option<super::Replier>,
        result: Box<Result<GhPrSnapshot, String>>,
    },
    Polled(Vec<PollOutcome>),
}

impl super::Engine {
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
                if !spec.is_valid() {
                    return self.answer(
                        reply,
                        Err("Provide a valid PR identifier, interval (60-300s), and wake cap (1-100)."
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
                self.spawn_pr_watch_probe(scope, session, spec, Some(reply));
                Ok(())
            }
        }
    }

    pub(super) fn spawn_pr_watch_probe(
        &self,
        scope: Scope,
        thread: String,
        spec: PrWatchSpec,
        reply: Option<super::Replier>,
    ) {
        let tx = self.tx.clone();
        let path_var = self.config.path.clone();
        let cwd = scope.project.clone();
        std::thread::Builder::new()
            .name("ox-pr-watch-probe".into())
            .spawn(move || {
                let result = probe_gh_pr(&path_var, &cwd, spec.pr.as_deref(), spec.repo.as_deref());
                let _ = tx.send(super::Message::PrWatch(Box::new(PrWatchAsync::Watched {
                    scope,
                    thread,
                    spec,
                    reply,
                    result: Box::new(result),
                })));
            })
            .ok();
    }

    pub(super) fn tick_pr_watches(&mut self) {
        let due = self.pr_watches.due_batch(Instant::now());
        if due.is_empty() {
            return;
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
    }

    pub(super) fn finish_pr_watch_async(&mut self, msg: PrWatchAsync) -> io::Result<()> {
        let now = super::now_unix();
        match msg {
            PrWatchAsync::Watched {
                scope,
                thread,
                spec,
                reply,
                result,
            } => match *result {
                Ok(snapshot) => {
                    match self.pr_watches.upsert_from_probe(
                        scope.clone(),
                        thread.clone(),
                        &spec,
                        snapshot,
                        now,
                    ) {
                        Ok(view) => {
                            self.refresh_session_pr_watch(&scope, &thread)?;
                            if let Some(reply) = reply {
                                self.answer(reply, Ok(json!({ "watch": view })))?;
                            }
                        }
                        Err(e) => {
                            if let Some(reply) = reply {
                                self.answer(reply, Err(e.to_string()))?;
                            }
                        }
                    }
                }
                Err(err) => {
                    if let Some(reply) = reply {
                        self.answer(reply, Err(err))?;
                    } else if let Some(live) = self.running.get_mut(&scope) {
                        live.store.post_notice(err);
                        self.process_scope(&scope, vec![], true)?;
                    }
                }
            },
            PrWatchAsync::Polled(outcomes) => {
                let updates = self.pr_watches.apply_poll_results(outcomes, now)?;
                for (scope, thread, wake) in updates {
                    self.refresh_session_pr_watch(&scope, &thread)?;
                    if let Some(prompt) = wake {
                        self.wake_session_advisory(&scope, &thread, prompt)?;
                    }
                }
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
    /// Reopens a cold scope if needed and queues a draft-preserving peer notice.
    pub(super) fn wake_session_advisory(
        &mut self,
        scope: &Scope,
        thread: &str,
        prompt: String,
    ) -> io::Result<()> {
        if self.draining.is_some() || self.update_reserved() {
            return Ok(());
        }
        if !self.running.contains_key(scope) {
            let _ = self.ensure(scope, self.config.prepare().ok());
        }
        if let Some(live) = self.running.get_mut(scope)
            && live.store.transcript(thread).is_none()
        {
            let _ = live
                .store
                .dispatch(ox_desk_core::actions::Action::SelectThread(
                    thread.to_owned(),
                ));
        }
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
                event_id: None,
            });
        })?;
        self.process_scope(scope, vec![], true)?;
        self.deliver_worker_notices()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ox_desk_core::runtime::Route;

    #[test]
    fn pr_watch_deduplicates_events_enforces_wake_cap_and_preserves_unknown_sidecar_fields() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let bin = root.join("bin");
        let state = root.join("state");
        let proj = root.join("repo");
        fs::create_dir_all(&bin).unwrap();
        fs::create_dir_all(&state).unwrap();
        fs::create_dir_all(&proj).unwrap();

        let gh_fixture = root.join("gh.json");
        let inline_fixture = root.join("inline.json");
        fs::write(&inline_fixture, "[]").unwrap();
        crate::executable::write(
            &bin.join("gh"),
            &format!(
                "#!/bin/sh\nif [ \"$1\" = 'api' ]; then exec /bin/cat '{}'; fi\nexec /bin/cat '{}'\n",
                inline_fixture.display(),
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

        // 1. Initial attach with all checks passing baselines current state without waking.
        write_pr("SUCCESS", "MERGEABLE", "CLEAN", json!([]));
        let path_var = bin.clone().into_os_string();
        let initial = probe_gh_pr(&path_var, &proj, Some("#812"), None).unwrap();
        assert_eq!(initial.view.number, 812);
        assert_eq!(initial.view.repo, "oxstack/ox");
        assert_eq!(initial.view.checks_passed, 2);
        assert_eq!(initial.view.checks_total, 2);

        let scope = Scope {
            project: proj.clone(),
            route: Route::CODEX_SUBSCRIPTION,
        };
        let mut store = PrWatchStore::open(&state);
        let spec = PrWatchSpec {
            pr: Some("#812".into()),
            repo: None,
            interval_secs: Some(60),
            max_wakes: Some(2),
            reset_wakes: false,
        };
        let view = store
            .upsert_from_probe(scope.clone(), "t1".into(), &spec, initial, 1000)
            .unwrap();
        assert!(view.watching);
        assert_eq!(view.summary_line(), "#812 · 2/2 checks · Watching");

        // 2. Inject unknown fields into pr-watches-v1.json and reload to verify rollback/forward safety.
        let mut raw: Value =
            serde_json::from_slice(&fs::read(state.join(SIDECAR_FILE)).unwrap()).unwrap();
        raw["future_top"] = json!("keep-me");
        raw["watches"][0]["future_watch_field"] = json!(42);
        fs::write(state.join(SIDECAR_FILE), serde_json::to_vec(&raw).unwrap()).unwrap();

        let mut store = PrWatchStore::open(&state);

        // 3. CI check fails -> wakes once with failed check name & URL.
        write_pr("FAILURE", "MERGEABLE", "QUEUED", json!([]));
        let snap1 = probe_gh_pr(&path_var, &proj, Some("812"), Some("oxstack/ox")).unwrap();
        let updates = store
            .apply_poll_results(
                vec![PollOutcome {
                    scope: scope.clone(),
                    thread: "t1".into(),
                    snapshot: Ok(snap1),
                }],
                1060,
            )
            .unwrap();
        let wake1 = updates[0].2.as_ref().expect("first CI failure must wake");
        assert!(wake1.contains("mac-desktop"));
        assert!(wake1.contains("https://example.invalid/2"));
        assert!(wake1.contains("never grants git push or PR merge permission"));

        // 4. Duplicate poll with exact same failure -> zero duplicate wake!
        let snap_dup = probe_gh_pr(&path_var, &proj, Some("812"), Some("oxstack/ox")).unwrap();
        let updates_dup = store
            .apply_poll_results(
                vec![PollOutcome {
                    scope: scope.clone(),
                    thread: "t1".into(),
                    snapshot: Ok(snap_dup),
                }],
                1120,
            )
            .unwrap();
        assert!(
            updates_dup[0].2.is_none(),
            "already-reported CI failure must not spam-wake"
        );

        // 5. Merge-queue ejection + conflict + Codex review -> wakes #2 and hits max_wakes=2 cap!
        write_pr(
            "FAILURE",
            "CONFLICTING",
            "DIRTY",
            json!([{"id": "rev-1", "state": "CHANGES_REQUESTED", "author": {"login": "chatgpt-codex-connector"}, "body": "P1: handle null field"}]),
        );
        let snap2 = probe_gh_pr(&path_var, &proj, Some("812"), Some("oxstack/ox")).unwrap();
        let updates2 = store
            .apply_poll_results(
                vec![PollOutcome {
                    scope: scope.clone(),
                    thread: "t1".into(),
                    snapshot: Ok(snap2),
                }],
                1180,
            )
            .unwrap();
        let wake2 = updates2[0]
            .2
            .as_ref()
            .expect("ejection + review + conflict must wake");
        assert!(wake2.contains("Ejected from the merge queue"));
        assert!(wake2.contains("CONFLICTING"));
        assert!(wake2.contains("chatgpt-codex-connector"));
        let paused_view = store.get(&scope, "t1").unwrap();
        assert!(!paused_view.watching);
        assert_eq!(paused_view.wake_count, 2);

        // Verify unknown fields survived rewrites!
        let reloaded: Value =
            serde_json::from_slice(&fs::read(state.join(SIDECAR_FILE)).unwrap()).unwrap();
        assert_eq!(reloaded["future_top"], json!("keep-me"));
        assert_eq!(reloaded["watches"][0]["future_watch_field"], json!(42));

        // 6. Re-arming with reset_wakes=true resets wake_count to 0 and resumes watching.
        let reset_spec = PrWatchSpec {
            reset_wakes: true,
            ..spec
        };
        let snap3 = probe_gh_pr(&path_var, &proj, Some("812"), Some("oxstack/ox")).unwrap();
        let resumed = store
            .upsert_from_probe(scope, "t1".into(), &reset_spec, snap3, 1240)
            .unwrap();
        assert!(resumed.watching);
        assert_eq!(resumed.wake_count, 0);
    }
}
