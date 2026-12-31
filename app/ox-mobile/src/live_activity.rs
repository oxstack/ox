//! App-local Live Activity session preview.
//!
//! The user can explicitly show one open conversation's generic status on the
//! lock screen from the conversation screen. The choice lives in memory only:
//! it is never persisted and nothing opts in by itself.
//!
//! The only values that reach the C shim are a phase name and a locally
//! computed start time. The host, project, route, thread, turn and request
//! identifiers stay in this process and are never encoded in a bridge call.
//! The phase comes from the replica's authoritative active turn and its
//! matching pending approval, never from a local "sending" guess.
//!
//! Calls with the same phase and timer anchor are de-duplicated. Fresh host updates can renew a
//! confirmed phase once per minute. After two minutes without a renewed phase,
//! the widget shows its neutral "Status unavailable" presentation.

use std::time::{Duration, Instant};

/// How long a confirmed phase may go without a refresh before the next sync
/// rewrites it. The Swift bridge marks content stale after 120 seconds, so a
/// one-minute refresh leaves room for a late sync.
pub(crate) const REFRESH_AFTER: Duration = Duration::from_secs(60);

pub(crate) struct ObservationTime {
    monotonic: Instant,
    epoch_seconds: f64,
}

#[cfg(all(target_os = "ios", feature = "live-activity"))]
impl ObservationTime {
    pub(crate) fn now() -> Self {
        use std::time::{SystemTime, UNIX_EPOCH};

        Self {
            monotonic: Instant::now(),
            epoch_seconds: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0.0, |elapsed| elapsed.as_secs_f64()),
        }
    }
}

/// The two active phases the preview can show. An idle conversation ends the
/// activity instead of displaying a third phase.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Phase {
    Running,
    NeedsApproval,
}

impl Phase {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::NeedsApproval => "needs_approval",
        }
    }
}

/// What the replica says about the tracked conversation.
///
/// `Running` and `NeedsApproval` carry a turn identifier for the local elapsed
/// timer only. It never leaves `Preview`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Observation {
    Running {
        turn: String,
    },
    NeedsApproval {
        turn: Option<String>,
    },
    /// The replica confirms no active turn and no matching pending ask.
    Idle,
    /// The link or the transcript cannot confirm anything right now.
    Unknown,
}

/// One absolute request for the C shim.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Command {
    /// Start a running activity at `started_at` epoch seconds.
    Start {
        started_at: f64,
    },
    /// Write an absolute phase. The bridge starts an activity when none exists
    /// yet, so the first `NeedsApproval` observation can use an update too.
    Update {
        phase: Phase,
        started_at: Option<f64>,
    },
    End,
}

/// The single conversation the user opted in for.
///
/// `K` is the caller's scope identity. It stays on this side of the C bridge.
pub(crate) struct Preview<K> {
    scope: K,
    thread: String,
    presentation: Option<(Phase, Option<f64>)>,
    fleet: Option<FleetSummary>,
    run: Option<String>,
    run_started_at: Option<f64>,
    last_sent_at: Option<Instant>,
    latest_replica: Option<Instant>,
}

impl<K: PartialEq> Preview<K> {
    pub(crate) fn new(scope: K, thread: String) -> Self {
        Self {
            scope,
            thread,
            presentation: None,
            fleet: None,
            run: None,
            run_started_at: None,
            last_sent_at: None,
            latest_replica: None,
        }
    }

    pub(crate) fn scope(&self) -> &K {
        &self.scope
    }

    pub(crate) fn thread(&self) -> &str {
        &self.thread
    }

    /// Whether an activity is currently shown, as opposed to only opted in
    /// while the conversation is idle.
    pub(crate) fn is_shown(&self) -> bool {
        self.presentation.is_some()
    }

    #[cfg(any(all(target_os = "ios", feature = "live-activity"), test))]
    pub(crate) fn turn(&self) -> Option<&str> {
        self.run.as_deref()
    }

    pub(crate) fn mark_replica(&mut self, observed_at: Instant) {
        self.latest_replica = Some(observed_at);
    }

    pub(crate) fn can_apply_read(&self, requested_at: Instant) -> bool {
        self.latest_replica
            .is_none_or(|observed| observed < requested_at)
    }

