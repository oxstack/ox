//! A workbench owns the visible state for one project and billing route.
use crate::appearance::Step;
use crate::kit::{SPACE_L, SPACE_M, SPACE_S, SPACE_XS};
use crate::platform::HostLink;
#[cfg(test)]
use crate::platform::open_store;
use crate::{activity, appearance::Palette, col, platform, row};
use gpui::{prelude::FluentBuilder, *};
use gpui_component::ActiveTheme as _;
use ox_desk_core::actions::Action as DeskAction;
use ox_desk_core::{
    inbox::Inbox,
    links::LinkEvent,
    pocket_arcade::{TurnStatus, TurnView, TurnWatch},
    store::{Connection, Route, Store},
};
use std::{
    collections::{HashMap, VecDeque},
    io::ErrorKind,
    path::PathBuf,
    time::{Duration, Instant},
};

mod browser_preview;
pub(crate) mod drafts;
pub(super) mod empty;
mod file_preview;
mod planner;
mod portable_task;
mod review;
pub(super) mod thread_menu;
mod usage;
mod worker;

const STABLE_CONNECTION: Duration = Duration::from_secs(10);
pub(super) const MAX_CACHED_TRANSCRIPT_VIEWS: usize = 4;
pub(super) const MAX_IDLE_EDITORS: usize = 6;
const MAX_BACKGROUND_TRANSCRIPT_VIEWS: usize = 1;
const MAX_BACKGROUND_IDLE_EDITORS: usize = 1;
const UNFOCUSED_STREAM_COALESCE: Duration = Duration::from_millis(250);

/// Record `key` as most-recently-used in `order` (front = newest, back = oldest).
pub(super) fn touch_lru<K: PartialEq>(order: &mut VecDeque<K>, key: K) {
    if order.front() == Some(&key) {
        return;
    }
    if let Some(pos) = order.iter().position(|existing| existing == &key) {
        order.remove(pos);
    }
    order.push_front(key);
}

/// Choose transcript view IDs to evict:
/// - always keep `active`
/// - immediately evict any non-active archived thread
/// - evict oldest non-active threads until at most `max_inactive` remain
pub(super) fn transcript_evictions(
    order: &mut VecDeque<String>,
    active: &str,
    archived: &std::collections::HashSet<String>,
    max_inactive: usize,
) -> Vec<String> {
    let mut evicted = Vec::new();
    let mut kept_inactive = 0usize;
    let mut next = VecDeque::with_capacity(order.len());
    while let Some(id) = order.pop_front() {
        if id == active {
            next.push_back(id);
        } else if archived.contains(&id) {
            evicted.push(id);
        } else if kept_inactive < max_inactive {
            kept_inactive += 1;
            next.push_back(id);
        } else {
            evicted.push(id);
        }
    }
    *order = next;
    evicted
}

/// Choose idle editor keys to evict:
/// - always keep `active` and any key for which `keep(&key)` returns true (non-empty draft / focused)
/// - evict oldest evictable keys until at most `max_idle` evictable entries remain
pub(super) fn editor_evictions(
    order: &mut VecDeque<Option<String>>,
    active: &Option<String>,
    max_idle: usize,
    mut keep: impl FnMut(&Option<String>) -> bool,
) -> Vec<Option<String>> {
    let mut evicted = Vec::new();
    let mut kept_idle = 0usize;
    let mut next = VecDeque::with_capacity(order.len());
    while let Some(key) = order.pop_front() {
        if &key == active || keep(&key) {
            next.push_back(key);
        } else if kept_idle < max_idle {
            kept_idle += 1;
            next.push_back(key);
        } else {
            evicted.push(key);
        }
    }
    *order = next;
    evicted
}

/// Choose idle background pane indices to hibernate:
/// - always keep `active` and any pane for which `keep(idx)` returns true
///   (e.g. unsent draft, live turn, pending approval, inline terminal, connecting)
/// - hibernate oldest evictable panes until at most `max_idle` evictable panes remain
pub(super) fn pane_hibernations(
    order: &mut VecDeque<usize>,
    active: usize,
    max_idle: usize,
    mut keep: impl FnMut(usize) -> bool,
) -> Vec<usize> {
    let mut hibernated = Vec::new();
    let mut kept_idle = 0usize;
    let mut next = VecDeque::with_capacity(order.len());
    while let Some(idx) = order.pop_front() {
        if idx == active || keep(idx) {
            next.push_back(idx);
        } else if kept_idle < max_idle {
            kept_idle += 1;
            next.push_back(idx);
        } else {
            hibernated.push(idx);
        }
    }
    *order = next;
    hibernated
}
const RETRY_DELAYS: [Duration; 3] = [
    Duration::from_secs(1),
    Duration::from_secs(3),
    Duration::from_secs(10),
];

#[derive(Default)]
struct ConnectionRetries {
    attempted: usize,
    ready_since: Option<Instant>,
}

impl ConnectionRetries {
    fn ready(&mut self, now: Instant) {
        self.ready_since.get_or_insert(now);
    }

    fn next_delay(&mut self, now: Instant) -> Option<Duration> {
        // A subscription that accepts a snapshot and immediately drops is
        // still part of the same interruption.
        if self
            .ready_since
            .take()
            .is_some_and(|since| now.duration_since(since) >= STABLE_CONNECTION)
        {
            self.attempted = 0;
        }
        let delay = *RETRY_DELAYS.get(self.attempted)?;
        self.attempted += 1;
        Some(delay)
    }
}

fn retryable_open_error(kind: ErrorKind) -> bool {
    use ErrorKind::*;
    matches!(
        kind,
        NotConnected
            | ConnectionRefused
            | ConnectionReset
            | ConnectionAborted
            | BrokenPipe
            | UnexpectedEof
            | TimedOut
            | WouldBlock
            | HostUnreachable
            | NetworkUnreachable
    )
}

fn reconnect_message(message: &str) -> String {
    match message {
        "" | "Session host disconnected" | "Connection closed" => {
            "Lost the connection to the session host. Press Reconnect to try again.".into()
        }
        "Incomplete or oversized host frame" => {
            "The session host sent an unreadable reply. Press Reconnect to try again.".into()
        }
        "Claude Code closed its output" => {
            "Claude Code stopped unexpectedly. Press Reconnect to start it again.".into()
        }
        _ => format!("Press Reconnect to try again. {message}"),
    }
}

/// The one-word state beside the thread title. It answers "is this session
/// live, waiting for me, quiet or over?" without reading the transcript.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HeaderState {
    Live,
    NeedsYou,
    Connecting,
    Idle,
    Ended,
}

impl HeaderState {
    fn of(store: Option<&Store>, connecting: bool) -> Self {
        let Some(store) = store else {
            return if connecting {
                Self::Connecting
            } else {
                Self::Idle
            };
        };
        let selected = store.selected();
        let active_turn = selected
            .and_then(|id| store.transcript(id))
            .is_some_and(|transcript| transcript.active_turn().is_some());
        let needs_you = selected.is_some_and(|selected| {
            store
                .asks()
                .iter()
                .any(|ask| ask.thread.as_deref() == Some(selected))
        });
        let status = selected
            .and_then(|id| store.catalog_row(id))
            .and_then(|row| row.status.as_ref())
            .and_then(|status| status.label());
        Self::classify(
            store.state(),
            connecting,
            selected.is_some(),
            active_turn,
            needs_you,
            status,
        )
    }

    /// The one decision, kept pure so a header test can prove every state.
    fn classify(
        connection: &Connection,
        connecting: bool,
        has_selection: bool,
        active_turn: bool,
        needs_you: bool,
        status: Option<&str>,
    ) -> Self {
        // A reconnect in flight outranks the last known state: the pill must not
        // say IDLE or ENDED while the host is being reached.
        if connecting || matches!(connection, Connection::Connecting) {
            return Self::Connecting;
        }
        match connection {
            Connection::Closed(_) | Connection::SignInRequired => return Self::Ended,
            Connection::Ready => {}
            Connection::Connecting => return Self::Connecting,
        }
        if !has_selection {
            return Self::Idle;
        }
        if needs_you {
            return Self::NeedsYou;
        }
        // The catalog can lag the transcript by an event; a streaming turn is
        // never IDLE while the ■ Stop control is showing.
        if active_turn {
            return Self::Live;
        }
        match status {
            Some("Needs you") => Self::NeedsYou,
            Some("Running") => Self::Live,
            Some("Error") => Self::Ended,
            _ => Self::Idle,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Live => "Live",
            Self::NeedsYou => "Needs you",
            Self::Connecting => "Connecting",
            Self::Idle => "Idle",
            Self::Ended => "Ended",
        }
    }

    fn color(self, p: Palette) -> u32 {
        match self {
            Self::Live => p.success,
            Self::NeedsYou => p.warning,
            Self::Connecting => p.accent,
            Self::Idle => p.muted,
            Self::Ended => p.error,
        }
    }
}

fn header_status(p: Palette, state: HeaderState) -> Div {
    let color = state.color(p);
    row()
        .flex_shrink_0()
        .gap(px(SPACE_XS))
        .child(div().size(px(5.)).bg(rgb(color)))
        .child(crate::small(p, state.label()).text_color(rgb(color)))
}

fn current_activity(
    store: &Store,
    show_reasoning: bool,
) -> Option<(activity::Scene, u64, Option<String>)> {
    use activity::Scene;
    use ox_desk_core::transcript::{
        Row,
        item::{Item, reasoning_parts},
    };
    let id = store.selected()?;
    if store
        .asks()
        .iter()
        .any(|ask| ask.thread.as_deref() == Some(id))
    {
        return Some((Scene::Waiting, 0, None));
    }
    let transcript = store.transcript(id)?;
    if transcript.is_loading() {
        return Some((Scene::Loading, 0, None));
    }
    let active = transcript.active_turn()?;
    let tail = transcript
        .len()
        .checked_sub(1)
        .and_then(|i| transcript.row(i));
    let key = match tail {
        Some(Row::Message(key)) => Some(key),
        Some(Row::Tools(group)) => group.back(),
        None => None,
    };
    let item = key
        .filter(|key| key.turn == active)
        .and_then(|key| transcript.entry(key));
    let detail = item.and_then(|entry| {
        let text = match &entry.item {
            Item::Reasoning { summary } if show_reasoning => reasoning_parts(summary).last()?,
            Item::AgentMessage {
                text,
                is_update: true,
            } => text,
            _ => return None,
        };
        text.lines()
            .map(str::trim)
            .find(|line| !line.is_empty())
            .map(str::to_owned)
    });
    Some((
        Scene::for_item(item.map(|entry| &entry.item)),
        activity::seed(id, active),
        detail,
    ))
}

/// A row-level action requested while a pane or thread was still opening.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::views) enum DeferredRowAction {
    Archive,
    End,
    GenerateTitle,
    FindInTranscript,
}

/// The width of Changes & plan until it is dragged.
const REVIEW_WIDTH: u32 = 360;

#[derive(Clone)]
pub(super) struct PendingActionApproval {
    pub action_name: String,
    pub prompt: ox_desk_core::host_protocol::HookApprovalPrompt,
}