    /// Turn one authoritative observation into the next C call.
    ///
    /// `Unknown` deliberately returns nothing: the last confirmed phase stays
    /// on screen and goes stale on its own. `Idle` ends the activity once and
    /// leaves the opt-in alive so a later turn can start a new activity.
    pub(crate) fn observe(
        &mut self,
        observation: Observation,
        now: ObservationTime,
    ) -> Option<Command> {
        match observation {
            Observation::Unknown => None,
            Observation::Idle => self.end(),
            Observation::Running { turn } => {
                if self.run.as_deref() != Some(turn.as_str()) {
                    self.run = Some(turn);
                    self.last_sent_at = None;
                    self.run_started_at = Some(now.epoch_seconds);
                } else if self.run_started_at.is_none() {
                    self.run_started_at = Some(now.epoch_seconds);
                }
                let started_at = self.run_started_at;
                self.show(Phase::Running, started_at, now.monotonic)
            }
            Observation::NeedsApproval { turn } => {
                // An approval that names a different turn begins a new run; its
                // elapsed anchor is unknown until that turn is observed running.
                if let Some(turn) = turn
                    && self.run.as_deref() != Some(turn.as_str())
                {
                    self.run = Some(turn);
                    self.last_sent_at = None;
                    self.run_started_at = None;
                }
                self.show(Phase::NeedsApproval, None, now.monotonic)
            }
        }
    }

    /// Observe both the tracked conversation's authoritative turn state and the
    /// optional aggregate fleet summary across active/paired sessions.
    ///
    /// Emits an update whenever aggregate fleet counts change while the tracked
    /// conversation is active (`Running` or `NeedsApproval`), even when the
    /// conversation's own `(phase, started_at)` did not change, while keeping
    /// single-session payloads (`fleet == None`) backward-compatible and never
    /// starting an activity for an `Idle` or `Unknown` conversation.
    #[cfg_attr(
        not(any(all(target_os = "ios", feature = "live-activity"), test)),
        allow(dead_code)
    )]
    pub(crate) fn observe_with_fleet(
        &mut self,
        observation: Observation,
        fleet: Option<FleetSummary>,
        now: ObservationTime,
    ) -> Option<(Command, Option<FleetSummary>)> {
        let normalized = fleet.and_then(FleetSummary::normalized);
        match observation {
            Observation::Unknown => None,
            Observation::Idle => self.end().map(|cmd| (cmd, None)),
            active @ (Observation::Running { .. } | Observation::NeedsApproval { .. }) => {
                let monotonic = now.monotonic;
                if let Some(cmd) = self.observe(active, now) {
                    self.fleet = normalized;
                    return Some((cmd, normalized));
                }
                let (phase, started_at) = self.presentation?;
                if self.fleet != normalized {
                    self.fleet = normalized;
                    self.last_sent_at = Some(monotonic);
                    return Some((Command::Update { phase, started_at }, normalized));
                }
                None
            }
        }
    }

    /// End the activity once. Ending an activity that is not shown does
    /// nothing, so leaving and switching away can call this freely.
    pub(crate) fn end(&mut self) -> Option<Command> {
        self.presentation.take()?;
        self.fleet = None;
        self.run = None;
        self.run_started_at = None;
        self.last_sent_at = None;
        Some(Command::End)
    }

    fn show(&mut self, phase: Phase, started_at: Option<f64>, now: Instant) -> Option<Command> {
        let refresh = self
            .last_sent_at
            .is_none_or(|last| now.duration_since(last) >= REFRESH_AFTER);
        let presentation = (phase, started_at);
        if self.presentation == Some(presentation) && !refresh {
            return None;
        }
        let first = self.presentation.is_none();
        self.presentation = Some(presentation);
        self.last_sent_at = Some(now);
        if first
            && phase == Phase::Running
            && let Some(started_at) = started_at
        {
            Some(Command::Start { started_at })
        } else {
            Some(Command::Update { phase, started_at })
        }
    }
}

/// Optional aggregate fleet counts shown when multiple sessions/workers are active.
#[cfg_attr(
    not(all(target_os = "ios", feature = "live-activity")),
    allow(dead_code)
)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct FleetSummary {
    pub(crate) working_count: u32,
    pub(crate) needs_you_count: u32,
    pub(crate) ready_count: u32,
}