pub struct Workbench {
    pub(super) workspace: Option<WeakEntity<crate::app::Workspace>>,
    pub(super) handoff_pending: Option<String>,
    pub(super) link: HostLink,
    workers: Entity<super::host::WorkerIndex>,
    pub(super) pending_local_command: Option<super::terminal_review::Pending>,
    pub(super) inline_terminals: HashMap<String, super::terminal_review::InlineTerminal>,
    pub(super) visible_inline_terminal: Option<EntityId>,
    worker_results_open: Option<String>,
    worker_history: Option<bool>,
    pub(super) enter_sends: bool,
    review: review::ReviewPane,
    browser_preview: Option<browser_preview::BrowserPreview>,
    file_preview: Option<file_preview::FilePreview>,
    file_preview_generation: u64,
    pub(super) review_width: u32,
    pub(super) pane_width: Pixels,
    session_tools_open: bool,
    pub(super) top_chrome: bool,
    pub(super) host_caption: Option<String>,
    pub(super) worker_update: Option<String>,
    resizing_review: bool,
    pub(super) mention_hosts: Vec<String>,
    pub(super) route_models: Entity<Vec<String>>,
    pub(super) model_picker: Option<super::route_chip::Picker>,
    /// When an outside press last closed the model panel.
    pub(super) picker_dismissed: Option<std::time::Instant>,
    thread_edit: Option<thread_menu::ThreadEdit>,
    pub(super) launch_request: Option<super::worker_sheet::LaunchKind>,
    /// The session a handoff on this host was last started from. Its confirmed
    /// target opens only while that session is still the one on screen.
    pub(super) handoff_source: Option<String>,
    pub(super) launch: Option<super::worker_sheet::Launch>,
    planner_sheet: Option<planner::PlannerSheet>,
    portable_sheet: Option<portable_task::PortableTaskSheet>,
    pub(super) move_picker: Option<super::session_move::Picker>,
    pub(super) launch_picker: Option<(
        super::worker_sheet::LaunchKind,
        Entity<super::model_picker::ModelPicker>,
        Subscription,
    )>,
    pub(super) project: PathBuf,
    pub(super) route: Route,
    pub(super) front: bool,
    pub(super) query: String,
    pending_new: bool,
    pending_error_report: Option<String>,
    pending_selection: Option<(ox_desk_core::store::ThreadRow, bool)>,
    /// Selected thread remembered when this background pane hibernates, so
    /// switching back to the pane directly restores the conversation shown before.
    hibernated_selection: Option<ox_desk_core::store::ThreadRow>,
    pending_row_action: Option<(String, DeferredRowAction)>,
    saved_drafts: Option<drafts::Saved>,
    draft_save: Option<Task<()>>,
    draft_save_gen: u64,
    last_draft_edit: Option<Instant>,
    pending_draft: Option<(String, Vec<ox_desk_core::mentions::ImageInput>)>,
    pub(super) store: Option<Store>,
    pub(super) launch_error: Option<String>,
    /// A non-error outcome to report ("Paste the command…"), kept apart from
    /// `launch_error` so a success never turns the header into a failure.
    pub(super) launch_notice: Option<String>,
    /// Connection error text the user already dismissed; clears on reconnect or new error.
    dismissed_connection_error: Option<String>,
    /// Whether the user dismissed the sign-in banner; resets on reconnect or ready state.
    dismissed_sign_in: bool,
    /// Failed handoff attempt IDs dismissed from the transcript banner.
    pub(super) dismissed_handoff_attempts: std::collections::HashSet<String>,
    /// Mention search error the user already dismissed; clears when a different error arrives.
    pub(super) dismissed_mention_error: Option<String>,
    pub(super) mention_task: Option<Task<()>>,
    /// Files held over the conversation by a drag from another application.
    pub(super) file_hover: Option<Vec<PathBuf>>,
    /// Where the inline terminal is on screen. It takes its own drops.
    pub(super) inline_terminal_bounds: std::rc::Rc<std::cell::Cell<Option<Bounds<Pixels>>>>,
    pub(super) keys: super::composer_keys::ComposerKeys,
    pub(super) pasted_images: super::composer_attachments::PastedImages,
    /// The attachment shown larger above the composer.
    pub(super) attachment_preview: Option<super::composer_attachments::OpenAttachment>,
    pub(super) image_work: HashMap<Option<String>, usize>,
    pub(super) pending_command: Option<(Option<String>, String)>,
    pub(super) connecting: bool,
    pub(super) awaiting_login: bool,
    retries: ConnectionRetries,
    retry_timer: Option<Task<()>>,
    first_frame: Option<Instant>,
    pub(super) stats: Option<Stats>,
    pub(super) wake: flume::Sender<()>,
    waiting_frame: Option<flume::Sender<()>>,
    pub(super) focus_editor_for: Option<Option<String>>,
    pub(super) editors: HashMap<Option<String>, Entity<gpui_component::input::TextareaState>>,
    pub(super) editor_order: VecDeque<Option<String>>,
    pub(super) file_size_cache: HashMap<PathBuf, Option<u64>>,
    pub(super) approval_focus: FocusHandle,
    visible_request: Option<ox_desk_core::runtime::RequestId>,
    pub(super) focused_ask: Option<ox_desk_core::runtime::RequestId>,
    pub(super) answer_fields:
        HashMap<ox_desk_core::runtime::RequestId, Vec<super::ask_sheet::AnswerField>>,
    pub(super) secret_fields:
        HashMap<ox_desk_core::runtime::RequestId, super::ask_sheet::SecretField>,
    pub(super) fire: Option<Entity<activity::Runner>>,
    pub(super) runner: Option<Entity<activity::Runner>>,
    output_rate_expiry: Option<Task<()>>,
    mascot: empty::Mascot,
    /// The selected thread's running turn at the last render, to notice it ending.
    last_turn: Option<(String, String)>,
    /// A just-ended turn's one-shot scene, kept until it has been seen once.
    /// The thread, the scene and the ended turn's seed.
    finale: Option<(String, activity::Scene, u64)>,
    pub(super) arcade_watch: TurnWatch,
    /// A game the agent interrupted, and its score. `Host` keeps the run itself.
    pub(super) paused_game: Option<(ox_desk_core::pocket_arcade::CartridgeGame, u16)>,
    finale_watch: Option<Subscription>,
    runner_play: Option<Subscription>,
    pub(super) transcript_views: HashMap<String, super::transcript::TranscriptView>,
    pub(super) transcript_view_order: VecDeque<String>,
    pub(super) repo_actions: Vec<ox_desk_core::host_protocol::RepoActionView>,
    action_busy: Option<String>,
    pending_action_approval: Option<PendingActionApproval>,
    dismissed_cache_compaction: HashMap<String, i64>,
    _pump: Task<()>,
}

pub(super) struct FocusSearch;
impl EventEmitter<FocusSearch> for Workbench {}
impl EventEmitter<ox_desk_core::error_report::ErrorReport> for Workbench {}
pub(super) struct ReconnectRequested;
impl EventEmitter<ReconnectRequested> for Workbench {}

pub(super) struct CatalogChanged;
impl EventEmitter<CatalogChanged> for Workbench {}
/// Ask the host to open a recorded parent session: the full scope travels with
/// the id so the target is reachable across checkouts and billing routes.
pub(super) struct OpenThread(pub super::host::ParentLink);
impl EventEmitter<OpenThread> for Workbench {}

pub(super) struct OpenOnPhone {
    pub scope: ox_desk_core::host_protocol::Scope,
    pub thread: String,
    pub title: String,
}
impl EventEmitter<OpenOnPhone> for Workbench {}

pub(super) struct OpenMemory;
impl EventEmitter<OpenMemory> for Workbench {}

pub(super) enum PausedGame {
    Resume,
    Dismiss,
}
impl EventEmitter<PausedGame> for Workbench {}

pub(super) struct OpenArcade(pub ox_desk_core::pocket_arcade::CartridgeGame);
impl EventEmitter<OpenArcade> for Workbench {}

#[derive(Default)]
pub(super) struct Stats {
    pub(super) drains: u64,
    pub(super) notifications: u64,
    pub(super) rows: u64,
    pub(super) spawns: u64,
    pub(super) stop_ns: u64,
    pub(super) painted: std::rc::Rc<std::cell::Cell<u64>>,
    pub(super) tail_height: std::rc::Rc<std::cell::Cell<f32>>,
    pub(super) tail_owner: Option<(String, usize)>,
    pub(super) measured_items: std::collections::HashSet<usize>,
}