#[cfg_attr(
    not(any(all(target_os = "ios", feature = "live-activity"), test)),
    allow(dead_code)
)]
impl FleetSummary {
    pub(crate) fn should_show(self) -> bool {
        let total = self
            .working_count
            .saturating_add(self.needs_you_count)
            .saturating_add(self.ready_count);
        total > 1 || self.ready_count > 0
    }

    pub(crate) fn normalized(self) -> Option<Self> {
        self.should_show().then_some(self)
    }

    pub(crate) fn headline(self) -> Option<String> {
        self.should_show().then(|| {
            ox_desk_core::mission_control::MissionCounts {
                working: self.working_count as usize,
                needs_you: self.needs_you_count as usize,
                ready_for_review: self.ready_count as usize,
            }
            .live_activity_headline()
        })
    }
}

#[cfg(all(target_os = "ios", feature = "live-activity"))]
unsafe extern "C" {
    fn ox_live_activity_start(started_at_epoch: f64);
    fn ox_live_activity_update(phase: *const std::ffi::c_char, started_at_epoch: f64);
    fn ox_live_activity_update_fleet(
        phase: *const std::ffi::c_char,
        started_at_epoch: f64,
        working_count: i32,
        needs_you_count: i32,
        ready_count: i32,
    );
    fn ox_live_activity_end();
}

/// Issue one absolute request to the Objective-C/Swift C shim.
///
/// `started_at` is `None` for a phase whose elapsed time is unknown; the shim
/// reads a non-positive value as "no timer". No other value crosses this
/// boundary.
#[cfg(all(target_os = "ios", feature = "live-activity"))]
#[allow(dead_code)]
pub(crate) fn issue(command: Command) {
    issue_with_fleet(command, None);
}

#[cfg(all(target_os = "ios", feature = "live-activity"))]
pub(crate) fn issue_with_fleet(command: Command, fleet: Option<FleetSummary>) {
    use std::ffi::CString;

    let fleet = fleet.filter(|f| f.should_show());
    match (command, fleet) {
        (Command::End, _) => unsafe { ox_live_activity_end() },
        (Command::Start { started_at }, Some(summary)) => {
            let phase = CString::new(Phase::Running.name()).expect("phase names contain no NUL");
            unsafe {
                ox_live_activity_update_fleet(
                    phase.as_ptr(),
                    started_at,
                    summary.working_count.min(i32::MAX as u32) as i32,
                    summary.needs_you_count.min(i32::MAX as u32) as i32,
                    summary.ready_count.min(i32::MAX as u32) as i32,
                );
            }
        }
        (Command::Update { phase, started_at }, Some(summary)) => {
            let phase = CString::new(phase.name()).expect("phase names contain no NUL");
            unsafe {
                ox_live_activity_update_fleet(
                    phase.as_ptr(),
                    started_at.unwrap_or(0.0),
                    summary.working_count.min(i32::MAX as u32) as i32,
                    summary.needs_you_count.min(i32::MAX as u32) as i32,
                    summary.ready_count.min(i32::MAX as u32) as i32,
                );
            }
        }
        (Command::Start { started_at }, None) => unsafe { ox_live_activity_start(started_at) },
        (Command::Update { phase, started_at }, None) => {
            let phase = CString::new(phase.name()).expect("phase names contain no NUL");
            unsafe {
                ox_live_activity_update(phase.as_ptr(), started_at.unwrap_or(0.0));
            }
        }
    }
}

#[cfg(all(target_os = "ios", feature = "live-activity"))]
pub(crate) mod remote {
    use super::{Command, FleetSummary, Phase};
    use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
    use gpui::{BackgroundExecutor, Task};
    use ox_desk_core::host_protocol::Scope;
    use ox_host_web::client::{self, PairedClient};
    use std::{
        ffi::{CString, c_char},
        sync::{
            Arc,
            atomic::{AtomicI64, AtomicU64, Ordering},
        },
        time::Duration,
    };

    static NEXT_GENERATION: AtomicU64 = AtomicU64::new(1);

    unsafe extern "C" {
        fn ox_live_activity_remote_show(generation: u64, phase: *const c_char, epoch_seconds: f64);
        fn ox_live_activity_remote_show_fleet(
            generation: u64,
            phase: *const c_char,
            epoch_seconds: f64,
            working_count: i32,
            needs_you_count: i32,
            ready_count: i32,
            headline: *const c_char,
        );
        fn ox_live_activity_copy_push_token(
            generation: u64,
            buffer: *mut c_char,
            capacity: usize,
        ) -> usize;
    }