impl Workbench {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        link: HostLink,
        workers: Entity<super::host::WorkerIndex>,
        project: PathBuf,
        route: Route,
        first_frame: Option<Instant>,
        stats: bool,
        route_models: Entity<Vec<String>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::build(
            link,
            workers,
            project,
            route,
            Some(first_frame),
            stats,
            route_models,
            window,
            cx,
        )
    }

    /// Create a background pane without connecting to `ox-host` or spawning a runtime yet.
    /// It connects on its first `set_front(true, window, cx)`.
    #[allow(clippy::too_many_arguments)]
    pub fn new_lazy(
        link: HostLink,
        workers: Entity<super::host::WorkerIndex>,
        project: PathBuf,
        route: Route,
        stats: bool,
        route_models: Entity<Vec<String>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::build(
            link,
            workers,
            project,
            route,
            None,
            stats,
            route_models,
            window,
            cx,
        )
    }

    /// `active`: `Some(first_frame)` starts connected as the front pane; `None` starts lazy.
    #[allow(clippy::too_many_arguments)]
    fn build(
        link: HostLink,
        workers: Entity<super::host::WorkerIndex>,
        project: PathBuf,
        route: Route,
        active: Option<Option<Instant>>,
        stats: bool,
        route_models: Entity<Vec<String>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        cx.spawn(async move |view, cx| {
            let names = cx
                .background_spawn(async {
                    crate::platform::hosts::list()
                        .unwrap_or_default()
                        .into_iter()
                        .map(|h| h.name)
                        .collect()
                })
                .await;
            let _ = view.update(cx, |s, cx| {
                s.mention_hosts = names;
                cx.notify();
            });
        })
        .detach();
        let action_link = link.clone();
        let action_proj = project.clone();
        cx.spawn(async move |view, cx| {
            let actions = cx
                .background_spawn(async move {
                    let defined = action_link.defined_projects().ok().flatten()?;
                    let owner = ox_desk_core::projects::owner(&defined.projects, &action_proj)?;
                    Some(owner.repo_actions.clone())
                })
                .await
                .unwrap_or_default();
            let _ = view.update(cx, |s, cx| {
                s.repo_actions = actions;
                cx.notify();
            });
        })
        .detach();
        let saved_drafts = drafts::Saved::new(&link, project.clone(), route.clone());
        drafts::track(cx);
        let front = active.is_some();
        let first_frame = active.flatten();
        cx.observe_window_activation(window, |s, window, cx| {
            s.watch_guide(window, cx);
            if window.is_window_active()
                && let Some(waiter) = s.waiting_frame.take()
            {
                let _ = waiter.try_send(());
            }
            if s.front {
                cx.notify();
            }
            if window.is_window_active() && s.awaiting_login && s.front {
                s.reconnect(window, cx);
            }
        })
        .detach();
        cx.observe_window_visibility(window, |s, _, window, cx| {
            s.watch_guide(window, cx);
            if s.store.is_some() {
                let _ = s.wake.try_send(());
            }
            if window.is_visible() && s.front {
                cx.notify();
            } else {
                if let Some(waiter) = s.waiting_frame.take() {
                    let _ = waiter.try_send(());
                }
                s.runner = None;
                s.fire = None;
            }
        })
        .detach();
        cx.observe(&workers, |s, _, cx| {
            if s.front {
                cx.notify();
            }
        })
        .detach();
        let (wake, pump) = if front {
            Self::connection(
                link.clone(),
                project.clone(),
                route.clone(),
                None,
                saved_drafts.as_ref().map(drafts::Saved::load_handle),
                window,
                cx,
            )
        } else {
            let (wake, _) = flume::bounded(1);
            (wake, Task::ready(()))
        };
        Self {
            workspace: None,
            handoff_pending: None,
            link,
            workers,
            worker_results_open: None,
            worker_history: None,
            enter_sends: cx
                .global::<crate::preferences::behavior::Active>()
                .enter_sends,
            thread_edit: None,
            review: Default::default(),
            browser_preview: None,
            file_preview: None,
            file_preview_generation: 0,
            review_width: REVIEW_WIDTH,
            pane_width: window.viewport_size().width,
            session_tools_open: false,
            top_chrome: false,
            host_caption: None,
            worker_update: None,
            resizing_review: false,
            model_picker: None,
            mention_hosts: vec![],
            route_models,
            picker_dismissed: None,
            launch_request: None,
            handoff_source: None,
            launch: None,
            planner_sheet: None,
            portable_sheet: None,
            move_picker: None,
            launch_picker: None,
            front,
            query: String::new(),
            pending_new: false,
            pending_error_report: None,
            pending_selection: None,
            hibernated_selection: None,
            pending_row_action: None,
            saved_drafts,
            draft_save: None,
            draft_save_gen: 0,
            last_draft_edit: None,
            pending_draft: None,
            project,
            route,
            store: None,
            launch_error: None,
            launch_notice: None,
            dismissed_connection_error: None,
            dismissed_sign_in: false,
            dismissed_handoff_attempts: std::collections::HashSet::new(),
            dismissed_mention_error: None,
            pending_local_command: None,
            inline_terminals: HashMap::new(),
            visible_inline_terminal: None,
            mention_task: None,
            file_hover: None,
            inline_terminal_bounds: Default::default(),
            keys: Default::default(),
            pasted_images: Default::default(),
            attachment_preview: None,
            image_work: Default::default(),
            pending_command: None,
            connecting: front,
            awaiting_login: false,
            retries: ConnectionRetries::default(),
            retry_timer: None,
            first_frame,
            stats: stats.then(Stats::default),
            wake,
            waiting_frame: None,
            runner: None,
            output_rate_expiry: None,
            last_turn: None,
            finale: None,
            arcade_watch: Default::default(),
            paused_game: None,
            finale_watch: None,
            runner_play: None,
            fire: None,
            approval_focus: cx.focus_handle(),
            visible_request: None,
            focused_ask: None,
            mascot: Default::default(),
            focus_editor_for: None,
            editors: HashMap::new(),
            editor_order: VecDeque::new(),
            file_size_cache: HashMap::new(),
            answer_fields: HashMap::new(),
            secret_fields: HashMap::new(),
            transcript_views: HashMap::new(),
            transcript_view_order: VecDeque::new(),
            repo_actions: Vec::new(),
            action_busy: None,
            pending_action_approval: None,
            dismissed_cache_compaction: HashMap::new(),
            _pump: pump,
        }
    }

    pub(super) fn trigger_project_action(
        &mut self,
        action_name: String,
        approved_sha256: Option<String>,
        cx: &mut Context<Self>,
    ) {
        if self.action_busy.is_some() {
            return;
        }
        let checkout = self
            .store
            .as_ref()
            .and_then(|store| store.catalog_row(store.selected()?))
            .map_or_else(|| self.project.clone(), |row| row.cwd.clone());
        let project = self.project.clone();
        let link = self.link.clone();
        let label = self
            .repo_actions
            .iter()
            .find(|a| a.name == action_name)
            .map_or_else(|| action_name.clone(), |a| a.label.clone());
        self.action_busy = Some(label.clone());
        self.pending_action_approval = None;
        self.launch_error = None;
        self.launch_notice = None;
        let run_name = action_name.clone();
        let task = cx.background_spawn(async move {
            link.run_project_action(project, Some(checkout), run_name, false, approved_sha256)
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |s, cx| {
                s.action_busy = None;
                match result {
                    Ok(ox_desk_core::host_protocol::ProjectActionOutcome::Completed {
                        exit_code,
                        output,
                        host,
                        duration_ms,
                    }) => {
                        let where_str = host
                            .as_deref()
                            .map(|h| format!(" on {h}"))
                            .unwrap_or_default();
                        let snippet = output
                            .as_deref()
                            .map(str::trim)
                            .filter(|t| !t.is_empty())
                            .map(|t| format!(": {t}"))
                            .unwrap_or_default();
                        if exit_code == Some(0) {
                            s.launch_notice = Some(format!(
                                "Action {label}{where_str} finished in {duration_ms}ms{snippet}"
                            ));
                        } else {
                            let code = exit_code.map_or("signal".into(), |c| c.to_string());
                            s.launch_error = Some(format!(
                                "Action {label}{where_str} exited ({code}){snippet}"
                            ));
                        }
                    }
                    Ok(ox_desk_core::host_protocol::ProjectActionOutcome::ApprovalRequired {
                        prompt,
                    }) => {
                        s.pending_action_approval = Some(PendingActionApproval {
                            action_name,
                            prompt,
                        });
                    }
                    Err(e) => {
                        s.launch_error = Some(format!("Action {label} failed: {e}"));
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn connection(
        link: HostLink,
        directory: PathBuf,
        billing: Route,
        resume: Option<(
            ox_desk_core::host_protocol::Scope,
            ox_desk_core::host_protocol::Cursor,
        )>,
        drafts_load: Option<(PathBuf, String)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> (flume::Sender<()>, Task<()>) {
        let (wake, wakes) = flume::bounded(1);
        let signal = wake.clone();
        let inbox = Inbox::new(move || {
            let _ = signal.try_send(());
        });
        let input = inbox.clone();
        let start = cx.background_spawn(async move {
            let store = link.open_store(directory, billing, resume, move |event| input.push(event));
            let drafts = drafts_load.map(|(path, identity)| {
                (
                    ox_desk_core::conversation_drafts::DraftFile::load(&path, &identity),
                    ox_desk_core::mentions::PromptStash::load(
                        &path.with_extension("stash"),
                        &identity,
                    ),
                )
            });
            (store, drafts)
        });
        let pump = cx.spawn_in(window, async move |view, cx| {
            let (result, loaded_drafts) = start.await;
            let deadline = std::rc::Rc::new(std::cell::Cell::new(None::<Instant>));
            if view
                .update_in(cx, |s, window, cx| {
                    s.connecting = false;
                    s.retry_timer = None;
                    match result {
                        Ok(mut store) => {
                            if let Some(previous) = &mut s.store {
                                if !s.pending_new
                                    && s.pending_error_report.is_none()
                                    && s.pending_selection.is_none()
                                    && store.profile().project == previous.profile().project
                                    && store.profile().route == previous.profile().route
                                    && let Some(row) =
                                        previous.selected().and_then(|id| previous.catalog_row(id))
                                {
                                    s.pending_selection = Some((row.clone(), false));
                                }
                                let resumed = store.recover_from(previous);
                                s.answer_fields.clear();
                                s.clear_all_secret_fields(window, cx);
                                s.focused_ask = None;
                                if !resumed {
                                    s.transcript_views.clear();
                                    s.transcript_view_order.clear();
                                }
                                let selected_id = store.selected().map(str::to_owned);
                                let pending_id =
                                    s.pending_selection.as_ref().map(|(row, _)| row.id.clone());
                                s.editors.retain(|key, _| {
                                    key.as_deref() == selected_id.as_deref()
                                        || (pending_id.is_some() && *key == pending_id)
                                        || !store.draft(key.as_deref()).is_empty()
                                        || !store.draft_images(key.as_deref()).is_empty()
                                });
                                s.editor_order.retain(|key| s.editors.contains_key(key));
                            }
                            if s.store.is_none()
                                && let Some(saved) = &s.saved_drafts
                                && let Some(loaded) = loaded_drafts
                            {
                                let (loaded, stash) = loaded;
                                if let Ok(stash) = stash {
                                    stash.restore(
                                        &ox_desk_core::host_protocol::Scope {
                                            project: store.profile().project.clone(),
                                            route: store.profile().route.clone(),
                                        },
                                        &mut store,
                                    );
                                }
                                match loaded {
                                    Ok(file) => saved.apply_loaded(&mut store, file),
                                    Err(error) => {
                                        eprintln!(
                                            "ox-desktop: could not restore composer drafts: {error}"
                                        );
                                    }
                                }
                            }
                            s.pending_command = None;
                            s.launch_error = None;
                            s.launch_notice = None;
                            if let Err(e) = store.search(s.query.clone()) {
                                s.launch_error = Some(e.to_string());
                            }
                            if let Some((text, images)) = s.pending_draft.take() {
                                while !store.draft_images(None).is_empty() {
                                    store.remove_image(None, 0);
                                }
                                store.edit(None, text);
                                for img in images {
                                    store.attach_image(None, img);
                                }
                            }
                            deadline.set(store.next_deadline());
                            store.set_front(s.front);
                            s.store = Some(store);
                            if let Some(stats) = &mut s.stats {
                                stats.spawns += 1;
                            }
                        }
                        Err(error) => {
                            if retryable_open_error(error.kind()) {
                                s.schedule_retry(window, cx);
                            }
                            if !s.connecting {
                                s.pending_new = false;
                                s.pending_error_report = None;
                                s.launch_error = Some(error.to_string());
                            }
                        }
                    }
                    if window.is_visible() {
                        cx.emit(CatalogChanged);
                        if s.front {
                            cx.notify();
                        }
                    }
                })
                .is_err()
            {
                return;
            }
            let (tick, frames) = flume::bounded(1);
            let frame_pending = std::rc::Rc::new(std::cell::Cell::new(false));
            let pump_alive = std::rc::Rc::new(());
            let drained = std::rc::Rc::new(std::cell::Cell::new(false));
            loop {
                let awakened = if let Some(when) = deadline.get() {
                    let timer = cx
                        .background_executor()
                        .timer(when.saturating_duration_since(Instant::now()));
                    futures_lite::future::or(async { wakes.recv_async().await.is_ok() }, async {
                        timer.await;
                        true
                    })
                    .await
                } else {
                    wakes.recv_async().await.is_ok()
                };
                if !awakened {
                    break;
                }
                // Keep the inbox full until the visible frame is due. The reader
                // can continue appending without waking the main thread for each delta.
                let next = view.update_in(cx, |s, window, cx| {
                    if !window.is_visible()
                        || !s.front
                        || inbox.starts_with(|event| event.unblocks_interaction())
                    {
                        return None;
                    }
                    s.waiting_frame = Some(tick.clone());
                    if !window.is_window_active() {
                        // Coalesce streaming redraws to 4 Hz while unfocused so a background
                        // window does not submit 30 Hz full-window Vulkan frames.
                        return Some(false);
                    }
                    if !frame_pending.replace(true) {
                        let send = tick.clone();
                        let pending = frame_pending.clone();
                        let pump = std::rc::Rc::downgrade(&pump_alive);
                        let workbench = cx.weak_entity();
                        let inbox = inbox.clone();
                        let deadline = deadline.clone();
                        let drained = drained.clone();
                        window.on_next_frame(move |window, cx| {
                            pending.set(false);
                            // A reconnect replaces the pump and its inbox. Only the
                            // pump that asked for this frame may apply its events.
                            if pump.upgrade().is_some()
                                && workbench
                                    .update(cx, |s, cx| {
                                        // Outside a wait, the pump drains by itself.
                                        if s.waiting_frame.is_some() {
                                            s.drain_inbox(&inbox, &deadline, window, cx);
                                            drained.set(true);
                                        }
                                    })
                                    .is_err()
                            {
                                return;
                            }
                            let _ = send.try_send(());
                        });
                    }
                    Some(true)
                });
                match next {
                    Ok(Some(active)) => {
                        // Some Wayland compositors pause frame callbacks for a covered
                        // surface without a visibility event. Keep protocol work moving.
                        let wait = if active {
                            std::time::Duration::from_millis(80)
                        } else {
                            UNFOCUSED_STREAM_COALESCE
                        };
                        let timeout = cx.background_executor().timer(wait);
                        futures_lite::future::or(
                            async {
                                let _ = frames.recv_async().await;
                            },
                            timeout,
                        )
                        .await;
                    }
                    Ok(None) => (),
                    Err(_) => break,
                }
                // The frame callback has already applied this batch when it ran.
                if drained.replace(false) {
                    continue;
                }
                if view
                    .update_in(cx, |s, window, cx| {
                        s.drain_inbox(&inbox, &deadline, window, cx);
                    })
                    .is_err()
                {
                    break;
                }
            }
        });
        (wake, pump)
    }

    /// Apply what the host delivered and react to it. The frame callback runs this
    /// before the frame is drawn, so an update is on screen in the frame that was
    /// waiting for it and not one frame later.
    fn drain_inbox(
        &mut self,
        inbox: &Inbox<LinkEvent>,
        deadline: &std::cell::Cell<Option<Instant>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.waiting_frame = None;
        let batch = inbox.take();
        let local_result = self.local_command_outcome(&batch);
        if let Some(store) = self.store.as_mut() {
            if !batch.is_empty()
                && let Some(stats) = &mut self.stats
            {
                stats.drains += 1;
            }
            let was_closed = matches!(store.state(), Connection::Closed(_));
            let now = Instant::now();
            let had_events = !batch.is_empty();
            let changed = store.drain(batch, now);
            if had_events
                && self.front
                && window.is_visible()
                && window.is_window_active()
                && store.active_turns() > 0
            {
                crate::sky::note_activity(cx);
            }
            if store.state() == &Connection::Ready && !self.connecting {
                self.retries.ready(now);
            }
            for id in changed.replaced_threads() {
                if let Some(view) = self.transcript_views.get_mut(id) {
                    view.invalidate_messages();
                }
            }
            let selected_now = store.selected().map(str::to_owned);
            let archived_ids: Vec<String> = self
                .transcript_views
                .keys()
                .filter(|id| {
                    selected_now.as_deref() != Some(id.as_str())
                        && store.archived_threads().contains(id.as_str())
                })
                .cloned()
                .collect();
            for id in archived_ids {
                if let Some(mut view) = self.transcript_views.remove(&id) {
                    view.invalidate_messages();
                }
                self.transcript_view_order
                    .retain(|existing| existing != &id);
            }
            if (store.profile().route == Route::CODEX_SUBSCRIPTION
                || store.profile().route.runtime == ox_desk_core::runtime::Runtime::Antigravity)
                && store.state() == &Connection::Ready
            {
                self.awaiting_login = false;
            }
            if self.front
                && store.state() == &Connection::Ready
                && store.profile().route == Route::CODEX_SUBSCRIPTION
                && !store.usage.requested
            {
                let _ = store.read_limits();
            }
            if store.state() == &Connection::Ready
                && let Some(prompt) = self.pending_error_report.take()
            {
                self.launch_error = store
                    .start_error_report(prompt)
                    .err()
                    .map(|e| e.to_string());
            }
            if store.state() == &Connection::Ready
                && std::mem::take(&mut self.pending_new)
                && let Err(e) = store.dispatch(DeskAction::NewDraft)
            {
                self.launch_error = Some(e.to_string());
            }
            if store.state() == &Connection::Ready
                && let Some((row, confirmed)) = self.pending_selection.take()
                && (confirmed
                    || store.selected() != Some(row.id.as_str())
                    || !store
                        .transcript(&row.id)
                        .is_some_and(|t| t.is_ready() || t.active_turn().is_some()))
            {
                self.launch_error = store
                    .dispatch(if confirmed {
                        DeskAction::ConfirmAliasAndResume(Box::new(row))
                    } else {
                        DeskAction::OpenCatalogRow(Box::new(row))
                    })
                    .err()
                    .map(|e| e.to_string());
            }
            deadline.set(store.next_deadline());
            let closed = matches!(store.state(), Connection::Closed(_));
            let sign_in = store.state() == &Connection::SignInRequired;
            if window.is_visible() && changed.affects_catalog() {
                cx.emit(CatalogChanged);
            }
            if window.is_visible() && self.front && changed.affects_view(store.selected()) {
                if let Some(stats) = &mut self.stats {
                    stats.notifications += 1;
                }
                cx.notify();
            }
            self.sync_browser_preview_move(window, cx);
            self.finish_local_command(local_result, window, cx);
            self.finish_command_discovery(cx);
            self.finish_pending_row_action(window, cx);
            self.launch_handoff(cx);
            self.open_continued(cx);
            if closed && !was_closed {
                self.schedule_retry(window, cx);
            }
            if (closed || sign_in) && !self.connecting {
                self.pending_new = false;
                self.pending_error_report = None;
            }
        }
    }

    pub(super) fn waiting_for_subscription(&self) -> bool {
        !self.route.is_api()
            && self
                .store
                .as_ref()
                .is_some_and(|s| s.state() == &Connection::SignInRequired)
    }
    pub(super) fn reconnect(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.connecting
            || self
                .store
                .as_ref()
                .is_some_and(|s| s.state() == &Connection::Connecting)
        {
            return;
        }
        self.retries = ConnectionRetries::default();
        self.open_connection(window, cx);
    }

    fn open_connection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.finish_local_command(Some(false), window, cx);
        // Returning before terminal login finishes must leave the next activation armed.
        if !self.waiting_for_subscription() {
            self.awaiting_login = false;
        }
        self.connecting = true;
        self.launch_error = None;
        self.launch_notice = None;
        self.dismissed_connection_error = None;
        self.dismissed_sign_in = false;
        // A replica whose link closed continues from where it stopped.
        let resume = self.store.as_ref().and_then(Store::resume_point);
        let drafts_load = self
            .store
            .is_none()
            .then(|| self.saved_drafts.as_ref().map(drafts::Saved::load_handle))
            .flatten();
        (self.wake, self._pump) = Self::connection(
            self.link.clone(),
            self.project.clone(),
            self.route.clone(),
            resume,
            drafts_load,
            window,
            cx,
        );
        cx.notify();
    }
    fn schedule_retry(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.connecting {
            return;
        }
        let Some(delay) = self.retries.next_delay(Instant::now()) else {
            return;
        };
        self.connecting = true;
        self.launch_error = None;
        self.launch_notice = None;
        self.dismissed_connection_error = None;
        self.dismissed_sign_in = false;
        let timer = cx.background_executor().timer(delay);
        self.retry_timer = Some(cx.spawn_in(window, async move |view, cx| {
            timer.await;
            let _ = view.update_in(cx, |s, window, cx| s.open_connection(window, cx));
        }));
        cx.notify();
    }
    /// The error this pane shows in its own header, if any.
    pub(super) fn visible_error(&self) -> Option<&str> {
        if self.connecting {
            return None;
        }
        self.launch_error
            .as_deref()
            .or_else(|| match self.store.as_ref()?.state() {
                Connection::Closed(message) => Some(message),
                _ => None,
            })
    }
    /// Make an unsafe OX state folder private again off the UI thread, then reconnect.
    /// If that fails, name the exact command instead.
    fn fix_permissions(&mut self, folder: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let target = folder.clone();
        let task =
            cx.background_spawn(async move { ox_host_service::fix_folder_permissions(&target) });
        cx.spawn_in(window, async move |s, cx| {
            let result = task.await;
            let _ = s.update_in(cx, |s, window, cx| match result {
                Ok(()) => s.reconnect(window, cx),
                Err(e) => {
                    s.launch_error = Some(format!(
                        "Could not fix permissions ({e}). In a terminal, run: {}",
                        ox_host_service::fix_command(&folder)
                    ));
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(super) fn queue_row_action(
        &mut self,
        id: String,
        action: DeferredRowAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.pending_row_action = Some((id, action));
        self.finish_pending_row_action(window, cx);
    }

    fn finish_pending_row_action(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((id, action)) = self.pending_row_action.clone() else {
            return;
        };
        let Some(store) = &self.store else {
            return;
        };
        if store.state() != &Connection::Ready || store.selected() != Some(id.as_str()) {
            return;
        }
        match action {
            DeferredRowAction::Archive => {
                if !store.can_edit_thread_metadata() {
                    self.pending_row_action = None;
                    return;
                }
                if !store.can_manage_thread(&id) {
                    return;
                }
                self.pending_row_action = None;
                self.request_archive(id, cx);
            }
            DeferredRowAction::End => {
                self.pending_row_action = None;
                self.request_end(id, cx);
            }
            DeferredRowAction::GenerateTitle => {
                if !store
                    .transcript(&id)
                    .is_some_and(|t| t.is_ready() || t.active_turn().is_some())
                {
                    return;
                }
                self.pending_row_action = None;
                if !store.can_generate_title(&id) {
                    return;
                }
                self.action(cx, DeskAction::GenerateTitle(id));
            }
            DeferredRowAction::FindInTranscript => {
                if !store
                    .transcript(&id)
                    .is_some_and(|t| t.is_ready() || t.active_turn().is_some())
                {
                    return;
                }
                self.pending_row_action = None;
                if !self.transcript_views.contains_key(&id) {
                    // Render once so `transcript_views` creates the entry for `id`, then open Find.
                    self.pending_row_action = Some((id, action));
                    cx.notify();
                    return;
                }
                self.find_in_transcript(window, cx);
            }
        }
    }

    pub(super) fn start_error_report(
        &mut self,
        prompt: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_launch(cx);
        self.pending_new = false;
        self.pending_selection = None;
        self.focus_editor_for = Some(None);
        if let Some(store) = self
            .store
            .as_mut()
            .filter(|s| s.state() == &Connection::Ready)
        {
            self.launch_error = store
                .start_error_report(prompt)
                .err()
                .map(|e| e.to_string());
        } else {
            self.pending_error_report = Some(prompt);
            // A reused pane whose retries ran out waits for nothing: connect it
            // again, and send the report once it is ready.
            if self
                .store
                .as_ref()
                .is_some_and(|s| matches!(s.state(), Connection::Closed(_)))
            {
                self.reconnect(window, cx);
            }
        }
        cx.notify();
    }

    pub(super) fn start_project_draft(&mut self, cx: &mut Context<Self>) {
        self.hibernated_selection = None;
        self.pending_error_report = None;
        self.pending_selection = None;
        self.focus_editor_for = Some(None);
        if self
            .store
            .as_ref()
            .is_some_and(|s| s.state() == &Connection::Ready)
        {
            self.action(cx, DeskAction::NewDraft);
        } else {
            self.pending_new = true;
            cx.notify();
        }
    }
    pub(super) fn select_catalog(
        &mut self,
        row: ox_desk_core::store::ThreadRow,
        confirmed: bool,
        cx: &mut Context<Self>,
    ) {
        self.pending_new = false;
        self.pending_error_report = None;
        self.hibernated_selection = None;
        if self
            .store
            .as_ref()
            .is_some_and(|s| s.state() == &Connection::Ready)
        {
            self.action(
                cx,
                if confirmed {
                    DeskAction::ConfirmAliasAndResume(Box::new(row))
                } else {
                    DeskAction::OpenCatalogRow(Box::new(row))
                },
            );
        } else {
            self.pending_selection = Some((row, confirmed));
            cx.notify();
        }
    }
    pub(super) fn restore_review(&mut self, open: bool, width: u32) {
        self.review.open = open;
        if width > 0 {
            self.review_width = width.clamp(230, 860);
        }
    }
    pub(super) fn review_visible(&self) -> bool {
        self.review.open
    }
    pub(super) fn restore_selection(&mut self, row: ox_desk_core::store::ThreadRow) {
        self.pending_selection = Some((row, false))
    }
    /// Carry over an unsent first-prompt draft (text and attached images) when switching
    /// routes/models before sending.
    pub(super) fn adopt_new_draft(
        &mut self,
        text: String,
        images: Vec<ox_desk_core::mentions::ImageInput>,
        cx: &mut Context<Self>,
    ) {
        if text.is_empty() && images.is_empty() {
            return;
        }
        if let Some(store) = &mut self.store {
            let _ = store.dispatch(DeskAction::NewDraft);
            while !store.draft_images(None).is_empty() {
                store.remove_image(None, 0);
            }
            store.edit(None, text);
            for img in images {
                store.attach_image(None, img);
            }
            cx.notify();
        } else {
            self.pending_selection = None;
            self.pending_draft = Some((text, images));
            cx.notify();
        }
    }
    pub(super) fn layout_selection(&self) -> Option<&ox_desk_core::store::ThreadRow> {
        self.pending_selection
            .as_ref()
            .map(|(row, _)| row)
            .or(self.hibernated_selection.as_ref())
            .or_else(|| {
                let store = self.store.as_ref()?;
                store.catalog_row(store.selected()?)
            })
    }
    pub(super) fn action(&mut self, cx: &mut Context<Self>, action: DeskAction) {
        if let DeskAction::StartHandoff(start) = &action
            && let Some(selector) = &start.host
        {
            let mut start = start.clone();
            start.host = None;
            match self.select_handoff_destination(selector, cx) {
                Ok(Some(to)) => self.send_handoff(start, to, cx),
                Ok(None) => self.action(cx, DeskAction::StartHandoff(start)),
                Err(e) => {
                    self.launch_error = Some(e);
                    cx.notify();
                }
            }
            return;
        }
        if let Some(host) = self.link.remote()
            && let Some(store) = &mut self.store
        {
            let command = match &action {
                DeskAction::ExecuteCommand(id) => Some((id, store.draft(id.as_deref()))),
                DeskAction::PaletteCommand(id, text) => Some((id, text.as_str())),
                DeskAction::Terminal(id) => Some((id, "/terminal")),
                _ => None,
            };
            if let Some((owner, text)) = command
                && (text.trim() == "/terminal"
                    || matches!(
                        store.parse_command(owner.as_deref(), text),
                        Some(ox_desk_core::slash::Action::Terminal)
                    ))
            {
                use ox_host_web::terminal_protocol::OpenTerminal;
                let req = match owner {
                    Some(thread) => OpenTerminal::NativeSession {
                        scope: ox_desk_core::host_protocol::Scope {
                            project: store.profile().project.clone(),
                            route: self.route.clone(),
                        },
                        thread: thread.clone(),
                    },
                    None => OpenTerminal::Shell {
                        project: store.profile().project.clone(),
                    },
                };
                self.launch_error = crate::terminal::open_remote(host.clone(), req, cx).err();
                cx.notify();
                return;
            }
        }
        let switched_thread = matches!(
            action,
            DeskAction::NewDraft | DeskAction::OpenCatalogRow(_) | DeskAction::SelectThread(_)
        );
        if switched_thread {
            self.review.restore_target = None;
            cx.emit(CatalogChanged);
            self.pending_selection = None;
            self.pending_row_action = None;
            self.model_picker = None;
            self.thread_edit = None;
            self.pending_command = None;
            self.launch = None;
            self.launch_picker = None;
            self.file_preview = None;
        }
        crate::sky::note_activity(cx);
        if matches!(action, DeskAction::Stop(_))
            && let Some(stats) = &mut self.stats
        {
            stats.stop_ns = ox_desk_core::perf::monotonic_ns();
        }
        if let DeskAction::StartHandoff(start) = &action {
            self.handoff_source = Some(start.source.clone());
        } else if let DeskAction::Checkpoint(owner, turn, op) = &action {
            self.handoff_source = Some(owner.clone());
            self.review.restore_target = matches!(
                op,
                ox_desk_core::host_protocol::CheckpointOperation::Restore {
                    allow_shared: false
                }
            )
            .then(|| (owner.clone(), turn.clone()));
        }
        if let Some(store) = &mut self.store {
            self.launch_error = match store.dispatch(action) {
                Ok(ox_desk_core::actions::Effect::Applied) => None,
                Ok(ox_desk_core::actions::Effect::FocusSearch) => {
                    cx.emit(FocusSearch);
                    None
                }
                Err(err) => Some(err.to_string()),
            };
            if switched_thread {
                let keep: Vec<String> = self
                    .transcript_view_order
                    .iter()
                    .take(MAX_CACHED_TRANSCRIPT_VIEWS)
                    .cloned()
                    .collect();
                if store.trim_replica_transcripts(&keep) > 0 {
                    ox_host_service::trim_allocator();
                }
            }
            self.schedule_draft_save(cx);
            let _ = self.wake.try_send(());
            cx.notify();
        }
    }
    /// Open the target of a handoff this host just confirmed. The same-route
    /// case is selected by the store; a target on another route or model needs
    /// its own pane.
    fn open_continued(&mut self, cx: &mut Context<Self>) {
        let Some((scope, session)) = self.store.as_mut().and_then(Store::take_continued) else {
            return;
        };
        let (Some(source_session), Some(registration)) = (
            self.handoff_source.take(),
            self.workspace
                .as_ref()
                .and_then(|w| w.upgrade())
                .and_then(|w| w.read(cx).registration(&self.link)),
        ) else {
            return;
        };
        cx.emit(super::handoff_sheet::HandoffReady {
            source_session,
            registration,
            host: self.link.remote().map(|h| h.id.clone()),
            scope,
            session: Some(session),
        });
    }
    fn launch_handoff(&mut self, cx: &mut Context<Self>) {
        let Some(store) = &mut self.store else { return };
        let Some(handoff) = store.take_handoff() else {
            return;
        };
        if self.link.remote().is_some() {
            self.launch_error = Some("Open the terminal on the session host.".into());
            return;
        }
        let project = store.profile().project.clone();
        let task = cx.background_spawn(async move {
            platform::launch_runtime_terminal(&project, handoff.argv)
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |s, cx| {
                match result {
                    Ok(()) => {
                        let copy = handoff.command != "/terminal";
                        if copy {
                            cx.write_to_clipboard(ClipboardItem::new_string(
                                handoff.command.clone(),
                            ));
                        }
                        if let Some(store) = &mut s.store
                            && store.draft(handoff.thread.as_deref()).trim() == handoff.command
                        {
                            store.edit(handoff.thread.as_deref(), String::new());
                        }
                        s.launch_notice = Some(if copy {
                            format!("Paste the command in stock {}.", s.route.runtime.name())
                        } else {
                            format!(
                                "Type / to browse the stock {} commands.",
                                s.route.runtime.name()
                            )
                        });
                    }
                    Err(e) => {
                        if let Some(id) = handoff.thread
                            && s.store.as_ref().and_then(|s| s.selected()) == Some(id.as_str())
                        {
                            s.action(cx, DeskAction::ResumeHere(id));
                        }
                        s.launch_error = Some(e);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }
    /// The state of the open thread as the Pocket Cabinet shows it. With no thread open, how
    /// many requests wait on this host.
    pub(super) fn arcade_turn_status(&mut self) -> TurnStatus {
        use activity::Scene;
        let Some(store) = self.store.as_ref() else {
            return TurnStatus::Idle;
        };
        let Some(thread) = store.selected() else {
            return match store.asks().len() {
                0 => TurnStatus::Idle,
                waiting => TurnStatus::Waiting(waiting),
            };
        };
        let scene = current_activity(store, false).map(|(scene, _, _)| scene);
        let transcript = store.transcript(thread);
        self.arcade_watch.observe(TurnView {
            thread,
            waiting: scene == Some(Scene::Waiting),
            active: transcript.and_then(|t| t.active_turn()),
            label: scene.unwrap_or(Scene::Thinking).label(),
            result: store.last_result(thread),
            error: transcript.is_some_and(|t| t.error().is_some()),
        })
    }

    /// Offer the way back to a game an approval or a finished turn interrupted.
    fn paused_game_strip(&self, p: Palette, cx: &Context<Self>) -> Option<Div> {
        let (game, score) = self.paused_game?;
        let store = self.store.as_ref()?;
        if !store.asks().is_empty() {
            return None;
        }
        Some(
            row()
                .gap(px(SPACE_XS))
                .min_w_0()
                .child(
                    crate::kit::small(p, format!("Paused game · {} · Score {score}", game.title()))
                        .min_w_0()
                        .truncate(),
                )
                .child(crate::kit::toolbar_button(
                    p,
                    "resume-paused-game",
                    "Resume",
                    true,
                    cx.listener(|_, _, _, cx| cx.emit(PausedGame::Resume)),
                ))
                .child(crate::kit::toolbar_button(
                    p,
                    "dismiss-paused-game",
                    "Dismiss",
                    true,
                    cx.listener(|_, _, _, cx| cx.emit(PausedGame::Dismiss)),
                )),
        )
    }

    fn activity_scene(&mut self) -> Option<(activity::Scene, u64, Option<String>)> {
        use activity::Scene;
        let store = self.store.as_ref()?;
        let id = store.selected();
        let transcript = id.and_then(|id| store.transcript(id));
        let turn = id
            .zip(transcript.and_then(|t| t.active_turn()))
            .map(|(id, turn)| (id.to_owned(), turn.to_owned()));
        if turn != self.last_turn {
            self.finale = match (self.last_turn.take(), &turn) {
                (Some((thread, ended)), None) if id == Some(thread.as_str()) => {
                    let failed = transcript.is_some_and(|t| t.error().is_some());
                    let stopped = transcript.is_some_and(|t| t.interrupted());
                    let scene = if stopped {
                        Scene::Stopped
                    } else if failed {
                        Scene::GameOver
                    } else {
                        transcript.map_or(Scene::Done, |t| {
                            ox_desk_core::activity::finale_for(t, &ended)
                        })
                    };
                    let seed = activity::seed(&thread, &ended);
                    Some((thread, scene, seed))
                }
                _ => None,
            };
            self.last_turn = turn;
        }
        if self
            .finale
            .as_ref()
            .is_some_and(|(thread, _, _)| id != Some(thread.as_str()))
        {
            self.finale = None;
        }
        let show_reasoning = id
            .and_then(|id| self.transcript_views.get(id))
            .is_none_or(|view| !view.hide_thinking);
        current_activity(store, show_reasoning).or(self
            .finale
            .as_ref()
            .map(|(_, scene, seed)| (*scene, *seed, None)))
    }
    /// Release cached transcript views, empty editors, file metadata, and
    /// inactive replica transcripts when a pane leaves the foreground so
    /// background panes stay lean without disconnecting live sessions.
    fn trim_background_caches(&mut self, cx: &App) {
        let active_thread = self
            .store
            .as_ref()
            .and_then(|store| store.selected().map(str::to_owned));
        let archived = self
            .store
            .as_ref()
            .map(|store| store.archived_threads().clone())
            .unwrap_or_default();
        let active_id = active_thread.as_deref().unwrap_or("");
        let mut trimmed = false;
        for evicted in transcript_evictions(
            &mut self.transcript_view_order,
            active_id,
            &archived,
            MAX_BACKGROUND_TRANSCRIPT_VIEWS.saturating_sub(usize::from(!active_id.is_empty())),
        ) {
            if let Some(mut old) = self.transcript_views.remove(&evicted) {
                old.invalidate_messages();
                trimmed = true;
            }
        }
        let evicted_editors = editor_evictions(
            &mut self.editor_order,
            &active_thread,
            MAX_BACKGROUND_IDLE_EDITORS,
            |key| {
                self.editors
                    .get(key)
                    .is_some_and(|editor| !editor.read(cx).value().is_empty())
            },
        );
        for key in evicted_editors {
            if self.editors.remove(&key).is_some() {
                trimmed = true;
            }
        }
        if !self.file_size_cache.is_empty() {
            self.file_size_cache.clear();
            trimmed = true;
        }
        if let Some(store) = &mut self.store
            && store.trim_replica_transcripts(&[]) > 0
        {
            trimmed = true;
        }
        if trimmed {
            ox_host_service::trim_allocator();
        }
    }

    pub(super) fn set_front(&mut self, front: bool, cx: &mut Context<Self>) {
        if !front {
            self.visible_inline_terminal = None;
            self.focus_editor_for = None;
            self.clear_browser_preview(None, cx);
        }
        if front && !self.front {
            self.refresh_worker_hosts();
        }
        if !front {
            self.review.watch = None;
        }
        self.front = front;
        if let Some(store) = &mut self.store {
            store.set_front(front);
        }
        if front {
            cx.notify();
        } else {
            self.runner = None;
            self.fire = None;
            self.trim_background_caches(cx);
        }
    }

    /// Whether this background pane is safe to hibernate (disconnect its
    /// host subscription and drop cached views/editors) without losing drafts,
    /// active turns, approvals, terminals, or in-flight actions.
    pub(super) fn can_hibernate(&self, cx: &App) -> bool {
        if self.front
            || self.connecting
            || self.awaiting_login
            || self.pending_new
            || self.pending_selection.is_some()
            || self.pending_row_action.is_some()
            || self.pending_draft.is_some()
            || self.pending_command.is_some()
            || self.pending_local_command.is_some()
            || self.pending_error_report.is_some()
            || self.handoff_pending.is_some()
            || self.draft_save.is_some()
            || !self.image_work.is_empty()
            || !self.inline_terminals.is_empty()
            || self.browser_preview.is_some()
        {
            return false;
        }
        let Some(store) = self.store.as_ref() else {
            return false;
        };
        if store.has_pinned_activity() {
            return false;
        }
        self.editors
            .values()
            .all(|editor| editor.read(cx).value().is_empty())
    }

    /// Hibernate an idle background pane: close its host subscription and
    /// release cached transcript views and empty editors while preserving the
    /// pane slot and last selected thread for seamless reconnect on return.
    pub(super) fn hibernate(&mut self, cx: &mut Context<Self>) {
        if !self.can_hibernate(cx) {
            return;
        }
        self.hibernated_selection = self.store.as_ref().and_then(|store| {
            let selected = store.selected()?;
            store.catalog_row(selected).cloned()
        });
        self.store = None;
        self._pump = Task::ready(());
        self.retry_timer = None;
        self.mention_task = None;
        self.launch_error = None;
        self.launch_notice = None;
        self.transcript_views.clear();
        self.transcript_view_order.clear();
        self.editors.clear();
        self.editor_order.clear();
        self.file_size_cache.clear();
        self.file_preview = None;
        self.planner_sheet = None;
        self.portable_sheet = None;
        self.answer_fields.clear();
        self.secret_fields.clear();
        self.runner = None;
        self.fire = None;
        self.finale = None;
        self.finale_watch = None;
        self.runner_play = None;
        ox_host_service::trim_allocator();
        cx.notify();
    }

    pub(super) fn set_front_in(
        &mut self,
        front: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !front {
            self.visible_inline_terminal = None;
            self.focus_editor_for = None;
            self.clear_browser_preview(Some(window), cx);
            self.review.watch = None;
        }
        if front && !self.front {
            self.refresh_worker_hosts();
        }
        self.front = front;
        if let Some(store) = &mut self.store {
            store.set_front(front);
        }
        if front && self.store.is_none() && !self.connecting {
            if let Some(row) = self.hibernated_selection.take()
                && self.pending_selection.is_none()
                && !self.pending_new
            {
                self.pending_selection = Some((row, false));
            }
            self.reconnect(window, cx);
        }
        if front {
            cx.notify();
        } else {
            self.runner = None;
            self.fire = None;
            self.trim_background_caches(cx);
        }
    }
}

impl Render for Workbench {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.watch_guide(window, cx);
        crate::app::guard(cx, |cx| self.draw(window, cx).into_any_element())
    }
}

impl Workbench {
    fn draw(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::get(cx);
        if let Some(started) = self.first_frame.take() {
            window.on_next_frame(move |_, cx| {
                println!("desk-first-frame ms={}", started.elapsed().as_millis());
                cx.quit();
            });
        }
        if let Some(issue) = self.first_run_issue() {
            let body = self.onboarding(issue, cx);
            if !self.top_chrome {
                return body.into_any_element();
            }
            let radii = gpui_component::window_corner_radii(window, cx);
            let trailing = crate::chrome::trailing_controls(p, window, cx);
            return col()
                .size_full()
                .bg(rgb(p.bg))
                .text_color(rgb(p.fg))
                .child(
                    crate::chrome::drag_strip("onboarding-titlebar", window, cx)
                        .flex_shrink_0()
                        .h(px(crate::chrome::TITLEBAR_HEIGHT))
                        .w_full()
                        .px(px(crate::kit::SPACE_M))
                        .rounded_tr(radii.top_right)
                        .child(div().flex_1())
                        .children(trailing),
                )
                .child(div().flex_1().min_h_0().child(body))
                .into_any_element();
        }
        if let Some(kind) = self.launch_request.take() {
            self.open_launch(kind, window, cx);
        }
        let unavailable = !self.connecting
            && self.store.as_ref().is_none_or(|s| {
                matches!(
                    s.state(),
                    Connection::Closed(_) | Connection::SignInRequired
                )
            });
        let unsafe_folder = self
            .visible_error()
            .and_then(ox_host_service::unsafe_folder);
        let title = self
            .store
            .as_ref()
            .and_then(|store| store.catalog_row(store.selected()?))
            .map(|row| row.title().to_owned());
        let live = self.activity_scene();
        let seen = self.front && window.is_visible();
        // One runner lives while the slot is on screen and follows the scene in place, so a
        // game keeps playing across tool calls. It ticks only while motion is on and the
        // window is focused; with motion off it shows a still, and a finale still leaves on
        // one timer.
        if let Some((scene, seed, _)) = live.as_ref().filter(|_| seen) {
            let (scene, seed) = (*scene, *seed);
            if let Some(runner) = &self.runner {
                runner.update(cx, |runner, cx| runner.set_scene(scene, seed, cx));
            } else {
                let runner = cx.new(|_| activity::Runner::new(scene, seed));
                self.finale_watch =
                    Some(cx.subscribe(&runner, |s, _, _: &activity::Finished, cx| {
                        s.finale = None;
                        s.runner = None;
                        s.runner_play = None;
                        cx.notify();
                    }));
                self.runner_play = Some(cx.subscribe(
                    &runner,
                    |_, _, event: &activity::PlayRequested, cx| {
                        cx.emit(OpenArcade(event.game));
                    },
                ));
                self.runner = Some(runner);
            }
        } else {
            self.runner = None;
            self.runner_play = None;
        }
        let now = Instant::now();
        let output_rate = live
            .as_ref()
            .filter(|(scene, _, _)| *scene == activity::Scene::Typing)
            .filter(|_| seen && window.is_window_active() && !self.live_move_locked())
            .filter(|_| self.pane_width >= px(360.))
            .and_then(|_| {
                let store = self.store.as_ref()?;
                store.output_rate(store.selected()?, now)
            });
        if let Some((_, expires)) = output_rate {
            if self.output_rate_expiry.is_none() {
                self.output_rate_expiry = Some(cx.spawn(async move |this, cx| {
                    cx.background_executor()
                        .timer(expires.saturating_duration_since(now))
                        .await;
                    let _ = this.update(cx, |workbench, cx| {
                        workbench.output_rate_expiry = None;
                        cx.notify();
                    });
                }));
            }
        } else {
            self.output_rate_expiry = None;
        }
        let output_font = cx.theme().mono_font_family.clone();
        let activity_status = live
            .filter(|(scene, _, _)| *scene != activity::Scene::Loading)
            .map(|(scene, seed, detail)| {
                let icon = self
                    .runner
                    .as_ref()
                    .map(|r| r.clone().into_any_element())
                    .unwrap_or_else(|| {
                        let game = activity::still_cartridge(scene, seed);
                        div()
                            .id("arcade-sprite-still")
                            .cursor_pointer()
                            .tooltip(|window, cx| {
                                gpui_component::tooltip::Tooltip::new("Play Pocket Arcade")
                                    .build(window, cx)
                            })
                            .child(activity::still(scene, p, seed))
                            .on_click(cx.listener(move |_, _, _, cx| {
                                cx.emit(OpenArcade(game));
                            }))
                            .into_any_element()
                    });
                let text = match detail {
                    Some(d) => format!("{} · {d}", scene.label()),
                    None => scene.label().to_owned(),
                };
                row()
                    .gap_2()
                    .py_1()
                    .min_w_0()
                    .child(icon)
                    .child(crate::kit::small(p, text).flex_1().min_w_0().truncate())
                    .when_some(output_rate, |strip, (estimate, _)| {
                        let graph = p.motion.then(|| {
                            row().items_end().gap(px(2.)).h(px(12.)).children(
                                estimate.levels().into_iter().enumerate().map(|(i, level)| {
                                    div()
                                        .w(px(2.))
                                        .h(px(f32::from(level) * 2.))
                                        .bg(rgb(if i == 3 { p.accent_dim } else { p.quiet() }))
                                }),
                            )
                        });
                        strip.child(
                            row().flex_shrink_0().gap_2().children(graph).child(
                                crate::kit::micro_label(p, estimate.label())
                                    .text_color(rgb(p.muted))
                                    .font_family(output_font)
                                    .text_right()
                                    .w(p.text(Step::Label) * 7.)
                                    .id("live-output-rate")
                                    .role(gpui::Role::Label)
                                    .aria_label(estimate.accessible_label())
                                    .tooltip(|window, cx| {
                                        gpui_component::tooltip::Tooltip::new(
                                            "Estimated output tokens per second",
                                        )
                                        .build(window, cx)
                                    }),
                            ),
                        )
                    })
            });
        let ready = self.launch_error.is_none()
            && !self.connecting
            && self.store.as_ref().is_some_and(|s| {
                s.state() == &Connection::Ready && s.selected().is_none() && s.asks().is_empty()
            });
        let transcript = (!ready).then(|| self.transcript_panel(cx));
        self.inline_terminal_bounds.set(None);
        let inline_terminal = self.inline_terminal_panel(window, cx);
        if self.pending_row_action.is_some() {
            self.finish_pending_row_action(window, cx);
        }
        let move_button = self.live_move_button(p, cx);
        let source_reserved = self.live_move_locked();
        let move_pending = self.live_move_pending();
        let start_worker = (!move_pending)
            .then(|| self.start_worker_button(p, cx))
            .flatten();
        let continue_elsewhere_btn = (!move_pending && !source_reserved)
            .then(|| self.continue_elsewhere_button(p, cx))
            .flatten();
        let review_toggle = self.review_toggle(cx);
        let preview_toggle = self.browser_preview_toggle(cx);
        let phone_thread = self
            .store
            .as_ref()
            .and_then(Store::selected)
            .filter(|_| self.link.remote().is_none())
            .map(str::to_owned);
        // Memory receipts live with the session tools, so they stay out of the
        // conversation until the user opens the tools from the thread menu.
        let memory_activity: Vec<String> = self
            .store
            .as_ref()
            .and_then(|store| store.session_mark(store.selected()?, "memory_activity"))
            .map(|activity| {
                ox_desk_core::memory::recent_activity_labels(activity, 3)
                    .into_iter()
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        let has_tools = phone_thread.is_some()
            || !memory_activity.is_empty()
            || review_toggle.is_some()
            || preview_toggle.is_some()
            || start_worker.is_some()
            || move_button.is_some();
        let controls = (!move_pending)
            .then(|| self.thread_menu(has_tools, cx))
            .flatten();
        let (thread_actions, thread_edit) = if self.thread_edit.is_some() {
            (None, controls)
        } else {
            (controls, None)
        };
        let visible_request = self.store.as_ref().and_then(|store| {
            store
                .asks()
                .get(self.visible_ask_index(store))
                .map(|ask| ask.id.clone())
        });
        if let Some(previous) = &self.visible_request
            && self.approval_focus.contains_focused(window, cx)
            && self
                .store
                .as_ref()
                .is_none_or(|store| !store.asks().iter().any(|ask| &ask.id == previous))
        {
            self.focus_editor_for = Some(
                self.store
                    .as_ref()
                    .and_then(|store| store.selected())
                    .map(str::to_owned),
            );
        }
        self.visible_request = visible_request;
        let asks = self.ask_sheet(self.pane_width, window, cx);
        if self.browser_preview.is_some()
            && (asks.is_some() || self.review.open || !self.browser_preview_is_current())
        {
            self.clear_browser_preview(Some(window), cx);
        }
        let narrow_preview = self.pane_width < px(500. + browser_preview::WIDTH);
        let full_preview = self
            .browser_preview
            .as_ref()
            .is_some_and(|preview| narrow_preview || preview.expanded);
        let preview = self.browser_preview_panel(narrow_preview, cx);
        let launch = (!source_reserved)
            .then(|| self.launch_sheet(window.viewport_size().height * 0.6, cx))
            .flatten();
        let planner_overlay = (!source_reserved)
            .then(|| self.execution_planner_sheet(window.viewport_size().height * 0.62, cx))
            .flatten();
        let portable_overlay = (!source_reserved)
            .then(|| self.portable_task_sheet(window.viewport_size().height * 0.65, cx))
            .flatten();
        let file_preview = self.file_preview_sheet(window.viewport_size().height * 0.6, cx);
        let usage = self.usage_bar(cx);
        let review = asks
            .is_none()
            .then(|| self.side_drawer(cx).or_else(|| self.review_panel(cx)))
            .flatten();
        let review_width = px(self.review_width as f32 + 5.);
        let narrow_review = review.is_some() && self.pane_width - review_width < px(500.);
        let move_panel = self.live_move_panel(p, cx);
        let (move_panel, detail_move_panel) = if narrow_review || full_preview {
            (None, move_panel)
        } else {
            (move_panel, None)
        };
        let detail_width = if review.is_some() && !narrow_review {
            self.pane_width - review_width
        } else if preview.is_some() && !full_preview {
            self.pane_width - px(browser_preview::WIDTH)
        } else {
            self.pane_width
        };
        // The title, virtual transcript and dock share the same available measure.
        let gutter = if detail_width < px(480.) {
            px(SPACE_M)
        } else {
            px(24.)
        };
        let measure = px(760.);
        let terminal_owns_input = self.sync_inline_terminal_focus(window, cx);
        let composer = (!source_reserved && !terminal_owns_input)
            .then(|| self.composer((detail_width - gutter * 2.).min(measure), window, cx));
        // A sent picture can be opened while a terminal has the composer's place.
        let picture = if composer.is_none() {
            self.sync_attachments(cx);
            // The terminal keeps most of the height.
            let height = (window.viewport_size().height * 0.2).min(px(360.));
            self.attachment_preview(height, cx).map(|picture| {
                div()
                    .p(px(SPACE_M))
                    .rounded(px(crate::kit::OVERLAY_RADIUS))
                    .border_1()
                    .border_color(rgb(p.line_strong))
                    .bg(rgb(p.panel))
                    .child(picture)
            })
        } else {
            None
        };
        use crate::platform::restore_probe::{self, Milestone};
        if self.front
            && let Some(store) = &self.store
            && let Some(id) = store.selected()
        {
            if !narrow_review
                && !full_preview
                && !source_reserved
                && restore_probe::wants(id, Milestone::ComposerReady)
                && store.can_compose(Some(id))
            {
                restore_probe::mark(Milestone::ComposerReady);
            }
            if restore_probe::wants(id, Milestone::ThreadLive)
                && store.state() == &Connection::Ready
                && store
                    .transcript(id)
                    .is_some_and(|t| t.is_ready() && !t.is_loading() && t.error().is_none())
            {
                restore_probe::mark(Milestone::ThreadLive);
            }
        }
        let terminal = (!self.connecting
            && self.launch_error.is_none()
            && self.handoff_pending.is_none()
            && self
                .store
                .as_ref()
                .is_some_and(|store| !matches!(store.state(), Connection::Connecting))
            && unsafe_folder.is_none()
            && !source_reserved)
            .then(|| {
                let project = self.project.clone();
                crate::kit::toolbar_button(
                    p,
                    "open-terminal",
                    "Terminal",
                    true,
                    cx.listener(move |s, _, window, cx| {
                        let directory = s
                            .store
                            .as_ref()
                            .and_then(|store| store.catalog_row(store.selected()?))
                            .map_or_else(|| project.clone(), |row| row.cwd.clone());
                        s.open_shell_terminal(directory, None, window, cx);
                    }),
                )
                .icon(gpui_component::IconName::SquareTerminal)
            });
        let radii = gpui_component::window_corner_radii(window, cx);
        let window_active = window.is_window_active();
        let trailing_window_controls = self
            .top_chrome
            .then(|| crate::chrome::trailing_controls(p, window, cx))
            .flatten();
        let header_state = HeaderState::of(self.store.as_ref(), self.connecting);
        let header_row = if self.top_chrome {
            crate::chrome::drag_strip("workbench-titlebar", window, cx)
        } else {
            div()
                .id("workbench-titlebar")
                .flex()
                .flex_row()
                .items_center()
        };
        let project = self
            .project
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        let project = if project.is_empty() {
            self.project.display().to_string()
        } else {
            project
        };
        let host = self.host_caption.as_deref().unwrap_or_else(|| {
            self.link
                .remote()
                .map_or("This computer", |host| host.name.as_str())
        });
        let route = match &self.route.billing {
            ox_desk_core::runtime::Billing::Api(alias) => format!("API · {alias}"),
            ox_desk_core::runtime::Billing::Subscription => "subscription".into(),
        };
        let scope = SharedString::from(format!(
            "Runs on {host} · {} · {route}",
            self.route.runtime.name()
        ));
        let location = format!("{project} / {host}");
        let location_detail = format!("{} · {scope}", self.project.display());
        let leaf = title.clone().or_else(|| {
            self.store
                .as_ref()?
                .selected()
                .map(|_| "Conversation".to_owned())
        });
        let breadcrumb = col()
            .flex_1()
            .min_w_0()
            .gap(px(SPACE_XS))
            .child(
                row()
                    .min_w_0()
                    .gap(px(SPACE_M))
                    .child(
                        div()
                            .id("conversation-location")
                            .min_w_0()
                            .tooltip(move |window, cx| {
                                gpui_component::tooltip::Tooltip::new(location_detail.clone())
                                    .build(window, cx)
                            })
                            .child(crate::platform::layout_probe::mark_element(
                                crate::small(p, location).truncate(),
                                &"session-host-route".into(),
                                &scope,
                                false,
                            )),
                    )
                    .when(header_state != HeaderState::Idle, |line| {
                        line.child(header_status(p, header_state))
                    }),
            )
            .when_some(leaf, |crumb, leaf| {
                crumb.child(
                    div()
                        .id("current-thread-title")
                        .min_w_0()
                        .truncate()
                        .text_size(p.text(Step::Body) * 1.5)
                        .line_height(p.text(Step::Body) * 2.)
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(if window_active { p.fg } else { p.muted }))
                        .child(leaf.clone())
                        .tooltip(move |window, cx| {
                            gpui_component::tooltip::Tooltip::new(leaf.clone()).build(window, cx)
                        }),
                )
            })
            .when_some(
                self.store.as_ref().and_then(|store| {
                    <ox_desk_core::memory::Attachment as serde::Deserialize>::deserialize(
                        store.session_mark(store.selected()?, "memory_attachment")?,
                    )
                    .ok()
                }),
                |view, attachment| view.child(crate::small(p, attachment.label())),
            )
            .when_some(self.worker_crumb(p, cx), |view, crumb| view.child(crumb));
        let session_tools = row()
            .flex_wrap()
            .min_w_0()
            .gap(px(SPACE_XS))
            .when_some(phone_thread, |tools, thread| {
                let title = title.clone().unwrap_or_else(|| "this session".to_owned());
                tools.child(crate::kit::button(
                    p,
                    "session-open-on-phone",
                    "Open on phone",
                    false,
                    true,
                    cx.listener(move |s, _, _, cx| {
                        cx.emit(OpenOnPhone {
                            scope: ox_desk_core::host_protocol::Scope {
                                project: s.project.clone(),
                                route: s.route.clone(),
                            },
                            thread: thread.clone(),
                            title: title.clone(),
                        })
                    }),
                ))
            })
            .children(review_toggle)
            .children(preview_toggle)
            .children(start_worker)
            .children(move_button);
        let memory_tools = (!memory_activity.is_empty()).then(|| {
            col()
                .id("session-memory-activity")
                .min_w_0()
                .gap_1()
                .child(
                    row()
                        .flex_wrap()
                        .gap_2()
                        .child(crate::small(p, "Recent memory activity"))
                        .when(self.link.remote().is_none(), |line| {
                            line.child(crate::kit::button(
                                p,
                                "manage-session-memory",
                                "Manage memory",
                                false,
                                true,
                                cx.listener(|_, _, _, cx| cx.emit(OpenMemory)),
                            ))
                        }),
                )
                .children(
                    memory_activity
                        .into_iter()
                        .map(|label| crate::small(p, label)),
                )
        });
        let session_tools_open = self.session_tools_open;
        let disclosure = thread_actions.or_else(|| {
            has_tools.then(|| {
                crate::kit::icon(
                    p,
                    "session-tools",
                    gpui_component::IconName::Ellipsis,
                    "Session tools",
                    true,
                    cx.listener(|s, _, _, cx| {
                        s.session_tools_open = !s.session_tools_open;
                        cx.notify();
                    }),
                )
                .toggled(session_tools_open)
                .into_any_element()
            })
        });
        let project_actions_button = (!unavailable
            && self.handoff_pending.is_none()
            && unsafe_folder.is_none()
            && !source_reserved
            && !self.repo_actions.is_empty())
        .then(|| {
            let view = cx.entity().downgrade();
            let actions_snapshot = self.repo_actions.clone();
            let busy_label = self.action_busy.clone();
            let btn_label = busy_label
                .as_ref()
                .map_or_else(|| "Actions".to_owned(), |l| format!("Running {l}…"));
            use gpui_component::menu::DropdownMenu as _;
            crate::kit::toolbar_button(
                p,
                "project-actions",
                btn_label,
                busy_label.is_none(),
                |_, _, _| {},
            )
            .dropdown_menu(move |mut menu, _, _| {
                for act in &actions_snapshot {
                    let target_view = view.clone();
                    let name = act.name.clone();
                    let title = match &act.description {
                        Some(desc) if !desc.trim().is_empty() => {
                            format!("{} · {}", act.label, desc)
                        }
                        _ => act.label.clone(),
                    };
                    menu = menu.item(crate::kit::menu_item(title).on_click(move |_, _, cx| {
                        let _ = target_view.update(cx, |s, cx| {
                            s.trigger_project_action(name.clone(), None, cx);
                        });
                    }));
                }
                menu
            })
        });
        let now_unix = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs() as i64);
        let pr_status_strip = self
            .store
            .as_ref()
            .and_then(|store| {
                let thread = store.selected()?.to_owned();
                let pr = store.pr_watch(&thread)?;
                Some((thread, pr))
            })
            .map(|(thread, pr)| {
                let dot_color = if pr.checks_failed > 0 || pr.has_conflict() {
                    p.error
                } else if !pr.watching || pr.review_decision.as_deref() == Some("CHANGES_REQUESTED")
                {
                    p.warning
                } else if pr.checks_total > 0 && pr.checks_passed == pr.checks_total {
                    p.success
                } else {
                    p.accent
                };
                let summary = if pr.title.trim().is_empty() {
                    pr.summary_line()
                } else {
                    format!("{} · {}", pr.summary_line(), pr.title)
                };
                let inv_thread = thread.clone();
                let stop_thread = thread.clone();
                let resume_thread = thread;
                let resume_spec = ox_desk_core::pr_watch::PrWatchSpec {
                    pr: Some(pr.number.to_string()),
                    repo: (!pr.repo.is_empty()).then(|| pr.repo.clone()),
                    interval_secs: Some(pr.interval_secs),
                    max_wakes: Some(pr.max_wakes),
                    reset_wakes: true,
                };
                let url = pr.url.clone();
                let terminal_state = matches!(pr.state.as_str(), "MERGED" | "CLOSED");
                row()
                    .id("pr-status-strip")
                    .w_full()
                    .min_w_0()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap(px(SPACE_S))
                    .px(px(SPACE_S))
                    .py(px(SPACE_XS))
                    .rounded(px(crate::kit::CONTROL_RADIUS))
                    .border_1()
                    .border_color(rgb(p.line))
                    .bg(rgb(p.panel))
                    .child(
                        row()
                            .flex_1()
                            .min_w_0()
                            .items_center()
                            .gap(px(SPACE_S))
                            .child(
                                div()
                                    .size(px(6.))
                                    .flex_shrink_0()
                                    .rounded(px(1.))
                                    .bg(rgb(dot_color)),
                            )
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(p.text(Step::Meta))
                                    .font_family(crate::appearance::LABEL_FONT)
                                    .text_color(rgb(p.fg))
                                    .child(summary),
                            ),
                    )
                    .child(
                        row()
                            .flex_wrap()
                            .items_center()
                            .gap(px(SPACE_XS))
                            .child(crate::kit::button(
                                p,
                                "pr-watch-investigate",
                                "Investigate",
                                false,
                                true,
                                cx.listener(move |s, _, _, cx| {
                                    s.action(cx, DeskAction::InvestigatePr(inv_thread.clone()));
                                }),
                            ))
                            .when(pr.watching, |actions| {
                                actions.child(crate::kit::button(
                                    p,
                                    "pr-watch-stop",
                                    "Stop watching",
                                    false,
                                    true,
                                    cx.listener(move |s, _, _, cx| {
                                        s.action(
                                            cx,
                                            DeskAction::StopWatchingPr(stop_thread.clone(), None),
                                        );
                                    }),
                                ))
                            })
                            .when(!pr.watching && !terminal_state, |actions| {
                                actions.child(crate::kit::button(
                                    p,
                                    "pr-watch-resume",
                                    "Resume watching",
                                    false,
                                    true,
                                    cx.listener(move |s, _, _, cx| {
                                        s.action(
                                            cx,
                                            DeskAction::WatchPr(
                                                resume_thread.clone(),
                                                resume_spec.clone(),
                                            ),
                                        );
                                    }),
                                ))
                            })
                            .when(!url.is_empty(), |actions| {
                                actions.child(crate::kit::button(
                                    p,
                                    "pr-watch-open-url",
                                    "Open PR",
                                    false,
                                    true,
                                    move |_, _, cx| cx.open_url(&url),
                                ))
                            }),
                    )
            });
        let header_bar = col()
            .flex_shrink_0()
            .w_full()
            .bg(rgb(p.bg))
            .when(self.top_chrome, |d| d.rounded_tr(radii.top_right))
            .child(
                header_row
                    .w_full()
                    .when(self.top_chrome, |strip| {
                        strip.min_h(px(crate::chrome::TITLEBAR_HEIGHT))
                    })
                    .children(trailing_window_controls.map(|controls| {
                        row()
                            .w_full()
                            .justify_end()
                            .px(px(crate::kit::SPACE_M))
                            .child(crate::chrome::control_separator(p))
                            .child(controls)
                    })),
            )
            .child(
                col()
                    .w(detail_width)
                    .max_w_full()
                    .px(gutter)
                    .items_center()
                    .child(
                        col()
                            .w_full()
                            .max_w(measure)
                            .pt(px(if ready { SPACE_S } else { SPACE_L }))
                            .pb(px(if ready { SPACE_S } else { SPACE_M }))
                            .gap(px(SPACE_XS))
                            .border_b_1()
                            .border_color(rgb(p.line))
                            .child(
                                row()
                                    .min_h(px(44.))
                                    .gap(px(SPACE_S))
                                    .child(breadcrumb)
                                    .children(self.board_buttons(cx))
                                    .children(self.side_toggle(cx))
                                    .children(continue_elsewhere_btn)
                                    .children(project_actions_button)
                                    .children(terminal)
                                    .children(disclosure),
                            )
                            .children(pr_status_strip)
                            .when(session_tools_open && has_tools, |header| {
                                header.child(session_tools).children(memory_tools)
                            })
                            .children(thread_edit),
                    ),
            );
        let mut notices: Vec<AnyElement> = Vec::new();
        if let Some(error) = self
            .launch_error
            .as_deref()
            .filter(|e| !self.connecting && crate::protocol_update::Mismatch::parse(e).is_none())
        {
            let error = if unavailable && unsafe_folder.is_none() {
                reconnect_message(error)
            } else {
                error.to_owned()
            };
            notices.push(
                crate::kit::error_banner_dismiss(
                    p,
                    ("workbench-launch-error", "Copy"),
                    &error,
                    ("Desktop → Session controls", None),
                    |_, report, _, cx| cx.emit(report),
                    "workbench-launch-error-dismiss",
                    cx.listener(|s, _, _, cx| {
                        s.launch_error = None;
                        cx.notify();
                    }),
                    cx,
                )
                .into_any_element(),
            );
        }
        if let Some(notice) = self.launch_notice.clone() {
            notices.push(
                crate::kit::banner_tone_dismiss(
                    p,
                    "workbench-launch-notice",
                    "workbench-launch-notice-dismiss",
                    p.accent,
                    notice,
                    cx.listener(|s, _, _, cx| {
                        s.launch_notice = None;
                        cx.notify();
                    }),
                )
                .into_any_element(),
            );
        }
        if let Some(pending) = self.handoff_pending.clone() {
            notices.push(
                crate::kit::banner_tone(p, "workbench-handoff-pending", p.accent, pending)
                    .into_any_element(),
            );
        }
        if let Some(store) = &self.store {
            match store.state() {
                Connection::Closed(message)
                    if !self.connecting
                        && self.launch_error.is_none()
                        && crate::protocol_update::Mismatch::parse(message).is_none()
                        && self.dismissed_connection_error.as_deref() != Some(message.as_str()) =>
                {
                    let dismissed = message.clone();
                    notices.push(
                        crate::kit::error_banner_dismiss(
                            p,
                            ("workbench-connection-error", "Copy"),
                            &if unsafe_folder.is_some() {
                                message.clone()
                            } else {
                                reconnect_message(message)
                            },
                            ("Desktop → Session connection", None),
                            |_, report, _, cx| cx.emit(report),
                            "workbench-connection-error-dismiss",
                            cx.listener(move |s, _, _, cx| {
                                s.dismissed_connection_error = Some(dismissed.clone());
                                cx.notify();
                            }),
                            cx,
                        )
                        .into_any_element(),
                    )
                }
                Connection::SignInRequired if !self.connecting && !self.dismissed_sign_in => {
                    notices.push(
                        crate::kit::banner_tone_dismiss(
                            p,
                            "workbench-sign-in",
                            "workbench-sign-in-dismiss",
                            p.warning,
                            format!("Sign in to {}.", self.route.runtime.account()),
                            cx.listener(|s, _, _, cx| {
                                s.dismissed_sign_in = true;
                                cx.notify();
                            }),
                        )
                        .into_any_element(),
                    )
                }
                _ => {}
            }
            if let Some((id, error)) = store
                .selected()
                .and_then(|id| Some((id.to_owned(), store.transcript(id)?.error()?.to_owned())))
            {
                notices.push(
                    crate::kit::error_banner_dismiss(
                        p,
                        ("workbench-transcript-error", "Copy"),
                        &error,
                        ("Desktop → Session transcript", Some(self.project.clone())),
                        |_, report, _, cx| cx.emit(report),
                        "workbench-transcript-error-dismiss",
                        cx.listener(move |s, _, _, cx| {
                            s.action(cx, DeskAction::DismissError(id.clone()))
                        }),
                        cx,
                    )
                    .into_any_element(),
                );
            }
            if let Some((thread, qr)) = store
                .selected()
                .and_then(|id| Some((id.to_owned(), store.quota_resume(id)?)))
            {
                let armed = qr.state == ox_desk_core::quota_resume::QuotaResumeState::Armed;
                let tone = if armed { p.accent } else { p.warning };
                let arm_thread = thread.clone();
                let cancel_thread = thread;
                let resets_at = qr.resets_at;
                notices.push(
                    crate::kit::banner_tone(
                        p,
                        "workbench-quota-auto-resume",
                        tone,
                        qr.banner_text(now_unix),
                    )
                    .when(!armed, |b| {
                        let dismiss_thread = cancel_thread.clone();
                        b.child(crate::kit::button(
                            p,
                            "arm-quota-resume",
                            "Resume when limit resets",
                            false,
                            true,
                            cx.listener(move |s, _, _, cx| {
                                s.action(
                                    cx,
                                    DeskAction::ArmQuotaResume(arm_thread.clone(), Some(resets_at)),
                                );
                            }),
                        ))
                        .child(crate::kit::button(
                            p,
                            "dismiss-quota-resume",
                            "Dismiss",
                            false,
                            true,
                            cx.listener(move |s, _, _, cx| {
                                s.action(cx, DeskAction::CancelQuotaResume(dismiss_thread.clone()));
                            }),
                        ))
                    })
                    .when(armed, |b| {
                        b.child(crate::kit::button(
                            p,
                            "cancel-quota-resume",
                            "Cancel auto-resume",
                            false,
                            true,
                            cx.listener(move |s, _, _, cx| {
                                s.action(cx, DeskAction::CancelQuotaResume(cancel_thread.clone()));
                            }),
                        ))
                    })
                    .into_any_element(),
                );
            }
        }
        if let Some(notice) = self.launch_notice.as_deref() {
            notices.push(
                crate::kit::banner_tone_dismiss(
                    p,
                    "workbench-action-notice",
                    "workbench-action-notice-dismiss",
                    p.accent,
                    notice,
                    cx.listener(|s, _, _, cx| {
                        s.launch_notice = None;
                        cx.notify();
                    }),
                )
                .into_any_element(),
            );
        }
        let conversation = (!narrow_review && !full_preview).then(|| {
            col()
                .w_full()
                .max_w(measure)
                .flex_1()
                .min_h_0()
                .pt(px(SPACE_S))
                .when_some(
                    self.store
                        .as_ref()
                        .and_then(|s| s.selected().filter(|id| s.in_terminal(id)))
                        .map(str::to_owned),
                    |view, id| {
                        view.child(crate::kit::button(
                            p,
                            "resume-here",
                            format!(
                                "Resume here after closing stock {}",
                                self.route.runtime.name()
                            ),
                            false,
                            true,
                            cx.listener(move |s, _, _, cx| {
                                s.action(cx, DeskAction::ResumeHere(id.clone()))
                            }),
                        ))
                    },
                )
                .when(
                    self.retries.attempted > 0 && header_state == HeaderState::Connecting,
                    |view| {
                        view.child(crate::kit::banner_tone(
                            p,
                            "workbench-reconnecting",
                            p.accent,
                            "Connecting to the session host…",
                        ))
                    },
                )
                .when(unavailable, |view| {
                    view.child(match unsafe_folder.clone() {
                        Some(folder) => row().child(crate::kit::button(
                            p,
                            "fix-permissions",
                            "Fix permissions",
                            true,
                            true,
                            cx.listener(move |s, _, window, cx| {
                                s.fix_permissions(folder.clone(), window, cx)
                            }),
                        )),
                        None => row().child(crate::kit::button(
                            p,
                            "retry-connection",
                            "Reconnect",
                            false,
                            true,
                            cx.listener(|s, _, window, cx| {
                                cx.emit(ReconnectRequested);
                                s.reconnect(window, cx);
                            }),
                        )),
                    })
                })
                .when_some(
                    self.store.as_ref().and_then(|store| {
                        let transcript_error = store
                            .selected()
                            .and_then(|id| store.transcript(id))
                            .and_then(|transcript| transcript.error());
                        store
                            .command_notice()
                            .filter(|notice| Some(*notice) != transcript_error)
                    }),
                    |d, message| {
                        d.child(
                            crate::kit::banner_tone(
                                p,
                                "workbench-command-notice",
                                p.accent,
                                message,
                            )
                            .flex_shrink_0()
                            .child(crate::kit::diagnostic_actions(
                                p,
                                ("copy-command-notice", "Copy"),
                                message,
                                ("Desktop → Session notice", None),
                                |_, report, _, cx| cx.emit(report),
                                cx,
                            ))
                            .child(crate::kit::button(
                                p,
                                "dismiss-notice",
                                "Dismiss",
                                false,
                                true,
                                cx.listener(|s, _, _, cx| s.action(cx, DeskAction::DismissNotice)),
                            )),
                        )
                    },
                )
                .when(!notices.is_empty(), |view| {
                    view.child(
                        col()
                            .w_full()
                            .flex_shrink_0()
                            .gap(px(crate::kit::SPACE_XS))
                            .children(notices),
                    )
                })
                .children(transcript)
                .children(inline_terminal)
                .when_some(
                    self.store.as_ref().and_then(|store| {
                        store.session_mark(store.selected()?, "session_messages")
                    }),
                    |view, messages| {
                        view.child(
                            col()
                                .id("sent-session-messages")
                                .max_h(px(140.))
                                .flex_shrink_0()
                                .overflow_y_scroll()
                                .gap_2()
                                .px_3()
                                .children(
                                    ox_desk_core::session_message::recorded(messages)
                                        .into_iter()
                                        .map(|message| {
                                            let message = message.sent();
                                            super::transcript::relay_card(p, &message, div())
                                                .child(div().w_full().min_w_0().child(message.text))
                                        }),
                                ),
                        )
                    },
                )
                .map(|view| {
                    let action_approval_sheet =
                        self.pending_action_approval.clone().map(|pending| {
                            let action_name = pending.action_name;
                            let sha256 = pending.prompt.sha256.clone();
                            crate::kit::inline_sheet(p, "hook-approval-sheet")
                                .border_color(rgb(p.warning))
                                .child(crate::kit::micro_label(p, "REPOSITORY ACTION APPROVAL"))
                                .child(crate::small(
                                    p,
                                    format!(
                                        "Approve this exact SHA-256 script digest to run {}.",
                                        pending.prompt.label
                                    ),
                                ))
                                .child(
                                    div()
                                        .font_family(crate::appearance::LABEL_FONT)
                                        .text_size(p.text(Step::Meta))
                                        .text_color(rgb(p.fg))
                                        .child(pending.prompt.command_display),
                                )
                                .child(
                                    div()
                                        .font_family(crate::appearance::LABEL_FONT)
                                        .text_size(p.text(Step::Meta))
                                        .text_color(rgb(p.muted))
                                        .truncate()
                                        .child(format!("SHA-256: {}", pending.prompt.sha256)),
                                )
                                .when_some(pending.prompt.script_excerpt, |s, excerpt| {
                                    s.child(
                                        div()
                                            .p_2()
                                            .rounded_sm()
                                            .bg(rgb(p.bg))
                                            .border_1()
                                            .border_color(rgb(p.line))
                                            .font_family(crate::appearance::LABEL_FONT)
                                            .text_size(p.text(Step::Meta))
                                            .text_color(rgb(p.muted))
                                            .child(excerpt),
                                    )
                                })
                                .child(
                                    row()
                                        .flex_wrap()
                                        .gap(px(SPACE_S))
                                        .pt_1()
                                        .child(crate::kit::button(
                                            p,
                                            "approve-action-sha256",
                                            "Approve SHA-256 & run",
                                            false,
                                            self.action_busy.is_none(),
                                            cx.listener(move |s, _, _, cx| {
                                                s.trigger_project_action(
                                                    action_name.clone(),
                                                    Some(sha256.clone()),
                                                    cx,
                                                );
                                            }),
                                        ))
                                        .child(crate::kit::button(
                                            p,
                                            "close-action-approval",
                                            "Close",
                                            false,
                                            true,
                                            cx.listener(|s, _, _, cx| {
                                                s.pending_action_approval = None;
                                                cx.notify();
                                            }),
                                        )),
                                )
                        });
                    let suggest_compaction = cx
                        .global::<crate::preferences::behavior::Active>()
                        .0
                        .suggest_cache_ttl_compaction;
                    let cache_ttl_chip = suggest_compaction
                        .then(|| {
                            let store = self.store.as_ref()?;
                            let thread = store.selected()?.to_owned();
                            let cc = store.cache_compaction(&thread)?;
                            let dismissed_at =
                                self.dismissed_cache_compaction.get(&thread).copied();
                            cc.should_surface(now_unix, dismissed_at)
                                .then_some((thread, cc))
                        })
                        .flatten()
                        .map(|(thread, cc)| {
                            let compact_thread = thread.clone();
                            let dismiss_thread = thread;
                            let last_active_at = cc.last_active_at;
                            row()
                                .id("cache-ttl-compaction-chip")
                                .w_full()
                                .min_w_0()
                                .flex_wrap()
                                .items_center()
                                .justify_between()
                                .gap(px(SPACE_S))
                                .px(px(SPACE_S))
                                .py(px(SPACE_XS))
                                .rounded(px(crate::kit::CONTROL_RADIUS))
                                .border_1()
                                .border_color(rgb(p.line))
                                .bg(rgb(p.panel))
                                .child(
                                    crate::small(p, cc.chip_label(now_unix))
                                        .min_w_0()
                                        .truncate(),
                                )
                                .child(
                                    row()
                                        .flex_wrap()
                                        .items_center()
                                        .gap(px(SPACE_XS))
                                        .child(crate::kit::button(
                                            p,
                                            "compact-before-cache-expires",
                                            "Compact before cache expires",
                                            false,
                                            true,
                                            cx.listener(move |s, _, _, cx| {
                                                s.dismissed_cache_compaction
                                                    .insert(compact_thread.clone(), last_active_at);
                                                s.action(
                                                    cx,
                                                    DeskAction::CompactThread(
                                                        compact_thread.clone(),
                                                    ),
                                                );
                                            }),
                                        ))
                                        .child(crate::kit::button(
                                            p,
                                            "dismiss-cache-compaction-chip",
                                            "Dismiss",
                                            false,
                                            true,
                                            cx.listener(move |s, _, _, cx| {
                                                s.dismissed_cache_compaction
                                                    .insert(dismiss_thread.clone(), last_active_at);
                                                cx.notify();
                                            }),
                                        )),
                                )
                        });
                    let dock = col()
                        .w_full()
                        .gap(px(SPACE_S))
                        .children(self.paused_game_strip(p, cx))
                        .children(activity_status.filter(|_| !source_reserved))
                        .children(self.workers_line(p, cx))
                        .when_some(self.worker_update.as_deref(), |line, update| {
                            line.child(crate::platform::layout_probe::mark_element(
                                crate::small(p, update.to_owned()).truncate(),
                                &"worker-update".into(),
                                &update.into(),
                                false,
                            ))
                        })
                        .children(planner_overlay)
                        .children(portable_overlay)
                        .children(launch)
                        .children(file_preview)
                        .children(move_panel)
                        .children(action_approval_sheet)
                        .children(cache_ttl_chip)
                        .children(asks)
                        .children(composer)
                        .children(picture)
                        .children(usage);
                    if ready {
                        view.child(self.empty_state(p, dock, window.viewport_size().height, cx))
                    } else {
                        view.child(dock.flex_shrink_0().pt(px(SPACE_S)))
                    }
                })
        });
        let split = row()
            .flex_1()
            .min_h_0()
            .w_full()
            .when_some(conversation, |layout, conversation| {
                layout.child(
                    // The whole conversation takes files, not only the composer.
                    crate::kit::file_drop::target(col(), cx)
                        .flex_1()
                        .min_w_0()
                        .h_full()
                        .items_center()
                        .px(gutter)
                        .pb(gutter)
                        .child(conversation),
                )
            })
            .on_mouse_move(cx.listener(|s, event: &MouseMoveEvent, window, cx| {
                if !s.resizing_review {
                    return;
                }
                if event.pressed_button == Some(MouseButton::Left) {
                    let available = window.viewport_size().width - event.position.x;
                    let limit = f32::from(s.pane_width - px(465.)).clamp(230., 860.);
                    let next = f32::from(available).clamp(230., limit) as u32;
                    if next != s.review_width {
                        s.review_width = next;
                        cx.notify();
                    }
                } else {
                    s.resizing_review = false;
                    s.review_layout_changed(cx);
                    cx.notify();
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|s, _, _, cx| {
                    if s.resizing_review {
                        s.resizing_review = false;
                        s.review_layout_changed(cx);
                        cx.notify();
                    }
                }),
            )
            .when_some(review, |d, pane| {
                let resizing = self.resizing_review;
                let line_color = if resizing {
                    p.accent
                } else {
                    crate::appearance::mix(p.bg, p.line, 72)
                };
                let accent = p.accent;
                d.when(!narrow_review, |layout| {
                    layout.child(
                        div()
                            .id("review-divider")
                            .group("review-divider")
                            .w(px(5.))
                            .h_full()
                            .flex()
                            .flex_row()
                            .cursor_col_resize()
                            .bg(rgb(p.bg))
                            .child(div().w(px(2.)).h_full().bg(rgb(p.bg)))
                            .child(
                                div()
                                    .w(px(if resizing { 2. } else { 1. }))
                                    .h_full()
                                    .bg(rgb(line_color))
                                    .group_hover("review-divider", move |d| {
                                        d.w(px(2.)).bg(rgb(accent))
                                    }),
                            )
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|s, event: &MouseDownEvent, _, cx| {
                                    // Double-click returns to the usual width.
                                    s.resizing_review = event.click_count < 2;
                                    if !s.resizing_review {
                                        s.review_width = REVIEW_WIDTH;
                                        s.review_layout_changed(cx);
                                    }
                                    cx.notify();
                                }),
                            ),
                    )
                })
                .child(
                    col()
                        .h_full()
                        .w(px(self.review_width as f32))
                        .flex_shrink_0()
                        .when(narrow_review, |pane| pane.w_full().min_w_0())
                        .child(pane),
                )
            })
            .children(preview);
        col()
            .size_full()
            .bg(rgb(p.bg))
            .text_color(rgb(p.fg))
            .child(header_bar)
            .children(detail_move_panel.map(|panel| panel.flex_shrink_0()))
            .child(if let Some(board) = self.board_panel(window, cx) {
                board
            } else {
                split.into_any_element()
            })
            .into_any_element()
    }
}

#[cfg(test)]
mod tests;