    pub(crate) struct Registration {
        pub(crate) turn: String,
        client: PairedClient,
        id: String,
        generation: u64,
        anchor: Arc<AtomicI64>,
        _poll: Task<()>,
    }

    impl Registration {
        pub(crate) fn start(
            client: PairedClient,
            scope: Scope,
            thread: String,
            turn: String,
            executor: BackgroundExecutor,
        ) -> Option<Self> {
            let generation = NEXT_GENERATION.fetch_add(1, Ordering::Relaxed);
            let mut id = [0u8; 32];
            getrandom::fill(&mut id).ok()?;
            let id = URL_SAFE_NO_PAD.encode(id);
            let anchor = Arc::new(AtomicI64::new(0));
            let poll = executor.spawn(track(
                executor.clone(),
                client.clone(),
                scope,
                thread,
                turn.clone(),
                id.clone(),
                generation,
                anchor.clone(),
            ));
            Some(Self {
                turn,
                client,
                id,
                generation,
                anchor,
                _poll: poll,
            })
        }

        pub(crate) fn show(&self, command: Command, fleet: Option<FleetSummary>) {
            let (phase, started_at) = match command {
                Command::Start { started_at } => (Phase::Running, Some(started_at)),
                Command::Update { phase, started_at } => (phase, started_at),
                Command::End => return,
            };
            if let Some(started_at) = started_at {
                self.anchor.store(started_at as i64, Ordering::Relaxed);
            }
            let phase = CString::new(phase.name()).expect("phase names contain no NUL");
            if let Some(summary) = fleet.and_then(FleetSummary::normalized) {
                let headline = summary.headline().and_then(|s| CString::new(s).ok());
                let headline_ptr = headline.as_ref().map_or(std::ptr::null(), |s| s.as_ptr());
                unsafe {
                    ox_live_activity_remote_show_fleet(
                        self.generation,
                        phase.as_ptr(),
                        started_at.unwrap_or(0.0),
                        summary.working_count.min(i32::MAX as u32) as i32,
                        summary.needs_you_count.min(i32::MAX as u32) as i32,
                        summary.ready_count.min(i32::MAX as u32) as i32,
                        headline_ptr,
                    );
                }
            } else {
                unsafe {
                    ox_live_activity_remote_show(
                        self.generation,
                        phase.as_ptr(),
                        started_at.unwrap_or(0.0),
                    );
                }
            }
        }
    }

    impl Drop for Registration {
        fn drop(&mut self) {
            if let Ok(runtime) = client::runtime() {
                let client = self.client.clone();
                let request = serde_json::json!({"action":"stop_live_activity","activity":self.id});
                runtime.spawn(async move {
                    let _ = client.settings(request).await;
                });
            }
        }
    }

    fn token(generation: u64) -> Option<String> {
        let mut bytes = [0u8; 200];
        let length = unsafe {
            ox_live_activity_copy_push_token(generation, bytes.as_mut_ptr().cast(), bytes.len())
        };
        let bytes = bytes.get(..length)?;
        (bytes.len() >= 64
            && bytes
                .iter()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(byte)))
        .then(|| String::from_utf8(bytes.to_vec()).ok())
        .flatten()
    }

    async fn track(
        executor: BackgroundExecutor,
        client: PairedClient,
        scope: Scope,
        thread: String,
        turn: String,
        id: String,
        generation: u64,
        anchor: Arc<AtomicI64>,
    ) {
        let mut previous = None;
        let mut failures = 0;
        let mut tracked = false;
        let mut offered_anchor = 0;
        let mut anchor_failures = 0;
        let mut fast_polls = 8u8;
        loop {
            let delay = if fast_polls > 0 && previous.is_none() {
                Duration::from_secs(2)
            } else {
                Duration::from_secs(10)
            };
            executor.timer(delay).await;
            fast_polls = fast_polls.saturating_sub(1);
            let Some(token) = token(generation) else {
                continue;
            };
            if previous.as_ref() != Some(&token) {
                previous = Some(token.clone());
                failures = 0;
                tracked = false;
            }
            if !tracked && failures < 3 {
                let request = serde_json::json!({
                    "action": "track_live_activity", "scope": scope, "thread": thread,
                    "turn": turn, "activity": id, "routing_token": token,
                });
                tracked = super::settings(client.clone(), request)
                    .await
                    .is_ok_and(|result| result["tracking"] == true);
                if !tracked {
                    failures += 1;
                }
            }
            let started_at = anchor.load(Ordering::Relaxed);
            if tracked && started_at > 0 && offered_anchor != started_at && anchor_failures < 3 {
                let request = serde_json::json!({
                    "action": "set_live_activity_anchor", "activity": id, "started_at": started_at,
                });
                if super::settings(client.clone(), request)
                    .await
                    .is_ok_and(|result| result["tracking"] == true)
                {
                    offered_anchor = started_at;
                    anchor_failures = 0;
                } else {
                    anchor_failures += 1;
                }
            }
        }
    }
}

/// The GPUI executor provides timing and UI work. The paired client's HTTP
/// requests use Tokio, and a dropped UI task must also cancel its request.
#[cfg(all(target_os = "ios", feature = "live-activity"))]
pub(crate) async fn settings(
    client: ox_host_web::client::PairedClient,
    request: serde_json::Value,
) -> std::io::Result<serde_json::Value> {
    struct AbortOnDrop<F: Fn()>(F);
    impl<F: Fn()> Drop for AbortOnDrop<F> {
        fn drop(&mut self) {
            (self.0)();
        }
    }

    let task = ox_host_web::client::runtime()?.spawn(async move { client.settings(request).await });
    let abort = task.abort_handle();
    let _cancel = AbortOnDrop(move || abort.abort());
    task.await.map_err(std::io::Error::other)?
}

#[cfg(test)]
mod tests {
    use super::*;

    fn preview() -> Preview<&'static str> {
        Preview::new("scope", "thread".to_owned())
    }

    fn time(seconds: f64) -> ObservationTime {
        static BASE: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
        ObservationTime {
            monotonic: *BASE.get_or_init(Instant::now) + Duration::from_secs_f64(seconds),
            epoch_seconds: seconds,
        }
    }

    fn running(turn: &str) -> Observation {
        Observation::Running {
            turn: turn.to_owned(),
        }
    }

    fn approval(turn: Option<&str>) -> Observation {
        Observation::NeedsApproval {
            turn: turn.map(str::to_owned),
        }
    }

    #[test]
    fn tracks_only_the_opted_in_scope_and_thread() {
        let preview = preview();
        assert_eq!(preview.scope(), &"scope");
        assert_eq!(preview.thread(), "thread");
        assert_ne!(preview.scope(), &"other");
        assert_ne!(preview.thread(), "other");
        assert!(!preview.is_shown());
    }

    #[test]
    fn starts_a_running_conversation_once() {
        let mut preview = preview();
        assert_eq!(
            preview.observe(running("turn-1"), time(1_000.0)),
            Some(Command::Start {
                started_at: 1_000.0
            })
        );
        assert!(preview.is_shown());
        assert_eq!(preview.observe(running("turn-1"), time(1_001.0)), None);
    }

    #[test]
    fn a_new_running_turn_updates_the_anchor_without_waiting_for_a_refresh() {
        let mut preview = preview();
        preview.observe(running("turn-1"), time(1_000.0));
        assert_eq!(
            preview.observe(running("turn-2"), time(1_010.0)),
            Some(Command::Update {
                phase: Phase::Running,
                started_at: Some(1_010.0),
            })
        );
        assert_eq!(preview.observe(running("turn-2"), time(1_011.0)), None);
    }

    #[test]
    fn a_new_turn_needs_a_new_activity_even_when_its_phase_and_clock_match() {
        let mut preview = preview();
        preview.observe(running("turn-1"), time(1_000.0));
        assert!(preview.observe(running("turn-2"), time(1_000.0)).is_some());
        preview.observe(approval(Some("turn-2")), time(1_001.0));
        assert!(
            preview
                .observe(approval(Some("turn-3")), time(1_002.0))
                .is_some()
        );
    }

    #[test]
    fn refreshes_a_confirmed_phase_before_it_goes_stale() {
        let mut preview = preview();
        preview.observe(running("turn-1"), time(1_000.0));
        assert_eq!(
            preview.observe(
                running("turn-1"),
                time(1_000.0 + REFRESH_AFTER.as_secs_f64() - 0.001)
            ),
            None
        );
        assert_eq!(
            preview.observe(
                running("turn-1"),
                time(1_000.0 + REFRESH_AFTER.as_secs_f64())
            ),
            Some(Command::Update {
                phase: Phase::Running,
                started_at: Some(1_000.0),
            })
        );
    }

    #[test]
    fn a_wall_clock_rollback_does_not_starve_the_refresh() {
        let mut preview = preview();
        preview.observe(running("turn-1"), time(2_000.0));
        assert_eq!(
            preview.observe(
                running("turn-1"),
                ObservationTime {
                    epoch_seconds: 1_000.0,
                    ..time(2_000.0 + REFRESH_AFTER.as_secs_f64())
                }
            ),
            Some(Command::Update {
                phase: Phase::Running,
                started_at: Some(2_000.0),
            })
        );
    }

    #[test]
    fn a_slow_read_cannot_overwrite_a_newer_replica_frame() {
        let mut preview = preview();
        let began = Instant::now();
        assert!(preview.can_apply_read(began));
        preview.mark_replica(began + Duration::from_millis(1));
        assert!(!preview.can_apply_read(began));
        assert!(preview.can_apply_read(began + Duration::from_millis(2)));
    }

    #[test]
    fn shows_a_first_approval_without_a_timer() {
        let mut preview = preview();
        assert_eq!(
            preview.observe(approval(Some("turn-1")), time(2_000.0)),
            Some(Command::Update {
                phase: Phase::NeedsApproval,
                started_at: None,
            })
        );
        assert_eq!(
            preview.observe(running("turn-1"), time(2_010.0)),
            Some(Command::Update {
                phase: Phase::Running,
                started_at: Some(2_010.0),
            })
        );
    }

    #[test]
    fn keeps_the_run_anchor_across_an_approval() {
        let mut preview = preview();
        preview.observe(running("turn-1"), time(1_000.0));
        assert_eq!(
            preview.observe(approval(Some("turn-1")), time(1_100.0)),
            Some(Command::Update {
                phase: Phase::NeedsApproval,
                started_at: None,
            })
        );
        assert_eq!(
            preview.observe(running("turn-1"), time(1_200.0)),
            Some(Command::Update {
                phase: Phase::Running,
                started_at: Some(1_000.0),
            })
        );
    }

    #[test]
    fn an_approval_for_a_new_turn_resets_the_elapsed_anchor() {
        let mut preview = preview();
        preview.observe(running("turn-1"), time(1_000.0));
        preview.observe(approval(Some("turn-2")), time(1_100.0));
        assert_eq!(
            preview.observe(running("turn-2"), time(1_200.0)),
            Some(Command::Update {
                phase: Phase::Running,
                started_at: Some(1_200.0),
            })
        );
    }

    #[test]
    fn ends_once_on_authoritative_idle() {
        let mut preview = preview();
        preview.observe(running("turn-1"), time(1_000.0));
        assert_eq!(
            preview.observe(Observation::Idle, time(1_010.0)),
            Some(Command::End)
        );
        assert!(!preview.is_shown());
        assert_eq!(preview.observe(Observation::Idle, time(1_020.0)), None);
    }

    #[test]
    fn an_idle_opt_in_waits_and_starts_with_the_next_turn() {
        let mut preview = preview();
        assert_eq!(preview.observe(Observation::Idle, time(1_000.0)), None);
        assert_eq!(
            preview.observe(running("turn-2"), time(1_050.0)),
            Some(Command::Start {
                started_at: 1_050.0
            })
        );
    }

    #[test]
    fn a_lost_link_neither_ends_nor_refreshes_the_preview() {
        let mut preview = preview();
        preview.observe(running("turn-1"), time(1_000.0));
        assert_eq!(preview.observe(Observation::Unknown, time(1_100.0)), None);
        assert!(
            preview.is_shown(),
            "a lost link keeps the last confirmed phase visible"
        );
        assert_eq!(
            preview.observe(running("turn-1"), time(1_200.0)),
            Some(Command::Update {
                phase: Phase::Running,
                started_at: Some(1_000.0),
            })
        );
    }

    #[test]
    fn a_different_turn_after_a_lost_link_gets_a_new_anchor() {
        let mut preview = preview();
        preview.observe(running("turn-1"), time(1_000.0));
        preview.observe(Observation::Unknown, time(1_100.0));
        assert_eq!(
            preview.observe(running("turn-2"), time(1_200.0)),
            Some(Command::Update {
                phase: Phase::Running,
                started_at: Some(1_200.0),
            })
        );
    }

    #[test]
    fn ending_and_restarting_uses_a_new_anchor() {
        let mut preview = preview();
        preview.observe(running("turn-1"), time(1_000.0));
        preview.observe(Observation::Idle, time(1_100.0));
        assert_eq!(
            preview.observe(running("turn-2"), time(1_200.0)),
            Some(Command::Start {
                started_at: 1_200.0
            })
        );
    }

    #[test]
    fn end_is_idempotent() {
        let mut preview = preview();
        assert_eq!(preview.end(), None);
        preview.observe(approval(None), time(1_000.0));
        assert_eq!(preview.end(), Some(Command::End));
        assert_eq!(preview.end(), None);
    }

    #[test]
    fn phase_names_match_the_swift_model() {
        assert_eq!(Phase::Running.name(), "running");
        assert_eq!(Phase::NeedsApproval.name(), "needs_approval");
    }

    #[test]
    fn fleet_count_changes_emit_updates_without_changing_turn_registration_or_single_session_payload()
     {
        let mut preview = preview();
        let single_running = FleetSummary {
            working_count: 1,
            needs_you_count: 0,
            ready_count: 0,
        };
        assert!(!single_running.should_show());
        assert_eq!(single_running.normalized(), None);
        assert_eq!(single_running.headline(), None);

        // Idle conversation never starts a Live Activity even if other fleet sessions are active.
        let fleet_two = FleetSummary {
            working_count: 2,
            needs_you_count: 1,
            ready_count: 0,
        };
        assert_eq!(
            preview.observe_with_fleet(Observation::Idle, Some(fleet_two), time(990.0)),
            None
        );

        // Single-session start preserves backward-compatible `None` fleet payload.
        assert_eq!(
            preview.observe_with_fleet(running("turn-1"), Some(single_running), time(1_000.0)),
            Some((
                Command::Start {
                    started_at: 1_000.0
                },
                None
            ))
        );
        assert_eq!(preview.turn(), Some("turn-1"));
        assert_eq!(
            preview.observe_with_fleet(running("turn-1"), Some(single_running), time(1_001.0)),
            None
        );

        // Aggregate fleet counts change while tracked conversation stays on turn-1:
        // must emit an immediate Update carrying FleetSummary + headline without changing turn!
        assert_eq!(
            fleet_two.headline().as_deref(),
            Some("2 working · 1 needs you")
        );
        assert_eq!(
            preview.observe_with_fleet(running("turn-1"), Some(fleet_two), time(1_002.0)),
            Some((
                Command::Update {
                    phase: Phase::Running,
                    started_at: Some(1_000.0),
                },
                Some(fleet_two),
            ))
        );
        assert_eq!(
            preview.turn(),
            Some("turn-1"),
            "turn identity must remain stable so paired-host Registration is reused"
        );
        // Duplicate fleet counts within refresh window are deduplicated.
        assert_eq!(
            preview.observe_with_fleet(running("turn-1"), Some(fleet_two), time(1_003.0)),
            None
        );

        // Ready count increase triggers another update on the same turn.
        let fleet_with_ready = FleetSummary {
            working_count: 1,
            needs_you_count: 0,
            ready_count: 2,
        };
        assert_eq!(
            fleet_with_ready.headline().as_deref(),
            Some("1 working · 2 ready")
        );
        assert_eq!(
            preview.observe_with_fleet(running("turn-1"), Some(fleet_with_ready), time(1_004.0)),
            Some((
                Command::Update {
                    phase: Phase::Running,
                    started_at: Some(1_000.0),
                },
                Some(fleet_with_ready),
            ))
        );

        // Returning to single-session drops fleet back to `None` immediately.
        assert_eq!(
            preview.observe_with_fleet(running("turn-1"), Some(single_running), time(1_005.0)),
            Some((
                Command::Update {
                    phase: Phase::Running,
                    started_at: Some(1_000.0),
                },
                None,
            ))
        );
        assert_eq!(preview.turn(), Some("turn-1"));

        // Ending clears turn and fleet cleanly.
        assert_eq!(
            preview.observe_with_fleet(Observation::Idle, Some(fleet_two), time(1_006.0)),
            Some((Command::End, None))
        );
        assert_eq!(preview.turn(), None);
    }
}
