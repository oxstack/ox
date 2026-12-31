#[cfg(target_os = "android")]
use crate::android_qr as qr;
#[cfg(all(target_os = "android", feature = "android-fcm"))]
mod android_alerts;
use crate::arcade::{
    self, Palette, TabIcon, Tone,
    cabinet::{Left, MarqueeEasterEgg, PocketCabinet},
    runner::{Finished, PetOx, PlayRequested, Runner},
    scene::{self, Scene},
};
use crate::defined_projects::Status as WorkerStatus;
use crate::device_auth;
use crate::host_details;
#[cfg(target_os = "ios")]
use crate::ios_composer;
#[cfg(target_os = "ios")]
use crate::ios_qr as qr;
use crate::key_transfer;
use crate::layout::{Motion, Room};
#[cfg(target_os = "android")]
use crate::native_transcript;
use crate::pairing_open::{self, PairHint, Pasted};
use crate::preferences::{self, Appearance, ReduceMotion, TextSize};
use crate::{
    about, back, catalog, catalog_rows, code_copy, composer_mentions,
    conversation_view::{self, CopyPart, EmptyStage},
    destination_review, handoff, host_connection, keyboard_on_tap, move_destinations, move_open,
    move_status,
    probe::Probe,
    provider_keys::{self, ProviderKeys},
    remote::{self, Directory, Folders, PairedHost, Session},
    route_picker, running,
    settings_ui::{self, SettingsUi},
    terminal::{Terminal, TerminalEvent},
    turn_review, updates,
};
#[cfg(target_os = "android")]
use gpui::EntityInputHandler as _;
use gpui::{
    Animation, AnimationExt as _, AnyElement, App, AppContext, ClickEvent, Context, Entity,
    Focusable as _, InteractiveElement as _, IntoElement, ListAlignment, ListState, MouseButton,
    ParentElement as _, Render, ScrollHandle, SharedString, StatefulInteractiveElement as _,
    StyleRefinement, Styled as _, Subscription, Task, WeakEntity, Window, div,
    prelude::FluentBuilder, px, relative, rgb,
};
use gpui_component::{
    ActiveTheme as _, Disableable as _, Selectable as _,
    button::{Button, ButtonVariants as _},
    checkbox::Checkbox,
    input::{Input, InputEvent, InputState, Textarea, TextareaState},
    scroll::ScrollableElement as _,
    switch::Switch,
    text::{TextView, TextViewState, TextViewStyle},
};
use gpui_mobile::KeyboardType;
use ox_desk_core::worker_roster::{self, Counts as WorkerCounts};
use ox_desk_core::{
    actions::Action,
    activity,
    asks::{choice_selected, toggle_choice},
    changed::Changed,
    host_protocol::Scope,
    origin::{LinkedWorkerSummary, linked_worker_roster},
    pocket_arcade::{CartridgeGame, Stash, TurnStatus, TurnView, TurnWatch},
    runtime::{RequestId, Route},
    slash::{self, Suggestion},
    store::{
        Connection, Store, ThreadRow,
        replica::{ReplicaDrafts, StopState},
    },
    transcript::{
        Entry, ItemKey, Row, Transcript,
        item::{FileChange, Item, reasoning_parts},
    },
};
use ox_host_web::client::{self, PairedClient};
use std::{
    cell::{Cell, RefCell},
    collections::{BTreeSet, HashMap},
    io,
    path::PathBuf,
    rc::Rc,
    time::Instant,
};

use crate::{
    ask_arrival::AskArrival,
    devices,
    drafts::{DraftKey, DraftStorage, DraftWriter},
    file_change,
    markdown_cache::{CachedMarkdown, MarkdownCache, StyleKey},
    preferences::EnterKey,
    reconnect::Recovery,
    session_link,
    session_tree::{self, FoldState, ParentDestination, Role, TreeCounts, TreeInput, TreeRow},
};

#[cfg(target_os = "ios")]
use crate::push;
#[cfg(any(target_os = "ios", all(target_os = "android", feature = "android-fcm")))]
use crate::push::{AlertIntent, AlertKind};
#[cfg(any(target_os = "ios", all(target_os = "android", feature = "android-fcm")))]
use crate::tap::{self, Phase as TapPhase, Resolution as TapResolution, Taps};
#[cfg(any(target_os = "ios", all(target_os = "android", feature = "android-fcm")))]
mod alert_choices;
pub(crate) mod attachment_picker;
#[cfg(target_os = "ios")]
mod notifications;
#[cfg(any(target_os = "ios", all(target_os = "android", feature = "android-fcm")))]
use ox_host_web::{
    approval_ref,
    client::{self as host_client, ApprovalLookup},
};

const SIGN_IN_TO_RUNTIME: &str = "Sign in to this runtime on the OX host, then reconnect.";

mod all_hosts;
pub(crate) mod conversation_rows;
#[cfg(target_os = "ios")]
mod delivered_alerts;
mod fleet;
mod host_push;
mod link_recovery;
mod linked_worker;
mod literal_view;
mod memory_view;
mod mission_control;
mod older_history;
mod planner_sheet;
mod portable_task_sheet;
mod projects_view;
mod protocol_update;
mod route_selector;
mod routines;
pub(crate) mod scroll_rows;
mod selectable_line;
mod tool_group;
use scroll_rows::mobile_list;
#[cfg(all(target_os = "ios", target_abi = "sim"))]
mod alignment_test;
#[cfg(all(target_os = "ios", target_abi = "sim"))]
mod scroll_test;
#[cfg(all(target_os = "ios", target_abi = "sim"))]
mod stack_stress;
mod worker_launch;

use memory_view::ProjectMemoryState;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Screen {
    Usage,
    SessionDetails,
    Model,
    Pair,
    Appearance,
    TextSize,
    EnterKey,
    /// Settings › All hosts overview.
    AllHosts,
    Projects,
    /// One defined project: its folders, details and worker rules.
    Project,
    NewProject,
    /// Choose the project a recent thread's folder joins.
    AddToProject,
    Hosts,
    Folders,
    Routes,
    ProjectMemory,
    Routines,
    Catalog,
    Sessions,
    Conversation,
    TurnReview,
    StarredModels,
    FindTranscript,
    Terminal,
    Handoff,
    WorkerLaunch,
    MoveDestinations,
    WorkerLinks,
    LinkedWorkers,
    Settings,
    Connection,
    ChatGpt,
    KeyTransfer,
    Devices,
    Updates,
    HostDetails,
    /// Settings › Agents & sessions.
    AgentsSessions,
    AdvancedConfiguration,
    Running,
    Claude,
    Antigravity,
    Providers,
    /// Only the debug build opens this fixture screen; keep the variant in the
    /// release binary without a dead-code warning.
    #[cfg_attr(not(any(debug_assertions, target_os = "ios")), allow(dead_code))]
    InputTest,
    ArcadeGallery,
    ProviderKeys,
    WebSearch,
    /// Settings › About OX Mobile.
    About,
}

/// What the Routes screen chooses a route for.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum RoutePick {
    /// A folder's sessions, as it always has.
    #[default]
    Folder,
    /// A new thread in the scratch folder `start_thread_in` names.
    NewThread,
    /// The draft open in Conversation moves to another route before its first
    /// message, in the same folder.
    Draft,
    /// The host's default for new threads, from Settings. Opens nothing.
    Default,
}

impl RoutePick {
    fn title(self) -> &'static str {
        match self {
            Self::Folder => "Choose a route",
            Self::NewThread => "New thread on…",
            Self::Draft => "Harness and provider",
            Self::Default => "New threads",
        }
    }

    fn back(self) -> Screen {
        match self {
            Self::Folder | Self::NewThread => Screen::Projects,
            Self::Draft => Screen::Conversation,
            Self::Default => Screen::Settings,
        }
    }
}

/// Where the Routes screen's Back control goes. The recorded origin wins, so a
/// picker opened from Model, Sessions, Project or Conversation returns there
/// instead of dumping the person on Home.
fn routes_back(route_back: Option<Screen>, pick: RoutePick) -> Screen {
    route_back.unwrap_or_else(|| pick.back())
}

enum SessionOpen {
    Normal,
    ErrorReport(ox_desk_core::error_report::ErrorReport),
    Recover,
    Catalog(catalog::PendingOpen),
    CatalogDraftApproval,
    Invitation {
        origin: String,
        thread: String,
    },
    Moved(MovedOpen),
    RemoteHandoff(RemoteHandoffOpen),
    LinkedWorker(Box<linked_worker::Opening>),
    #[cfg(any(target_os = "ios", all(target_os = "android", feature = "android-fcm")))]
    Tap {
        generation: u64,
        thread: tap::Thread,
        destination: Option<Box<remote::ApprovalPairing>>,
    },
}

const OPEN_SESSION_NOTE: &str = "That conversation could not be opened. It may have moved or closed. You can open it from Activity.";

#[derive(Clone)]
struct MoveSource {
    pairing: String,
    identity: String,
    scope: Scope,
    thread: String,
    receipt: move_open::Receipt,
}

/// A transcript Find match the conversation is showing, with the whole result
/// set so the compact `MATCH n/m` bar can step without reopening Find.
struct FindJump {
    binding: crate::session_usage::Binding,
    needle: String,
    matches: Vec<ItemKey>,
    at: usize,
}

impl PartialEq for MoveSource {
    fn eq(&self, other: &Self) -> bool {
        self.pairing == other.pairing
            && self.identity == other.identity
            && move_open::same_scope(&self.scope, &other.scope)
            && self.thread == other.thread
            && self.receipt == other.receipt
    }
}

struct MovedOpen {
    generation: u64,
    source: MoveSource,
    saved: remote::MovePairing,
}

#[cfg(target_os = "ios")]
#[derive(PartialEq, Eq)]
enum ComposerOwner {
    Hidden,
    Probe,
    Gallery,
    Conversation(Option<Scope>, Option<String>, Option<String>),
    /// The compose line of the terminal on screen.
    Terminal(gpui::Entity<Terminal>),
}

#[derive(Clone, PartialEq, Eq)]
struct ReviewedAsk {
    id: RequestId,
    token: String,
}

struct SecretFieldState {
    review: ReviewedAsk,
    input: Entity<InputState>,
    revealed: bool,
    _subscription: Subscription,
}

impl SecretFieldState {
    fn clear(&mut self, window: &mut Window, cx: &mut App) {
        self.revealed = false;
        self.input.update(cx, |f, cx| {
            f.set_value("", window, cx);
            // Replace `InputState` to wipe retained undo/redo edit history and rope buffers.
            *f = InputState::new(window, cx)
                .placeholder("Enter secret value")
                .masked(true);
        });
    }
}

const SECRET_PRIVACY_CAPTION: &str = "Stored in 0600 temp file · never enters model context";

/// One row above the composer: a slash command, or an `@` file the host
/// searched for the exact token the person is editing. Choosing either only
/// changes the draft.
#[derive(Clone)]
enum SuggestionRow {
    Command(Suggestion),
    File(composer_mentions::Match),
}

impl SuggestionRow {
    #[cfg(target_os = "android")]
    fn title(&self) -> &str {
        match self {
            Self::Command(command) => &command.command,
            Self::File(file) => &file.path,
        }
    }

    #[cfg(target_os = "android")]
    fn label(&self) -> &str {
        match self {
            Self::Command(command) => &command.label,
            Self::File(file) => file.badge,
        }
    }

    #[cfg(target_os = "android")]
    fn accessibility_label(&self) -> String {
        match self {
            Self::Command(command) => format!("{}, {}", command.command, command.label),
            Self::File(file) => format!("Insert {} {}", file.badge, file.path),
        }
    }
}

/// The address found for a notification on the paired host.
#[cfg(any(target_os = "ios", all(target_os = "android", feature = "android-fcm")))]
#[derive(Clone)]
struct TappedAlert {
    scope: Scope,
    thread: tap::Thread,
    destination: Option<remote::ApprovalPairing>,
}

#[derive(Clone)]
struct RemoteHandoffOpen {
    pairing: String,
    origin: String,
    host_id: String,
    /// `Some(thread)` opens the started conversation directly; `None` subscribes
    /// to the destination scope on `Screen::Sessions` so a `YoloAsksEveryTime`
    /// approval can be answered on screen.
    thread: Option<String>,
}

/// An in-flight cross-host handoff tracked independently of [`HandoffForm`] so
/// switching to the destination host and scope to answer a `YoloAsksEveryTime`
/// approval keeps the waiting `ReceiveRemoteHandoff` request alive.
struct PendingRemoteHandoff {
    generation: u64,
    dest_pairing: String,
    awaiting_approval: bool,
    _remote_task: Task<()>,
    _phase_task: Task<()>,
}

/// The open "Continue in…" form. Its source binding is fixed when it opens, so
/// a selection or host change cannot make it act on another conversation.
struct HandoffForm {
    binding: handoff::Binding,
    target_host: handoff::TargetHost,
    remote_destinations: Vec<handoff::RemoteDestination>,
    discovering_hosts: bool,
    route: Option<Route>,
    mode: ox_desk_core::modes::ModeRequest,
    request_id: Option<String>,
    remote_phase: handoff::RemotePhase,
    status: Option<String>,
    error: Option<String>,
    /// This attempt finished or its delivery could not be confirmed.
    done: bool,
    /// The session this form started, until it is opened or left behind.
    started: Option<(Scope, String)>,
    _discover_task: Option<Task<()>>,
}

/// The conversation an ask belongs to and its questions.
type Asked = (Option<String>, Vec<ox_desk_core::asks::Question>);

/// Key-transfer review and explicit send state.
///
/// One request is outstanding at a time. `generation` is bumped whenever the
/// screen, the selected destination or the paired host changes, so a reply
/// that describes anything else is dropped instead of shown.
///
/// `chosen` holds only names and scopes copied from `review`; it is cleared
/// whenever a new review arrives. `sending` blocks a second tap while one send
/// is out. A send that errors, and a send the host confirmed, both set `stale`
/// because neither leaves revisions that can authorize another send: an error
/// may hide a write that reached the host, and a confirmed write changes the
/// destination. The screen then refuses to send until a fresh review is read.
#[derive(Default)]
struct KeyTransferState {
    destinations: Option<Vec<key_transfer::Destination>>,
    destinations_error: Option<String>,
    pair_error: Option<String>,
    selected: Option<key_transfer::Destination>,
    review: Option<key_transfer::Review>,
    review_error: Option<String>,
    chosen: BTreeSet<key_transfer::Selection>,
    /// The pairing epoch `review` was read under, rechecked before a send.
    review_epoch: u64,
    /// The host's confirmed reply and the request size it answered.
    receipt: Option<(key_transfer::Receipt, usize)>,
    /// A send that the phone could not confirm. The review stays stale.
    send_error: Option<String>,
    /// The review can no longer authorize a send.
    stale: bool,
    busy: bool,
    pairing_destination: bool,
    sending: bool,
    authenticating: bool,
    generation: u64,
    request: Option<Task<()>>,
}

impl KeyTransferState {
    fn blocked(&self) -> bool {
        self.busy || self.pairing_destination || self.sending || self.authenticating
    }

    fn cancel(&mut self) {
        self.request = None;
        self.busy = false;
        self.pairing_destination = false;
        // Dropping the task abandons a send whose outcome is unknown. It is
        // never replayed; returning to the screen reads a fresh review.
        self.sending = false;
        self.authenticating = false;
        self.generation = self.generation.wrapping_add(1);
    }

    fn reset(&mut self) {
        self.cancel();
        self.destinations = None;
        self.destinations_error = None;
        self.pair_error = None;
        self.selected = None;
        self.review = None;
        self.review_error = None;
        self.chosen.clear();
        self.review_epoch = 0;
        self.receipt = None;
        self.send_error = None;
        self.stale = false;
    }
}

/// The host and scope the lock-screen preview was opted in for. This identity
/// stays in memory and never crosses the C bridge.
#[cfg(all(target_os = "ios", feature = "live-activity"))]
#[derive(Clone, PartialEq, Eq)]
struct PreviewKey {
    origin: String,
    scope: Scope,
}

#[derive(Default)]
enum ProjectsRefresh {
    #[default]
    Idle,
    Loading {
        _task: Task<()>,
    },
    Interrupted,
}

mod review_tools;
pub(crate) struct Mobile {
    review_sheet: review_tools::Sheet,
    screen: Screen,
    #[cfg(all(target_os = "ios", target_abi = "sim"))]
    settings_test: bool,
    /// Where Settings was scrolled to, so Back from a row returns to it.
    settings_scroll: gpui::ScrollHandle,
    #[cfg(all(target_os = "ios", target_abi = "sim"))]
    stack_stress: bool,
    /// This phone's choice, applied to the GPUI theme and the native surfaces.
    appearance: Appearance,
    appearance_back: Screen,
    /// This phone's choice, applied to the GPUI theme's base font size.
    text_size: TextSize,
    text_size_back: Screen,
    #[cfg(target_os = "android")]
    _text_scale_events: Task<()>,
    /// This phone's own motion choice. It can reduce motion, never restore it
    /// over the phone's accessibility setting.
    reduce_motion: ReduceMotion,
    confirm_host_removal: preferences::ConfirmHostRemoval,
    // Read on the event loop. Android must call Java from the native stack.
    phone_motion_allowed: Option<bool>,
    queue_next: bool,
    allow_shared_checkout_rewind: bool,
    enter_key: EnterKey,
    enter_key_back: Screen,
    conversation_back: Screen,
    before_test: Screen,
    probe: Option<Entity<Probe>>,
    pub(crate) catalog: catalog::Catalog,
    providers: Option<Entity<crate::providers::Providers>>,
    starred_models: Option<Entity<crate::starred_models::StarredModels>>,
    address: Entity<InputState>,
    code: Entity<InputState>,
    handoff_request: Entity<TextareaState>,
    handoff: Option<HandoffForm>,
    worker_form: Option<worker_launch::WorkerForm>,
    /// The open read-only destination review and the one request that owns it.
    pub(crate) move_destinations: move_destinations::Review,
    move_control: Option<move_controls::MoveControlState>,
    pub(crate) move_review_task: Option<Task<()>>,
    worker_links: Option<Entity<crate::worker_links::WorkerLinks>>,
    #[cfg(target_os = "android")]
    composer: Entity<TextareaState>,
    /// The debounced file search for the token under the caret. Dropping it
    /// cancels a reply that belongs to an older draft.
    mention_task: Option<Task<()>>,
    #[cfg(target_os = "android")]
    android_mention_query: Option<(Option<String>, String)>,
    /// The keyboard was still composing a word when the draft was last kept.
    #[cfg(target_os = "android")]
    android_composing: bool,
    provider_keys: Option<Entity<ProviderKeys>>,
    web_search: Option<Entity<crate::web_search::screen::WebSearch>>,
    web_search_enabled: Option<bool>,
    host_push: host_push::HostPush,
    advanced_configuration: Option<Entity<crate::advanced_configuration::AdvancedConfiguration>>,
    key_transfer: KeyTransferState,
    /// Bumped for every paired connection, so a reply for an earlier client
    /// cannot be mistaken for one from the client now on screen.
    pairing_epoch: u64,
    /// Active history brokers keyed by local pairing reference. Kept alive
    /// across host switches for hosts with outstanding handoff receipts.
    handoff_brokers: HashMap<String, remote::HandoffBroker>,
    _handoff_brokers_sync: Option<Task<()>>,
    remote_handoff: Option<PendingRemoteHandoff>,
    remote_handoff_generation: u64,
    move_offer: Option<(MoveSource, Option<remote::MovePairing>)>,
    move_offer_generation: u64,
    move_offer_task: Option<Task<()>>,
    /// A moved conversation opens without selecting a new startup host.
    temporary_host: bool,
    #[cfg(target_os = "ios")]
    composer_owner: ComposerOwner,
    #[cfg(target_os = "ios")]
    composer_epoch: u64,
    #[cfg(target_os = "ios")]
    composer_revision: u64,
    /// The exact draft UIKit last reported a selection in, with the collapsed
    /// caret as a UTF-8 byte offset. The caret is used only while it still
    /// belongs to the draft the editor shows.
    #[cfg(target_os = "ios")]
    composer_caret: Option<(String, usize)>,
    #[cfg(target_os = "ios")]
    probe_text: String,
    /// Wakes when UIKit reports a new phone appearance.
    #[cfg(target_os = "ios")]
    _appearance_events: Task<()>,
    /// Wakes when UIKit recognizes a left-edge swipe-back gesture.
    #[cfg(target_os = "ios")]
    _edge_back_events: Task<()>,
    /// Wakes when Android hands its system Back to the app.
    #[cfg(target_os = "android")]
    _system_back_events: Task<()>,
    #[cfg(target_os = "ios")]
    _composer_events: Task<()>,
    image_picker: attachment_picker::Picker,
    _image_picker_events: Task<()>,
    question_fields: Option<(ReviewedAsk, Vec<Entity<InputState>>)>,
    /// What `question_fields` answers, to know the same ask after a reconnect.
    question_asked: Option<Asked>,
    question_subscriptions: Vec<Subscription>,
    secret_field: Option<SecretFieldState>,
    dismissed_secret_ask: Option<RequestId>,
    session_actions: session_actions::SessionActions,
    access_picker: access_picker::AccessPicker,
    file_preview: crate::file_preview::FilePreviewState<Entity<std::sync::Arc<gpui::RenderImage>>>,
    file_preview_task: Option<Task<()>>,
    preview_access: preview_access::Access,
    dismissed_cache_compaction: std::collections::HashMap<String, i64>,
    _subscriptions: Vec<Subscription>,
    account: Account,
    terminal: Option<TerminalAccess>,
    login: Option<SubscriptionLogin>,
    status: Option<Task<()>>,
    pub(crate) client: Option<PairedClient>,
    draft_storage: Option<DraftWriter>,
    draft_save: Option<Task<()>>,
    draft_epoch: u64,
    pub(crate) devices: devices::Devices,
    /// This phone's local reference for the host `client` belongs to. It keys
    /// drafts and is what the host list switches by, so two hosts on the same
    /// origin still keep separate local state.
    pairing: Option<String>,
    /// Saved hosts read from this phone's storage, never from a host.
    hosts: Vec<PairedHost>,
    fleet: fleet::Fleet,
    /// Home's All hosts scope and the other hosts' session lists it follows.
    overview: all_hosts::Overview,
    /// Where the pair screen came from, so adding a host can be abandoned
    /// without losing the host list.
    pair_back: Option<Screen>,
    /// Why the last Paste or Pair tap sent nothing.
    pair_hint: Option<PairHint>,
    /// Where the Paired hosts screen returns. It is Settings when the host was
    /// changed from Settings, Projects otherwise.
    hosts_back: Screen,
    /// The Hosts tab's read of the saved list. It has its own slot, so
    /// reading a list never disables what is already on screen.
    hosts_refresh: Option<Task<()>>,
    /// The saved pairing is still being read after launch: which screen comes
    /// first is not known yet.
    booting: bool,
    catalog_back: Screen,
    worker_links_back: Screen,
    provider_keys_back: Screen,
    /// True while a host switch or pairing request has already been sent and
    /// its reply is pending. The header Back is held for that wait so the
    /// screen the reply belongs to cannot be left underneath it.
    navigation_locked: bool,
    pub(crate) origin: String,
    pub(crate) host_connection: host_connection::Connection,
    pub(crate) updates: updates::Updates,
    protocol_update: crate::protocol_update::Recovery,
    pub(crate) running: running::Running,
    project_memory: ProjectMemoryState,
    routines: routines::Routines,
    pub(crate) directory: Directory,
    projects_refresh: ProjectsRefresh,
    /// Defined projects: the open project, its forms and Home's recent threads.
    projects_ui: projects_view::ProjectsUi,
    /// The route of the last session this phone opened, which "New thread" uses.
    last_route: Option<Route>,
    /// A scratch folder "New thread" made: once its subscription opens, the
    /// phone goes straight to a new conversation instead of the session list.
    start_thread_in: Option<PathBuf>,
    /// The report waiting for a route when New thread needs a choice.
    error_report_route: Option<ox_desk_core::error_report::ErrorReport>,
    /// What the Routes screen is choosing a route for.
    route_pick: RoutePick,
    /// The screen the Routes picker was opened from, so Back returns there.
    route_back: Option<Screen>,
    /// A draft moving to another route, applied once the new route's
    /// conversation opens (`new_thread_route::draft_plan`).
    carry_draft: Option<crate::new_thread_route::DraftMove>,
    folders: Option<Folders>,
    show_hidden_folders: bool,
    new_folder: Option<(Entity<InputState>, Subscription)>,
    pub(crate) details: host_details::Details,
    /// The exact conversation the Usage screen was opened for. The screen
    /// reads the live store; this identity keeps a selection change, route
    /// change or unpair from showing another conversation's numbers.
    usage_open: Option<usage::Binding>,
    session_details_open: Option<crate::session_usage::Binding>,
    model_open: Option<model_picker::Binding>,
    model_search: Entity<InputState>,
    route_picker: route_selector::RoutePickerWidget,
    favorite_models: Vec<String>,
    favorites_task: Option<Task<()>>,
    /// Inline confirmation state for Settings rows. The rows themselves stay in
    /// `settings_screen`, so nothing else has to know about it.
    pub(super) settings_ui: SettingsUi,
    browsing_unavailable: bool,
    project: Option<PathBuf>,
    pub(crate) scope: Option<Scope>,
    session: Option<Session>,
    /// The conversation whose linked-worker list is open. The list itself is
    /// always read from the live store; this only remembers which thread the
    /// user opened it for so an authority change can close it.
    linked_workers_owner: Option<crate::session_usage::Binding>,
    linked_worker_request: Option<uuid::Uuid>,
    drafts: HashMap<DraftKey, ReplicaDrafts>,
    /// File patches the person opened, by transcript turn, item and file index.
    /// The map holds only display counts; the patch text stays in the transcript.
    file_patch: Option<((String, String, usize), usize)>,
    open_command: Option<ItemKey>,
    /// How many steps of the open command's output are shown, from its end.
    output_steps: usize,
    /// The continued thread's first message whose carried context is unfolded.
    open_context: Option<ItemKey>,
    /// Threads whose messages to other sessions are unfolded.
    open_sent: BTreeSet<String>,
    /// Transcript rows there were when the reader was last at the end.
    seen_rows: Cell<usize>,
    tool_page: Option<ItemKey>,
    /// The turn-level review the person opened, bound to the exact host,
    /// scope, thread and turn it was opened for.
    turn_review: Option<turn_review::State>,
    review_note_field: Option<projects_view::Field>,
    review_note_field_key: Option<turn_review::ReviewNoteKey>,
    review_note_drafts: turn_review::NoteDrafts,
    host_terminal: Option<Entity<Terminal>>,
    inline_terminals: HashMap<interactive_terminal::InlineTerminalKey, Entity<Terminal>>,
    visible_inline_terminal: Option<interactive_terminal::InlineTerminalKey>,
    composer_over_inline_terminal: Option<interactive_terminal::InlineTerminalKey>,
    host_terminal_back: Screen,
    device_protection_request: Option<Task<()>>,
    creating: bool,
    sessions_list: scroll_rows::ScrollRows<Option<String>>,
    sessions_other_workers_open: bool,
    sessions_signature: Option<session_tree::StoreTreeSignature>,
    sessions_fold: FoldState,
    sessions_rows: Vec<TreeRow<ThreadRow>>,
    sessions_counts: TreeCounts,
    list: ListState,
    list_owner: Option<String>,
    list_len: usize,
    list_prepended: usize,
    /// The earlier page this thread asked for, and whether the reader is near
    /// the top where its progress shows.
    older_pages: ox_desk_core::transcript::older::OlderPages,
    older_near_top: bool,
    markdown_cache: RefCell<MarkdownCache<Entity<TextViewState>>>,
    find_input: Entity<InputState>,
    find_owner: Option<crate::session_usage::Binding>,
    find_limit: usize,
    find_list: scroll_rows::ScrollRows<ItemKey>,
    find_results: Option<(Vec<(ItemKey, String)>, bool)>,
    /// A Find match the person jumped to, with every match so the stepper can
    /// move without reopening the Find screen.
    find_jump: Option<FindJump>,

    busy: bool,
    error: Option<String>,
    /// Set only when stored pairing data cannot be decoded. A temporary
    /// access failure leaves this false, so the reset action is not offered.
    unreadable_storage: bool,
    /// The active pairing whose saved credential decoded but is damaged.
    /// Holds the opaque local identity for the locked revalidation; never
    /// displayed.
    damaged_pairing: Option<remote::DamagedPairing>,
    pub(crate) notice: Option<String>,
    /// Connection error text already dismissed on this screen; resets on reconnect.
    dismissed_connection_error: Option<String>,
    /// Whether the sign-in banner was dismissed; resets on reconnect.
    dismissed_sign_in: bool,
    /// A pairing invitation or pasted session link could not open a conversation.
    /// Kept separate from a host error because the host and its pairing are fine.
    open_note: Option<String>,
    /// A new pairing's conversation target, consumed after the directory read.
    invitation_pending: crate::pairing_open::Pending,
    invitation_opening: bool,
    request: Option<Task<()>>,
    events: Option<Task<()>>,
    recovery: Recovery,
    ask_arrival: AskArrival,
    #[cfg(target_os = "ios")]
    delivered_alerts: delivered_alerts::DeliveredAlerts,
    /// Wakes the view when the next attempt to reach the host is due.
    recovery_timer: Option<Task<()>>,
    /// When the open session last heard from its host, in Unix milliseconds.
    host_seen: Option<i64>,
    #[cfg(all(target_os = "ios", feature = "live-activity"))]
    preview: Option<crate::live_activity::Preview<PreviewKey>>,
    #[cfg(all(target_os = "ios", feature = "live-activity"))]
    preview_refresh: Option<Task<()>>,
    #[cfg(all(target_os = "ios", feature = "live-activity"))]
    remote_activity: Option<crate::live_activity::remote::Registration>,
    qr_scanning: bool,
    _qr_events: Task<()>,
    /// The screen itself takes focus when a tap lands outside every field, which
    /// blurs the field and so hides the keyboard. See `crate::keyboard_dismiss`.
    root_focus: gpui::FocusHandle,
    /// Software-keyboard height in physical pixels; zero while it is hidden.
    /// Only the Android host needs this: an edge-to-edge window no longer
    /// resizes for the keyboard. See `crate::android_ime`.
    #[cfg(target_os = "android")]
    keyboard_px: i32,
    /// How the screen in front arrived, and how many arrived before it.
    arrival: (Motion, u64),
    /// Hosts scrolls through this, so tapping its tab again can return to the
    /// top. Each visit starts with a new one. Settings keeps its own place.
    tab_scroll: ScrollHandle,
    #[cfg(target_os = "android")]
    composer_lines: (usize, usize),
    #[cfg(target_os = "android")]
    _keyboard_events: Option<Task<()>>,
    #[cfg(target_os = "android")]
    no_saved_pairing: bool,
    #[cfg(target_os = "android")]
    native_pairing_entry: i64,
    #[cfg(target_os = "android")]
    _native_pairing_events: Task<()>,
    #[cfg(target_os = "android")]
    native_transcript_entry: Option<native_transcript::Entry>,
    #[cfg(target_os = "android")]
    _native_transcript_events: Task<()>,
    #[cfg(target_os = "ios")]
    notifications: notifications::Notifications,
    #[cfg(target_os = "ios")]
    _notification_events: Task<()>,
    #[cfg(any(target_os = "ios", all(target_os = "android", feature = "android-fcm")))]
    tap: Taps<TappedAlert>,
    #[cfg(any(target_os = "ios", all(target_os = "android", feature = "android-fcm")))]
    opened_ask: Option<tap::OpenedAsk>,
    #[cfg(any(target_os = "ios", all(target_os = "android", feature = "android-fcm")))]
    tap_task: Option<Task<()>>,
    /// The last alert tapped, for "Try again".
    #[cfg(any(target_os = "ios", all(target_os = "android", feature = "android-fcm")))]
    tap_again: Option<tap::Again>,
    #[cfg(any(target_os = "ios", all(target_os = "android", feature = "android-fcm")))]
    recovering_tap_startup: bool,
    #[cfg(any(target_os = "ios", all(target_os = "android", feature = "android-fcm")))]
    opening_cross_host_tap: bool,
    #[cfg(all(target_os = "android", feature = "android-fcm"))]
    android_tap_booting: bool,
    #[cfg(all(target_os = "android", feature = "android-fcm"))]
    pending_android_tap: Option<crate::android_fcm::AlertTap>,
    #[cfg(all(target_os = "android", feature = "android-fcm"))]
    alerts: android_alerts::Alerts,
    #[cfg(all(target_os = "android", feature = "android-fcm"))]
    alert_installation_cleanup: crate::android_alerts::InstallationCleanup,
    #[cfg(all(target_os = "android", feature = "android-fcm"))]
    _alert_events: Task<()>,
    arcade_runner: Entity<Runner>,
    output_rate_expiry: Option<Task<()>>,
    lobby_ox: Entity<Runner>,
    /// The ox on an empty list, for petting.
    pet_ox: Entity<PetOx>,
    /// Lazily instantiated Pocket Cabinet (zero entities & zero timers when closed).
    cabinet: Option<Entity<PocketCabinet>>,
    cabinet_sub: Option<Subscription>,
    /// The run left unfinished when the cabinet closed (< 256 bytes, zero timers).
    stashed_cabinet: Option<Stash>,
    arcade_watch: TurnWatch,
    cabinet_seed: u32,
    marquee_egg: MarqueeEasterEgg,
    marquee_shimmer_task: Option<Task<()>>,
    last_finale_haptic_seed: u64,
    /// The last turn and the one-shot finale for the open conversation.
    finale: scene::FinaleState,
    conversation_tools_open: bool,
    planner_sheet: Option<planner_sheet::MobilePlannerSheet>,
    portable_task_sheet: Option<portable_task_sheet::MobilePortableTaskSheet>,
    mission_folds: crate::mission_control_model::MissionFoldState,
    pending_turn_review: Option<crate::mission_control_model::PendingTurnReview>,
    remote_plan_action: Option<crate::mission_control_model::MobileRemoteDraftAction>,
    conversation_worker_count: Cell<Option<(u64, WorkerCounts)>>,
    worker_history: bool,
    /// How far into its changes the person has paged, for one approval.
    ask_page: Option<(RequestId, usize)>,
    gallery_scene: Option<arcade::gallery::GalleryScene>,
}

#[path = "signin.rs"]
mod signin;
use signin::{Account, SubscriptionLogin, TerminalAccess};

impl Mobile {
    pub(crate) fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let appearance = preferences::load_appearance();
        let text_size = preferences::load_text_size();
        let reduce_motion = preferences::load_reduce_motion();
        let confirm_host_removal = preferences::load_confirm_host_removal();
        let phone_motion_allowed = arcade::phone_motion_allowed();
        let enter_key = preferences::load_enter_key();
        #[cfg(target_os = "android")]
        let text_scale_events = {
            let changes = crate::android_text_scale::watch();
            cx.spawn_in(window, async move |app, cx| {
                while changes.recv_async().await.is_ok() {
                    if app
                        .update_in(cx, |app, _, cx| app.sync_android_text_size(cx))
                        .is_err()
                    {
                        break;
                    }
                }
            })
        };
        #[cfg(target_os = "android")]
        let address_placeholder = "Host address or link";
        #[cfg(not(target_os = "android"))]
        let address_placeholder = "Host address or invitation link";
        let address = cx.new(|cx| InputState::new(window, cx).placeholder(address_placeholder));
        let code = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Pairing code")
                .masked(true)
        });
        let handoff_request = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(3, 8)
                .placeholder("Request for the new session")
        });
        #[cfg(target_os = "ios")]
        let composer_task = {
            let events = ios_composer::events();
            cx.spawn_in(window, async move |this, cx| {
                while let Ok(event) = events.recv_async().await {
                    if this
                        .update_in(cx, |app, window, cx| app.composer_event(event, window, cx))
                        .is_err()
                    {
                        break;
                    }
                }
            })
        };
        let image_picker_events = {
            let events = attachment_picker::events();
            cx.spawn_in(window, async move |this, cx| {
                while let Ok(event) = events.recv_async().await {
                    if this
                        .update_in(cx, |app, _, cx| app.finish_image_pick(event, cx))
                        .is_err()
                    {
                        break;
                    }
                }
            })
        };
        #[cfg(target_os = "android")]
        let composer = cx.new(|cx| {
            TextareaState::new(window, cx)
                .submit_on_enter(enter_key == EnterKey::Send)
                .input_action(gpui::TextInputAction::Enter)
                .auto_grow(1, 5)
                .placeholder("Message")
        });
        let details = host_details::Details::new(window, cx);
        let host_push = host_push::HostPush::new(window, cx);
        let route_picker = route_selector::RoutePickerWidget::new(window, cx);
        let model_search = cx.new(|cx| InputState::new(window, cx).placeholder("Search models…"));
        let find_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Search loaded messages"));
        let mut subscriptions = vec![
            cx.subscribe_in(&model_search, window, |_, _, event, window, cx| {
                keyboard(event, window, cx);
                if matches!(event, InputEvent::Change) {
                    cx.notify();
                }
            }),
            cx.subscribe_in(&find_input, window, |app, _, event, window, cx| {
                keyboard(event, window, cx);
                if matches!(event, InputEvent::Change) {
                    app.find_limit = crate::transcript_find::RESULTS_PER_PAGE;
                    app.find_results = None;
                    app.find_list.scroll_to_start();
                    cx.notify();
                }
            }),
            cx.subscribe_in(&address, window, |_, _, event, window, cx| {
                keyboard_for(KeyboardType::URL, event, window, cx)
            }),
            cx.subscribe_in(&code, window, |_, _, event, window, cx| {
                keyboard(event, window, cx)
            }),
            cx.subscribe_in(&handoff_request, window, |_, _, event, window, cx| {
                keyboard(event, window, cx);
                // The Start button follows whether a request has been typed.
                if matches!(event, InputEvent::Change) {
                    cx.notify();
                }
            }),
            #[cfg(target_os = "android")]
            cx.subscribe_in(&composer, window, |this, input, event, window, cx| {
                keyboard(event, window, cx);
                if matches!(event, InputEvent::Change) {
                    let owner = this.owner().map(str::to_owned);
                    let value = input.read(cx).value().to_string();
                    if let Some(store) = this.store_mut()
                        && store.draft(owner.as_deref()) != value
                    {
                        store.edit(owner.as_deref(), value);
                        this.schedule_draft_save(window, cx);
                        cx.notify();
                    }
                }
                if matches!(
                    event,
                    InputEvent::PressEnter {
                        secondary: false,
                        shift: false
                    }
                ) && this.enter_key == EnterKey::Send
                    && this.screen == Screen::Conversation
                    && !this
                        .native_transcript_entry
                        .as_ref()
                        .is_some_and(|entry| entry.is_open())
                    && this.can_submit()
                    && native_transcript::has_draft_input(
                        &input.read(cx).value(),
                        this.store()
                            .map_or(0, |store| store.draft_images(this.owner()).len()),
                    )
                    && input.update(cx, |state, cx| {
                        state.marked_text_range(window, cx).is_none()
                    })
                {
                    this.submit(window, cx);
                }
            }),
            #[cfg(target_os = "android")]
            cx.observe_in(&composer, window, |this, input, window, cx| {
                this.keep_composing_text(&input, window, cx);
                this.observe_android_mention(&input, cx);
            }),
        ];
        subscriptions.extend(details.subscriptions(window, cx));
        let list = ListState::new(0, ListAlignment::Bottom, px(350.));
        list.set_follow_mode(gpui::FollowMode::Tail);
        Self::watch_older_history(&list, cx);
        let qr_events = {
            let events = qr::events();
            cx.spawn_in(window, async move |this, cx| {
                while let Ok(event) = events.recv_async().await {
                    if this
                        .update_in(cx, |app, window, cx| app.scanned(event, window, cx))
                        .is_err()
                    {
                        break;
                    }
                }
            })
        };
        let catalog = catalog::Catalog::new(window, cx);
        #[cfg(target_os = "ios")]
        let notification_events = {
            let wakeups = crate::push::event_wakeups();
            cx.spawn_in(window, async move |this, cx| {
                while wakeups.recv_async().await.is_ok() {
                    if this
                        .update_in(cx, |app, window, cx| app.alert_events(window, cx))
                        .is_err()
                    {
                        break;
                    }
                }
            })
        };
        // UIKit reports a phone appearance change that happens while OX Mobile
        // is on screen through the trait handler, which has no GPUI integration
        // of its own. The pinned platform never calls its appearance callback.
        #[cfg(target_os = "ios")]
        let appearance_events = {
            let changes = ios_appearance::watch();
            cx.spawn_in(window, async move |this, cx| {
                while changes.recv_async().await.is_ok() {
                    if this
                        .update_in(cx, |app, _, cx| app.sync_platform_appearance(cx))
                        .is_err()
                    {
                        break;
                    }
                }
            })
        };
        #[cfg(target_os = "ios")]
        let edge_back_events = {
            let swipes = arcade::haptics::ios_edge_back::watch();
            cx.spawn_in(window, async move |this, cx| {
                while swipes.recv_async().await.is_ok() {
                    if this
                        .update_in(cx, |app, window, cx| app.handle_edge_back(window, cx))
                        .is_err()
                    {
                        break;
                    }
                }
            })
        };
        #[cfg(target_os = "android")]
        let system_back_events = {
            let presses = crate::android_back::watch();
            cx.spawn_in(window, async move |this, cx| {
                while presses.recv_async().await.is_ok() {
                    if this
                        .update_in(cx, |app, window, cx| app.system_back(window, cx))
                        .is_err()
                    {
                        break;
                    }
                }
            })
        };
        #[cfg(all(target_os = "android", feature = "android-fcm"))]
        let alert_events = {
            let events = crate::android_fcm::events();
            cx.spawn_in(window, async move |this, cx| {
                while let Ok(events) = events.recv_events().await {
                    if this
                        .update_in(cx, |app, window, cx| {
                            if !events.controls.is_empty() {
                                app.android_alert_events(events.controls, window, cx);
                            }
                            if let Some(tap) = events.tap {
                                if app.android_tap_booting {
                                    app.pending_android_tap = Some(tap);
                                } else {
                                    app.follow_android_tap(tap, window, cx);
                                }
                            }
                        })
                        .is_err()
                    {
                        break;
                    }
                }
            })
        };
        #[cfg(target_os = "android")]
        let native_pairing_events = {
            let openings = crate::native_pairing::openings();
            cx.spawn_in(window, async move |this, cx| {
                while let Ok(ticket) = openings.recv_async().await {
                    if this
                        .update_in(cx, |app, window, cx| {
                            app.open_native_pairing(ticket, window, cx);
                        })
                        .is_err()
                    {
                        break;
                    }
                }
            })
        };
        #[cfg(target_os = "android")]
        let native_transcript_events = {
            let wake = native_transcript::events();
            cx.spawn_in(window, async move |this, cx| {
                while wake.recv_async().await.is_ok() {
                    if this
                        .update_in(cx, |app, window, cx| {
                            while let Some(event) = native_transcript::next_event() {
                                app.native_transcript_event(event, window, cx);
                            }
                        })
                        .is_err()
                    {
                        break;
                    }
                }
            })
        };
        let mut app = Self {
            screen: Screen::Pair,
            #[cfg(all(target_os = "ios", target_abi = "sim"))]
            settings_test: false,
            settings_scroll: gpui::ScrollHandle::new(),
            #[cfg(all(target_os = "ios", target_abi = "sim"))]
            stack_stress: false,
            appearance,
            appearance_back: Screen::Pair,
            text_size,
            text_size_back: Screen::Pair,
            #[cfg(target_os = "android")]
            _text_scale_events: text_scale_events,
            reduce_motion,
            confirm_host_removal,
            phone_motion_allowed,
            queue_next: preferences::queue_next(),
            allow_shared_checkout_rewind: preferences::allow_shared_checkout_rewind(),
            enter_key,
            enter_key_back: Screen::Pair,
            conversation_back: Screen::Sessions,
            before_test: Screen::Pair,
            probe: None,
            catalog,
            providers: None,
            starred_models: None,
            address,
            code,
            handoff_request,
            handoff: None,
            worker_form: None,
            move_destinations: move_destinations::Review::default(),
            move_control: None,
            move_review_task: None,
            worker_links: None,
            #[cfg(target_os = "android")]
            composer,
            mention_task: None,
            #[cfg(target_os = "android")]
            android_mention_query: None,
            #[cfg(target_os = "android")]
            android_composing: false,
            provider_keys: None,
            web_search: None,
            web_search_enabled: None,
            host_push,
            advanced_configuration: None,
            key_transfer: KeyTransferState::default(),
            pairing_epoch: 0,
            handoff_brokers: HashMap::new(),
            _handoff_brokers_sync: None,
            remote_handoff: None,
            remote_handoff_generation: 0,
            move_offer: None,
            move_offer_generation: 0,
            move_offer_task: None,
            temporary_host: false,
            #[cfg(target_os = "ios")]
            composer_owner: ComposerOwner::Hidden,
            #[cfg(target_os = "ios")]
            composer_epoch: 0,
            #[cfg(target_os = "ios")]
            composer_revision: 0,
            #[cfg(target_os = "ios")]
            composer_caret: None,
            #[cfg(target_os = "ios")]
            probe_text: String::new(),
            #[cfg(target_os = "ios")]
            _appearance_events: appearance_events,
            #[cfg(target_os = "ios")]
            _edge_back_events: edge_back_events,
            #[cfg(target_os = "android")]
            _system_back_events: system_back_events,
            #[cfg(target_os = "ios")]
            _composer_events: composer_task,
            image_picker: attachment_picker::Picker::default(),
            _image_picker_events: image_picker_events,
            question_fields: None,
            question_asked: None,
            question_subscriptions: Vec::new(),
            secret_field: None,
            dismissed_secret_ask: None,
            session_actions: session_actions::SessionActions::default(),
            access_picker: access_picker::AccessPicker::default(),
            file_preview: crate::file_preview::FilePreviewState::default(),
            file_preview_task: None,
            preview_access: preview_access::Access::default(),
            dismissed_cache_compaction: std::collections::HashMap::new(),
            _subscriptions: subscriptions,
            account: Account::default(),
            terminal: None,
            login: None,
            status: None,
            client: None,
            draft_storage: None,
            draft_save: None,
            draft_epoch: 0,
            devices: devices::Devices::default(),
            pairing: None,
            hosts: Vec::new(),
            fleet: fleet::Fleet::default(),
            overview: all_hosts::Overview::default(),
            pair_back: None,
            pair_hint: None,
            hosts_back: Screen::Projects,
            hosts_refresh: None,
            booting: false,
            catalog_back: Screen::Projects,
            worker_links_back: Screen::Settings,
            provider_keys_back: Screen::Settings,
            navigation_locked: false,
            origin: String::new(),
            host_connection: host_connection::Connection::default(),
            updates: updates::Updates::default(),
            protocol_update: Default::default(),
            running: running::Running::default(),
            project_memory: ProjectMemoryState::default(),
            routines: routines::Routines::default(),
            directory: Directory::default(),
            projects_refresh: ProjectsRefresh::default(),
            projects_ui: projects_view::ProjectsUi::default(),
            last_route: None,
            start_thread_in: None,
            error_report_route: None,
            route_pick: RoutePick::Folder,
            route_back: None,
            carry_draft: None,
            folders: None,
            show_hidden_folders: false,
            new_folder: None,
            details,
            usage_open: None,
            session_details_open: None,
            model_open: None,
            model_search,
            route_picker,
            favorite_models: Vec::new(),
            favorites_task: None,
            settings_ui: SettingsUi::default(),
            browsing_unavailable: false,
            project: None,
            scope: None,
            session: None,
            linked_workers_owner: None,
            linked_worker_request: None,
            drafts: HashMap::new(),
            file_patch: None,
            open_command: None,
            output_steps: 1,
            open_context: None,
            open_sent: BTreeSet::new(),
            seen_rows: Cell::new(0),
            tool_page: None,
            turn_review: None,
            review_note_field: None,
            review_sheet: Default::default(),
            review_note_field_key: None,
            review_note_drafts: turn_review::NoteDrafts::default(),
            host_terminal: None,
            inline_terminals: HashMap::new(),
            visible_inline_terminal: None,
            composer_over_inline_terminal: None,
            host_terminal_back: Screen::Sessions,
            device_protection_request: None,
            creating: false,
            sessions_list: scroll_rows::ScrollRows::new(None),
            sessions_other_workers_open: false,
            sessions_signature: None,
            sessions_fold: FoldState::default(),
            sessions_rows: Vec::new(),
            sessions_counts: TreeCounts::default(),
            list,
            list_owner: None,
            list_len: 0,
            list_prepended: 0,
            older_pages: Default::default(),
            older_near_top: false,
            markdown_cache: RefCell::new(MarkdownCache::default()),
            find_input,
            find_owner: None,
            find_limit: crate::transcript_find::RESULTS_PER_PAGE,
            find_list: scroll_rows::ScrollRows::new(None),
            find_results: None,
            find_jump: None,
            busy: false,
            error: None,
            unreadable_storage: false,
            damaged_pairing: None,
            notice: None,
            dismissed_connection_error: None,
            dismissed_sign_in: false,
            open_note: None,
            invitation_pending: Default::default(),
            invitation_opening: false,
            request: None,
            events: None,
            recovery: Recovery::default(),
            ask_arrival: AskArrival::default(),
            #[cfg(target_os = "ios")]
            delivered_alerts: delivered_alerts::DeliveredAlerts::default(),
            recovery_timer: None,
            host_seen: None,
            #[cfg(all(target_os = "ios", feature = "live-activity"))]
            preview: None,
            #[cfg(all(target_os = "ios", feature = "live-activity"))]
            preview_refresh: None,
            #[cfg(all(target_os = "ios", feature = "live-activity"))]
            remote_activity: None,
            qr_scanning: false,
            _qr_events: qr_events,
            root_focus: cx.focus_handle(),
            #[cfg(target_os = "android")]
            keyboard_px: 0,
            arrival: (Motion::None, 0),
            tab_scroll: ScrollHandle::new(),
            #[cfg(target_os = "android")]
            composer_lines: (1, 5),
            #[cfg(target_os = "android")]
            _keyboard_events: None,
            #[cfg(target_os = "android")]
            no_saved_pairing: false,
            #[cfg(target_os = "android")]
            native_pairing_entry: 0,
            #[cfg(target_os = "android")]
            _native_pairing_events: native_pairing_events,
            #[cfg(target_os = "android")]
            native_transcript_entry: None,
            #[cfg(target_os = "android")]
            _native_transcript_events: native_transcript_events,
            #[cfg(target_os = "ios")]
            notifications: notifications::Notifications::default(),
            #[cfg(target_os = "ios")]
            _notification_events: notification_events,
            #[cfg(any(target_os = "ios", all(target_os = "android", feature = "android-fcm")))]
            tap: Taps::new(),
            #[cfg(any(target_os = "ios", all(target_os = "android", feature = "android-fcm")))]
            opened_ask: None,
            #[cfg(any(target_os = "ios", all(target_os = "android", feature = "android-fcm")))]
            tap_task: None,
            #[cfg(any(target_os = "ios", all(target_os = "android", feature = "android-fcm")))]
            tap_again: None,
            #[cfg(any(target_os = "ios", all(target_os = "android", feature = "android-fcm")))]
            recovering_tap_startup: false,
            #[cfg(any(target_os = "ios", all(target_os = "android", feature = "android-fcm")))]
            opening_cross_host_tap: false,
            #[cfg(all(target_os = "android", feature = "android-fcm"))]
            android_tap_booting: true,
            #[cfg(all(target_os = "android", feature = "android-fcm"))]
            pending_android_tap: None,
            #[cfg(all(target_os = "android", feature = "android-fcm"))]
            alerts: android_alerts::Alerts::default(),
            #[cfg(all(target_os = "android", feature = "android-fcm"))]
            alert_installation_cleanup: crate::android_alerts::InstallationCleanup::default(),
            #[cfg(all(target_os = "android", feature = "android-fcm"))]
            _alert_events: alert_events,
            arcade_runner: cx.new(|_| Runner::new(Scene::Loading, 0)),
            output_rate_expiry: None,
            lobby_ox: cx.new(|_| Runner::lobby()),
            pet_ox: cx.new(|_| PetOx::default()),
            cabinet: None,
            cabinet_sub: None,
            stashed_cabinet: None,
            arcade_watch: TurnWatch::default(),
            cabinet_seed: 1,
            marquee_egg: MarqueeEasterEgg::default(),
            marquee_shimmer_task: None,
            last_finale_haptic_seed: 0,
            finale: scene::FinaleState::default(),
            conversation_tools_open: false,
            planner_sheet: None,
            portable_task_sheet: None,
            mission_folds: crate::mission_control_model::MissionFoldState::default(),
            pending_turn_review: None,
            remote_plan_action: None,
            conversation_worker_count: Cell::new(None),
            worker_history: false,
            ask_page: None,
            gallery_scene: None,
        };
        KEYBOARD_ROOT_FOCUS.with(|root| *root.borrow_mut() = Some(app.root_focus.clone()));
        #[cfg(target_os = "android")]
        {
            // The keyboard inset arrives from the window-insets callback, which
            // has no GPUI integration of its own.
            let (bottom, changes) = crate::android_ime::watch();
            app.keyboard_px = bottom;
            app._keyboard_events = Some(cx.spawn_in(window, async move |this, cx| {
                while let Ok(bottom) = changes.recv_async().await {
                    if this
                        .update_in(cx, |app, _, cx| {
                            app.keyboard_px = bottom;
                            if let Some(providers) = &app.providers {
                                providers.update(cx, |_, cx| cx.notify());
                            }
                            if let Some(terminal) = &app.host_terminal {
                                terminal.update(cx, |_, cx| cx.notify());
                            }
                            if let Some(key) = &app.visible_inline_terminal
                                && let Some(terminal) = app.inline_terminals.get(key)
                            {
                                terminal.update(cx, |_, cx| cx.notify());
                            }
                            cx.notify();
                        })
                        .is_err()
                    {
                        break;
                    }
                }
            }));
            crate::android_ime::install();
        }
        // Paint the stored appearance before the first frame, so a dark-mode
        // phone never shows a light frame at launch.
        app.apply_appearance(cx);
        // Android reports a night-mode change as a window appearance change.
        // The pinned iOS platform registers that callback but never calls it,
        // so iOS arrives two other ways: the trait handler in App.m while the
        // app is on screen, and this activation hook for a change made while
        // OX Mobile was in the background.
        let appearance_changed =
            cx.observe_window_appearance(window, |app, _, cx| app.sync_platform_appearance(cx));
        let scene_activated = cx.observe_window_activation(window, |app, window, cx| {
            app.watch_guide(window, cx);
            if window.is_window_active() {
                #[cfg(target_os = "android")]
                {
                    app.sync_android_text_size(cx);
                    if let Some(entry) = &app.native_transcript_entry {
                        native_transcript::set_entry(entry.ticket);
                    }
                }
                app.phone_motion_allowed =
                    arcade::phone_motion_allowed().or(app.phone_motion_allowed);
                app.refresh_motion(cx);
                app.sync_platform_appearance(cx);
                // The phone may have changed network or slept in the
                // background. A connection that died there is found and
                // closed now, which starts the recovery below.
                ox_host_web::iroh_link::network_changed();
                remote::close_standby_links(None);
                for broker in app.handoff_brokers.values() {
                    broker.resume();
                }
                app.recovery.activated(Instant::now());
                if let Some(terminal) = app.shown_terminal() {
                    terminal.update(cx, |terminal, cx| terminal.activated(window, cx));
                }
                app.reconnect_login(window, cx);
                match app.screen {
                    Screen::Projects => {
                        app.watch_home_routines(window, cx);
                        app.sync_overview(window, cx);
                    }
                    Screen::Hosts => app.watch_fleet(window, cx),
                    _ => {}
                }
                // A link closed in the background is opened again by the next
                // frame; Home reads what it still lacks once it is back.
                app.catalog.activated();
                app.warm_session_link_if_picking(cx);
                #[cfg(all(target_os = "ios", feature = "live-activity"))]
                app.start_live_activity_refresh(window, cx, true);
                cx.notify();
            } else {
                app.fleet.pause_home();
                app.fleet.pause();
                app.pause_overview();
                for broker in app.handoff_brokers.values() {
                    broker.pause();
                }
                // A socket held in the background only waits to be cut off.
                remote::close_read_links(None);
                cx.notify();
                #[cfg(all(target_os = "ios", feature = "live-activity"))]
                {
                    app.preview_refresh = None;
                }
                app.flush_drafts_sync();
            }
        });
        app._subscriptions.push(appearance_changed);
        app._subscriptions.push(scene_activated);
        let arcade_finished = cx.subscribe(&app.arcade_runner, |app, _, _: &Finished, cx| {
            app.finale.clear();
            cx.notify();
        });
        let arcade_play = cx.subscribe_in(
            &app.arcade_runner,
            window,
            |app, _, event: &PlayRequested, window, cx| {
                app.open_pocket_cabinet(Some(event.game), window, cx);
            },
        );
        let lobby_play = cx.subscribe_in(
            &app.lobby_ox,
            window,
            |app, _, event: &PlayRequested, window, cx| {
                app.open_pocket_cabinet(Some(event.game), window, cx);
            },
        );
        app._subscriptions.push(arcade_finished);
        app._subscriptions.push(arcade_play);
        app._subscriptions.push(lobby_play);
        #[cfg(target_os = "ios")]
        if std::env::args_os().any(|arg| arg == "--input-test") {
            app.open_probe(window, cx);
            return app;
        }
        #[cfg(all(target_os = "ios", target_abi = "sim"))]
        if std::env::args_os().any(|arg| arg == "--settings-test") {
            app.screen = Screen::Projects;
            app.settings_test = true;
            return app;
        }
        #[cfg(all(target_os = "ios", target_abi = "sim"))]
        if stack_stress::requested() {
            // Projects needs no host, so the body draws straight away.
            app.screen = Screen::Projects;
            app.stack_stress = true;
            return app;
        }
        #[cfg(all(target_os = "ios", target_abi = "sim"))]
        if std::env::args_os().any(|arg| arg == "--approval-notice-test") {
            app.screen = Screen::Projects;
            // Exercise a fast offline result during a cold launch.
            let pairing = "simulator-pairing";
            let generation = app
                .tap
                .begin("simulator-approval", pairing, AlertKind::Approval);
            app.tap_looked_up(
                generation,
                pairing.to_owned(),
                None,
                Err(io::ErrorKind::ConnectionRefused.into()),
                window,
                cx,
            );
            return app;
        }
        #[cfg(target_os = "ios")]
        if let Some(config) = arcade::gallery::from_env() {
            app.appearance = if config.light {
                Appearance::Light
            } else {
                Appearance::Dark
            };
            if config.largest_text {
                app.text_size = TextSize::Largest;
            }
            app.apply_appearance(cx);
            app.gallery_scene = Some(config.scene);
            app.screen = Screen::ArcadeGallery;
            return app;
        }
        #[cfg(all(target_os = "ios", target_abi = "sim"))]
        if alignment_test::start(&mut app, window, cx) {
            return app;
        }
        #[cfg(all(target_os = "ios", target_abi = "sim"))]
        if std::env::args_os().any(|arg| arg == "--sessions-scroll-test") {
            app.run_session_scroll_test(window, cx);
            return app;
        }
        #[cfg(all(target_os = "ios", target_abi = "sim"))]
        if std::env::args_os().any(|arg| arg == "--transcript-reader-test") {
            app.open_transcript_reader_fixture();
            return app;
        }
        #[cfg(all(target_os = "ios", target_abi = "sim"))]
        if std::env::args_os().any(|arg| arg == "--find-navigation-test") {
            app.run_find_navigation_test(window, cx);
            return app;
        }
        #[cfg(all(target_os = "android", debug_assertions))]
        if crate::terminal_grid_smoke::launch_flag("ox-nested-back-test") {
            // check-android-relaunch.sh presses the system Back here.
            app.text_size_back = Screen::Pair;
            app.navigate(Screen::TextSize, window, cx);
            log::info!("OX Mobile opened a nested screen");
            return app;
        }
        let task = cx.background_spawn(async { remote::cached_client() });
        app.busy = true;
        app.booting = true;
        app.request = Some(cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |app, window, cx| {
                app.busy = false;
                app.booting = false;
                #[cfg(all(target_os = "android", feature = "android-fcm"))]
                {
                    app.android_tap_booting = false;
                }
                match result {
                    Ok(Some((pairing, origin, client, identity))) => {
                        app.connected(pairing, origin, client, identity, None, window, cx)
                    }
                    Ok(None) => {
                        app.show_tailscale_pairings(window, cx);
                        #[cfg(any(
                            target_os = "ios",
                            all(target_os = "android", feature = "android-fcm")
                        ))]
                        app.discard_taps();
                        #[cfg(target_os = "android")]
                        {
                            app.no_saved_pairing = true;
                            app.sync_native_pairing_entry();
                        }
                        cx.notify();
                    }
                    Err(error) => {
                        app.load_failed(error, cx);
                        #[cfg(any(
                            target_os = "ios",
                            all(target_os = "android", feature = "android-fcm")
                        ))]
                        {
                            app.recovering_tap_startup = true;
                        }
                        #[cfg(target_os = "ios")]
                        app.tapped(window, cx);
                        #[cfg(all(target_os = "android", feature = "android-fcm"))]
                        if let Some(tap) = app.pending_android_tap.take() {
                            app.follow_android_tap(tap, window, cx);
                        }
                    }
                }
            });
        }));
        app
    }

    pub(crate) fn store(&self) -> Option<&Store> {
        self.session.as_ref().map(|session| &session.store)
    }

    fn store_mut(&mut self) -> Option<&mut Store> {
        self.session.as_mut().map(|session| &mut session.store)
    }

    fn persist_drafts(&self) {
        let (Some(storage), Some(scope), Some(session)) =
            (&self.draft_storage, &self.scope, &self.session)
        else {
            return;
        };
        let drafts = session.store.unsent_drafts();
        let restored = session.store.applied_restores();
        let unconfirmed = session.store.unconfirmed_sends();
        storage.stash(scope, &session.store);
        storage.replace_scope(scope.clone(), drafts, restored, unconfirmed);
    }

    fn flush_drafts(&mut self) {
        self.draft_epoch = self.draft_epoch.wrapping_add(1);
        self.persist_drafts();
    }

    fn flush_drafts_sync(&mut self) {
        self.flush_drafts();
        if let Some(storage) = &self.draft_storage {
            storage.flush();
        }
    }

    fn schedule_draft_save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.draft_storage.is_none() {
            return;
        }
        self.draft_epoch = self.draft_epoch.wrapping_add(1);
        let epoch = self.draft_epoch;
        self.draft_save = Some(cx.spawn_in(window, async move |this, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(250))
                .await;
            let _ = this.update_in(cx, |app, _, _| {
                if app.draft_epoch == epoch {
                    app.persist_drafts();
                }
            });
        }));
    }

    fn restore_persisted_drafts(&self, scope: &Scope, store: &mut Store) {
        let Some(storage) = &self.draft_storage else {
            return;
        };
        let (drafts, restored, unconfirmed) = storage.restore(scope);
        storage.restore_stash(scope, store);
        for draft in drafts {
            if store.draft(draft.thread()).is_empty() {
                store.edit(draft.thread(), draft.text().to_owned());
            }
        }
        store.restore_unconfirmed_sends(unconfirmed);
        // Before the first host snapshot is drained, remember which host
        // restores this pairing already reviewed. Editing or clearing the text
        // keeps its marker, so the snapshot cannot put the same text back.
        store.seed_applied_restores(
            restored
                .into_iter()
                .map(|restore| (restore.thread().to_owned(), restore.message().to_owned())),
        );
    }

    /// Move this composer from the saved drafts to the saved sends before it
    /// is queued. If the process dies before the host answers, the next one
    /// shows the message as unconfirmed, unless the conversation holds it.
    /// Writes are best effort: the send still happens if the phone refuses one.
    fn persist_send(&self, owner: Option<&str>) {
        let (Some(storage), Some(scope), Some(session)) =
            (&self.draft_storage, &self.scope, &self.session)
        else {
            return;
        };
        let store = &session.store;
        let mut drafts = store.unsent_drafts();
        drafts.retain(|(thread, _)| thread.as_deref() != owner);
        let mut unconfirmed = store.unconfirmed_sends();
        // A message that came back unconfirmed is sent again as itself.
        unconfirmed
            .retain(|send| send.thread.as_deref() != owner || send.text != store.draft(owner));
        unconfirmed.extend(store.send_record(owner));
        storage.replace_scope(scope.clone(), drafts, store.applied_restores(), unconfirmed);
        storage.flush();
    }

    fn persist_outbox(&mut self, action: &Action) -> io::Result<()> {
        let (owner, queue) = match action {
            Action::QueuePrompt(id, p) => (Some(id.as_str()), Some(p.clone())),
            Action::Submit(id) => (id.as_deref(), None),
            _ => return Ok(()),
        };
        let (Some(storage), Some(scope), Some(session)) =
            (&self.draft_storage, &self.scope, &mut self.session)
        else {
            return Ok(());
        };
        let store = &mut session.store;
        let nonce = getrandom::u64().map_err(io::Error::other)?;
        let Some(entry) = store.prepare_outbox(owner, nonce, queue) else {
            return Ok(());
        };
        let mut sends = store.unconfirmed_sends();
        sends.retain(|s| {
            if s.thread != entry.thread {
                return true;
            }
            let prior = s
                .outbox
                .as_ref()
                .map(|o| o.prompt.id.as_str())
                .unwrap_or_default();
            match action {
                Action::QueuePrompt(_, p) => prior != p.id,
                _ => !prior.is_empty() || s.text != entry.text,
            }
        });
        let mut drafts = store.unsent_drafts();
        if !matches!(action,Action::QueuePrompt(_,p) if p.text!=store.draft(owner) || p.contexts!=store.contexts(owner) || p.attachments!=store.draft_images(owner))
        {
            drafts.retain(|(o, _)| o.as_deref() != owner);
        }
        sends.push(entry);
        storage.write_before_send(scope, drafts, store.applied_restores(), sends)
    }

    fn begin_new_draft(&mut self) {
        self.creating = true;
        if let Some(store) = self.store_mut() {
            store.reset_composer_layers();
        }
    }
    pub(crate) fn owner(&self) -> Option<&str> {
        if self.creating {
            None
        } else {
            self.store().and_then(Store::selected)
        }
    }

    #[cfg(target_os = "android")]
    fn native_transcript_binding(&self) -> Option<native_transcript::Binding<'_>> {
        if self.showing_review_sheet() {
            return None;
        }
        if self.screen != Screen::Conversation {
            return None;
        }
        let thread = self.owner()?;
        self.store()?.transcript(thread)?;
        Some(native_transcript::Binding {
            pairing_epoch: self.pairing_epoch,
            scope: self.scope.as_ref()?,
            thread,
        })
    }

    #[cfg(target_os = "android")]
    fn sync_native_transcript_entry(&mut self) {
        let binding = self.native_transcript_binding();
        if binding
            == self
                .native_transcript_entry
                .as_ref()
                .map(|entry| entry.binding())
        {
            return;
        }
        let next = binding.map(native_transcript::Entry::new);
        self.clear_native_transcript_entry();
        self.native_transcript_entry = next;
        if let Some(entry) = &self.native_transcript_entry {
            native_transcript::set_entry(entry.ticket);
        }
    }

    #[cfg(target_os = "android")]
    fn clear_native_transcript_entry(&mut self) {
        let Some(mut entry) = self.native_transcript_entry.take() else {
            return;
        };
        let current = self.native_transcript_binding() == Some(entry.binding())
            && self
                .store()
                .is_some_and(|store| !store.sending(self.owner()));
        let last_edit = native_transcript::discard(&mut entry);
        if current && let Some(text) = last_edit {
            self.write_native_transcript_draft(text);
            self.flush_drafts();
        }
        native_transcript::set_entry(0);
    }

    #[cfg(target_os = "android")]
    fn publish_native_transcript(&mut self) {
        let Some(entry) = self.native_transcript_entry.as_ref() else {
            return;
        };
        if !entry.is_open() || self.native_transcript_binding() != Some(entry.binding()) {
            return;
        }
        let owner = self.owner();
        let Some(store) = self.store() else { return };
        let view = native_transcript::Presentation {
            draft: store.draft(owner).to_owned(),
            notice: self
                .error
                .as_deref()
                .or_else(|| store.notice())
                .unwrap_or_default()
                .to_owned(),
            attachments: store
                .draft_images(owner)
                .len()
                .try_into()
                .unwrap_or(i32::MAX),
            can_send: self.can_submit(),
            waiting: store.sending(owner),
            running: owner
                .and_then(|thread| store.transcript(thread))
                .is_some_and(|transcript| transcript.active_turn().is_some()),
        };
        if let Some(entry) = self.native_transcript_entry.as_mut() {
            entry.present(view);
        }
    }

    #[cfg(target_os = "android")]
    fn write_native_transcript_draft(&mut self, text: String) -> bool {
        let owner = self.owner().map(str::to_owned);
        if let Some(store) = self.store_mut()
            && store.draft(owner.as_deref()) != text
        {
            store.edit(owner.as_deref(), text);
            true
        } else {
            false
        }
    }

    #[cfg(target_os = "android")]
    fn native_transcript_event(
        &mut self,
        event: native_transcript::Event,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use native_transcript::EventKind;
        let Some(entry) = self.native_transcript_entry.as_ref() else {
            return;
        };
        if entry.ticket != event.ticket || self.native_transcript_binding() != Some(entry.binding())
        {
            return;
        }
        let Some(entry) = self.native_transcript_entry.as_mut() else {
            return;
        };
        if matches!(event.kind, EventKind::Open) {
            if entry.open(event.request)
                && let Some(owner) = self.owner()
                && let Some(store) = self.store()
                && let Some(transcript) = store.transcript(owner)
            {
                let sent = store
                    .session_mark(owner, "session_messages")
                    .map(ox_desk_core::session_message::recorded)
                    .unwrap_or_default();
                window.blur(cx);
                native_transcript::show(
                    event.ticket,
                    event.request,
                    native_transcript::snapshot(transcript, sent, store.origin(owner)),
                );
                self.publish_native_transcript();
            }
            return;
        }
        if !entry.accept(&event) {
            return;
        }
        let send = matches!(event.kind, EventKind::Send(_));
        let text = match event.kind {
            EventKind::Edit(text) | EventKind::Send(text) => text,
            EventKind::Close => {
                entry.close();
                self.flush_drafts();
                return;
            }
            EventKind::Open => return,
        };
        let owner = self.owner();
        let waiting = self.store().is_some_and(|store| store.sending(owner));
        // A queued send owns its draft until the host confirms it or the
        // existing Store restores it. A repeated click cannot put it back.
        if !waiting {
            if self.write_native_transcript_draft(text) {
                self.sync_android_draft(window, cx);
                self.schedule_draft_save(window, cx);
                cx.notify();
            }
            if send
                && self.can_submit()
                && self.store().is_some_and(|store| {
                    let owner = self.owner();
                    native_transcript::has_draft_input(
                        store.draft(owner),
                        store.draft_images(owner).len(),
                    )
                })
            {
                self.submit(window, cx);
            }
        }
        self.publish_native_transcript();
    }

    #[cfg(all(target_os = "ios", feature = "live-activity"))]
    fn preview_key(&self) -> Option<PreviewKey> {
        Some(PreviewKey {
            origin: self.origin.clone(),
            scope: self.scope.clone()?,
        })
    }

    /// Read the replica, not a local send: a matching pending ask first, then
    /// the transcript's active turn, then a confirmed idle. Anything the
    /// replica cannot confirm is `Unknown`, which leaves the widget to go
    /// stale instead of claiming a phase.
    #[cfg(all(target_os = "ios", feature = "live-activity"))]
    fn live_activity_observation(&self) -> crate::live_activity::Observation {
        use crate::live_activity::Observation;
        let Some(store) = self.store() else {
            return Observation::Unknown;
        };
        if store.state() != &Connection::Ready {
            return Observation::Unknown;
        }
        let Some(thread) = self.owner() else {
            return Observation::Unknown;
        };
        let Some(transcript) = store.transcript(thread) else {
            return Observation::Unknown;
        };
        if let Some(ask) = store
            .asks()
            .iter()
            .find(|ask| ask.thread.as_deref() == Some(thread))
        {
            return Observation::NeedsApproval {
                turn: ask
                    .turn
                    .clone()
                    .or_else(|| transcript.active_turn().map(str::to_owned)),
            };
        }
        if let Some(turn) = transcript.active_turn() {
            return Observation::Running {
                turn: turn.to_owned(),
            };
        }
        if transcript.is_ready() && !transcript.is_loading() && transcript.error().is_none() {
            Observation::Idle
        } else {
            Observation::Unknown
        }
    }

    /// Apply the current authoritative state to the one tracked conversation.
    ///
    /// The tracker refreshes a confirmed phase after a new host update.
    /// Leaving the conversation, changing host or scope, and confirmed idle
    /// each end the activity. A quiet link is checked by a separate signed read.
    #[cfg(all(target_os = "ios", feature = "live-activity"))]
    pub(crate) fn sync_live_activity(&mut self, cx: &mut Context<Self>) {
        let Some(preview) = self.preview.as_ref() else {
            return;
        };
        let tracked = self.screen == Screen::Conversation
            && self.owner() == Some(preview.thread())
            && self
                .preview_key()
                .is_some_and(|key| preview.scope() == &key);
        if !tracked {
            self.stop_live_activity();
            return;
        }
        let observation = self.live_activity_observation();
        if let Some(preview) = self.preview.as_mut() {
            preview.mark_replica(Instant::now());
        }
        self.apply_live_activity_observation(observation, cx);
    }

    #[cfg(all(target_os = "ios", feature = "live-activity"))]
    fn apply_live_activity_observation(
        &mut self,
        observation: crate::live_activity::Observation,
        cx: &mut Context<Self>,
    ) {
        use crate::live_activity::{Command, ObservationTime, remote::Registration};

        let fleet = self.live_activity_fleet_summary().normalized();
        let Some(preview) = self.preview.as_mut() else {
            return;
        };
        let Some((command, fleet)) =
            preview.observe_with_fleet(observation, fleet, ObservationTime::now())
        else {
            return;
        };
        if let Some(turn) = preview.turn().filter(|_| command != Command::End) {
            if !self
                .remote_activity
                .as_ref()
                .is_some_and(|active| active.turn == turn)
            {
                self.remote_activity = self.client.clone().and_then(|client| {
                    Registration::start(
                        client,
                        preview.scope().scope.clone(),
                        preview.thread().to_owned(),
                        turn.to_owned(),
                        cx.background_executor().clone(),
                    )
                });
            }
        } else {
            self.remote_activity = None;
        }
        if let Some(active) = &self.remote_activity {
            active.show(command, fleet);
        } else {
            crate::live_activity::issue_with_fleet(command, fleet);
        }
    }

    /// Refresh quiet turns from the signed host, without treating silence or
    /// a cached ready connection as proof that the turn is still running.
    #[cfg(all(target_os = "ios", feature = "live-activity"))]
    fn start_live_activity_refresh(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        immediately: bool,
    ) {
        use crate::live_activity::{Observation, REFRESH_AFTER};
        use ox_desk_core::host_protocol::LiveActivityStatus;

        let Some((preview, client)) = self.preview.as_ref().zip(self.client.clone()) else {
            return;
        };
        let epoch = self.pairing_epoch;
        let target = preview.scope().clone();
        let thread = preview.thread().to_owned();
        let executor = cx.background_executor().clone();
        self.preview_refresh = Some(cx.spawn_in(window, async move |app, cx| {
            if !immediately {
                executor.timer(REFRESH_AFTER).await;
            }
            loop {
                let shown = app.update_in(cx, |app, window, _| {
                    if !window.is_window_active() {
                        return None;
                    }
                    app.preview.as_ref().map(|preview| preview.is_shown())
                });
                match shown {
                    Ok(Some(true)) => {}
                    Ok(Some(false)) => {
                        executor.timer(REFRESH_AFTER).await;
                        continue;
                    }
                    _ => break,
                }
                let began = Instant::now();
                let request = serde_json::json!({
                    "action": "read_live_activity", "scope": target.scope, "thread": thread,
                });
                let status = crate::live_activity::settings(client.clone(), request).await;
                let observation = match status
                    .ok()
                    .and_then(|value| serde_json::from_value(value).ok())
                {
                    Some(LiveActivityStatus::Running { turn }) => Observation::Running { turn },
                    Some(LiveActivityStatus::NeedsApproval { turn }) => {
                        Observation::NeedsApproval { turn }
                    }
                    Some(LiveActivityStatus::Idle) => Observation::Idle,
                    _ => Observation::Unknown,
                };
                let current = app.update_in(cx, |app, window, cx| {
                    let Some(preview) = app.preview.as_ref() else {
                        return false;
                    };
                    if !window.is_window_active()
                        || app.pairing_epoch != epoch
                        || app.screen != Screen::Conversation
                        || app.owner() != Some(&thread)
                        || app.preview_key().as_ref() != Some(&target)
                    {
                        return false;
                    }
                    if preview.can_apply_read(began) {
                        app.apply_live_activity_observation(observation, cx);
                        cx.notify();
                    }
                    true
                });
                if !matches!(current, Ok(true)) {
                    break;
                }
                executor.timer(REFRESH_AFTER).await;
            }
        }));
    }

    /// End the shown activity (if any) and forget the in-memory opt-in.
    #[cfg(all(target_os = "ios", feature = "live-activity"))]
    fn stop_live_activity(&mut self) {
        self.preview_refresh = None;
        self.remote_activity = None;
        if let Some(mut preview) = self.preview.take()
            && let Some(command) = preview.end()
        {
            crate::live_activity::issue(command);
        }
    }

    #[cfg(all(target_os = "ios", feature = "live-activity"))]
    fn toggle_live_activity(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.preview.is_some() {
            self.stop_live_activity();
            self.sync_overview(window, cx);
        } else {
            let (Some(scope), Some(thread)) = (self.scope.clone(), self.owner().map(str::to_owned))
            else {
                return;
            };
            self.preview = Some(crate::live_activity::Preview::new(
                PreviewKey {
                    origin: self.origin.clone(),
                    scope,
                },
                thread,
            ));
            self.sync_overview(window, cx);
            self.sync_live_activity(cx);
            self.start_live_activity_refresh(window, cx, false);
        }
        cx.notify();
    }

    /// The explicit, per-conversation opt-in. It is offered only for a real
    /// open thread, and the wording says what the preview tracks and that it
    /// is not saved.
    #[cfg(all(target_os = "ios", feature = "live-activity"))]
    fn live_activity_control(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        self.owner()?;
        let showing = self
            .preview
            .as_ref()
            .is_some_and(|preview| preview.is_shown());
        let opted_in = self.preview.is_some();
        let caption = if showing {
            "Live Activity is on for this thread. Not saved. Manage Live Activities in iOS Settings."
        } else if opted_in {
            "Tracking this open conversation. The lock screen updates when it runs."
        } else {
            "Use a Live Activity to see progress and approval requests on the lock screen. Not saved."
        };
        Some(
            column()
                .w_full()
                .child(
                    button(
                        "live-activity",
                        if opted_in {
                            "Stop lock-screen status"
                        } else {
                            "Show lock-screen status"
                        },
                    )
                    .w_full()
                    .accessibility_label(if opted_in {
                        "Stop Live Activity for this thread"
                    } else {
                        "Start Live Activity for this thread"
                    })
                    .on_click(
                        cx.listener(|app, _, window, cx| app.toggle_live_activity(window, cx)),
                    ),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(caption),
                )
                .into_any_element(),
        )
    }

    #[cfg(not(all(target_os = "ios", feature = "live-activity")))]
    fn stop_live_activity(&mut self) {}

    #[cfg(not(all(target_os = "ios", feature = "live-activity")))]
    fn live_activity_control(&self, _cx: &mut Context<Self>) -> Option<AnyElement> {
        None
    }

    /// The host's move mark for exactly the opened conversation. A mark kept
    /// from a connection that is no longer ready is not current, so it is not
    /// shown as live.
    fn move_progress(&self) -> Option<move_status::Progress> {
        let store = self.store()?;
        let owner = self.owner()?;
        move_status::read(
            store.state() == &Connection::Ready,
            store.session_mark(owner, "move"),
        )
    }

    fn move_source(&self) -> Option<MoveSource> {
        let store = self.store()?;
        if self.screen != Screen::Conversation || store.state() != &Connection::Ready {
            return None;
        }
        let thread = self.owner()?;
        let receipt = move_open::receipt(store.session_mark(thread, "move")?)?;
        if receipt.origin == self.origin {
            return None;
        }
        Some(MoveSource {
            pairing: self.pairing.clone()?,
            identity: self.client.as_ref()?.local_pairing_id().to_owned(),
            scope: self.scope.clone()?,
            thread: thread.to_owned(),
            receipt,
        })
    }

    fn clear_move_offer(&mut self) {
        self.move_offer = None;
        self.move_offer_task = None;
        self.move_offer_generation = self.move_offer_generation.wrapping_add(1);
    }

    /// Read saved pairings locally as the mark changes. The destination is
    /// contacted only when the user taps the action.
    fn refresh_move_offer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let source = self.move_source();
        if self.move_offer.as_ref().map(|(source, _)| source) == source.as_ref() {
            return;
        }
        self.clear_move_offer();
        let Some(source) = source else {
            return;
        };
        let generation = self.move_offer_generation;
        self.move_offer = Some((source.clone(), None));
        let origin = source.receipt.origin.clone();
        let lookup = cx.background_spawn(async move { remote::move_pairing(&origin) });
        self.move_offer_task = Some(cx.spawn_in(window, async move |this, cx| {
            let saved = lookup.await.ok().flatten();
            let _ = this.update_in(cx, |app, _, cx| {
                if app.move_offer_generation == generation
                    && app.move_source().as_ref() == Some(&source)
                {
                    app.move_offer = Some((source, saved));
                    cx.notify();
                }
            });
        }));
    }

    fn open_moved(&mut self, generation: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some((source, Some(saved))) = self.move_offer.clone() else {
            return;
        };
        if self.busy
            || generation != self.move_offer_generation
            || self.move_source().as_ref() != Some(&source)
        {
            return;
        }
        self.interrupt_tap();
        self.connect(
            source.receipt.scope.clone(),
            SessionOpen::Moved(MovedOpen {
                generation,
                source,
                saved,
            }),
            window,
            cx,
        );
    }

    #[cfg(target_os = "ios")]
    fn current_composer_owner(&self, cx: &App) -> ComposerOwner {
        // The sheet carries its own editor; the message composer would cover
        // it and its draft stays in the store until the sheet closes.
        let covered = self.showing_review_sheet()
            || self.screen == Screen::Conversation
                && (self.cabinet.is_some()
                    || self
                        .session_actions
                        .thread()
                        .is_some_and(|thread| self.owner() == Some(thread))
                    || self.access_picker.belongs_to(self.owner())
                    || self.file_preview.is_open());
        if covered {
            return ComposerOwner::Hidden;
        }
        if let Some(terminal) = self.shown_terminal() {
            return if terminal.read(cx).composer().is_some() {
                ComposerOwner::Terminal(terminal)
            } else {
                ComposerOwner::Hidden
            };
        }
        if self.inline_terminal_is_current() {
            return ComposerOwner::Hidden;
        }
        match self.screen {
            Screen::Conversation => ComposerOwner::Conversation(
                self.scope.clone(),
                self.owner().map(str::to_owned),
                self.client
                    .as_ref()
                    .map(|client| client.local_pairing_id().to_owned()),
            ),
            Screen::InputTest => ComposerOwner::Probe,
            Screen::ArcadeGallery
                if self.gallery_scene == Some(arcade::gallery::GalleryScene::Conversation) =>
            {
                ComposerOwner::Gallery
            }
            _ => ComposerOwner::Hidden,
        }
    }

    #[cfg(target_os = "ios")]
    fn sync_native_composer(&mut self, cx: &App) {
        let owner = self.current_composer_owner(cx);
        if owner != self.composer_owner {
            self.image_picker.invalidate();
            self.composer_epoch += 1;
            self.composer_revision = 0;
            self.composer_caret = None;
            self.composer_owner = owner;
        }
        let (visible, conversation, can_submit, running, attachments, text) = match &self
            .composer_owner
        {
            ComposerOwner::Conversation(_, owner, _) => {
                let id = owner.as_deref();
                let running = id
                    .and_then(|id| self.store()?.transcript(id))
                    .is_some_and(|transcript| transcript.active_turn().is_some());
                let text = self.store().map_or("", |store| store.draft(id));
                let attachments = self.store().is_some_and(|store| {
                    !store.draft_images(id).is_empty() || !store.contexts(id).is_empty()
                });
                (true, true, self.can_submit(), running, attachments, text)
            }
            ComposerOwner::Probe => (true, false, false, false, false, self.probe_text.as_str()),
            ComposerOwner::Gallery => (true, true, true, false, false, ""),
            ComposerOwner::Terminal(terminal) => {
                let terminal = terminal.read(cx);
                (
                    true,
                    true,
                    terminal.can_send_draft(),
                    false,
                    false,
                    terminal.composer().unwrap_or_default(),
                )
            }
            ComposerOwner::Hidden => (false, false, false, false, false, ""),
        };
        let can_attach = match &self.composer_owner {
            ComposerOwner::Conversation(..) => self.can_attach_from_composer(),
            ComposerOwner::Gallery => true,
            ComposerOwner::Terminal(_) | ComposerOwner::Probe | ComposerOwner::Hidden => false,
        };
        let can_read_transcript = matches!(self.composer_owner, ComposerOwner::Conversation(..))
            && self
                .owner()
                .and_then(|owner| self.store()?.transcript(owner))
                .is_some();
        // The phone editor runs below the GPUI view, so UIKit draws the
        // command and file list above it. The input test has neither.
        let terminal = matches!(self.composer_owner, ComposerOwner::Terminal(_));
        let suggestions = if conversation && !terminal && self.screen == Screen::Conversation {
            self.ios_suggestions(text, self.caret_in(text))
        } else {
            Vec::new()
        };
        ios_composer::show(
            self.composer_epoch,
            self.composer_revision,
            ios_composer::Controls {
                visible,
                conversation,
                terminal,
                can_submit,
                running,
                editing: !terminal
                    && self
                        .store()
                        .is_some_and(|s| s.editing_prompt(self.owner()).is_some()),
                can_attach_file: matches!(self.composer_owner, ComposerOwner::Conversation(..))
                    && self
                        .store()
                        .is_some_and(|s| s.replica_can_attach_file(self.owner())),
                queue_next: self
                    .store()
                    .is_some_and(|s| s.prefers_queue(self.owner(), self.queue_next)),
                enter_sends: conversation && self.enter_key == EnterKey::Send,
                attachments,
                can_attach,
                can_read_transcript,
            },
            text,
            &suggestions,
        );
    }

    #[cfg(target_os = "ios")]
    fn composer_event(
        &mut self,
        event: ios_composer::Event,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use ios_composer::Action as NativeAction;
        if event.epoch != self.composer_epoch
            || self.composer_owner != self.current_composer_owner(cx)
        {
            return;
        }

        self.composer_revision = event.revision;
        if let ComposerOwner::Terminal(terminal) = &self.composer_owner {
            terminal
                .clone()
                .update(cx, |terminal, cx| match event.action {
                    NativeAction::Edit(text) => terminal.composer_edited(text),
                    NativeAction::Submit(text) => terminal.composer_sent(text, window, cx),
                    NativeAction::Focus => terminal.composer_focused(window, cx),
                    NativeAction::Return => terminal.composer_key("enter", cx),
                    NativeAction::Backspace => terminal.composer_key("backspace", cx),
                    _ => {}
                });
            cx.notify();
            return;
        }
        match event.action {
            NativeAction::Edit(text) => {
                if self.screen == Screen::InputTest {
                    self.probe_text = text;
                } else {
                    self.edit_conversation(text.clone());
                    self.schedule_draft_save(window, cx);
                    // UIKit reports the selection that goes with this text in
                    // the same callback; until it arrives no file row is bound
                    // to this draft. A report already for this exact text is
                    // used directly.
                    if let Some(caret) = self.caret_in(&text) {
                        self.schedule_mention_search(text, caret, cx);
                    }
                }
            }
            NativeAction::Select { text, caret } => {
                if self.screen != Screen::Conversation {
                    return;
                }
                let owner = self.owner().map(str::to_owned);
                let current = self
                    .store()
                    .map(|store| store.draft(owner.as_deref()).to_owned());
                // A report from before a submit, a thread change or a restored
                // draft names text the editor no longer shows.
                if current.as_deref() != Some(text.as_str()) {
                    return;
                }
                match caret {
                    Some(caret) => {
                        // UIKit can repeat a selection callback; an unchanged
                        // caret must not restart the debounced search.
                        if self
                            .composer_caret
                            .as_ref()
                            .is_some_and(|(reported, at)| reported == &text && *at == caret)
                        {
                            return;
                        }
                        self.composer_caret = Some((text.clone(), caret));
                        self.schedule_mention_search(text, caret, cx);
                    }
                    None => {
                        if self.composer_caret.is_none() {
                            return;
                        }
                        self.composer_caret = None;
                        self.clear_mention_search();
                    }
                }
            }
            NativeAction::Submit(text) if self.screen == Screen::Conversation => {
                let has_input = !text.trim().is_empty()
                    || self.store().is_some_and(|store| {
                        !store.draft_images(self.owner()).is_empty()
                            || !store.contexts(self.owner()).is_empty()
                            || store.editing_prompt(self.owner()).is_some()
                    });
                self.edit_conversation(text);
                self.clear_mention_search();
                self.composer_caret = None;
                if has_input && self.can_submit() {
                    self.submit(window, cx);
                } else {
                    self.schedule_draft_save(window, cx);
                }
            }
            NativeAction::Stop if self.screen == Screen::Conversation => {
                if let Some(owner) = self.owner().map(str::to_owned) {
                    self.action(Action::Stop(owner), window, cx);
                }
            }
            NativeAction::Attach(source) if self.screen == Screen::Conversation => {
                self.pick_image(source, window, cx);
            }
            NativeAction::PasteText(text) if self.screen == Screen::Conversation => {
                if !self.paste_document(&text, cx) {
                    let owner = self.owner().map(str::to_owned);
                    if let Some(store) = self.store_mut() {
                        store.edit(
                            owner.as_deref(),
                            format!("{}{text}", store.draft(owner.as_deref())),
                        );
                    }
                }
                self.schedule_draft_save(window, cx);
            }
            NativeAction::PasteImage(image) if self.screen == Screen::Conversation => {
                self.paste_image(image, cx);
            }
            NativeAction::ReadTranscript if self.screen == Screen::Conversation => {
                if let Some(store) = self.store()
                    && let Some(owner) = self.owner()
                    && let Some(transcript) = store.transcript(owner)
                {
                    let sent = store
                        .session_mark(owner, "session_messages")
                        .map(ox_desk_core::session_message::recorded)
                        .unwrap_or_default();
                    let snapshot =
                        crate::native_transcript::snapshot(transcript, sent, store.origin(owner));
                    ios_composer::show_transcript(event.epoch, snapshot);
                }
                return;
            }
            _ => {}
        }
        cx.notify();
    }

    /// The iPhone caret last reported for exactly `text`, as a UTF-8 byte
    /// offset. A caret from another draft is never used for this one.
    #[cfg(target_os = "ios")]
    fn caret_in(&self, text: &str) -> Option<usize> {
        self.composer_caret
            .as_ref()
            .filter(|(reported, _)| reported == text)
            .map(|(_, caret)| *caret)
    }

    #[cfg(target_os = "ios")]
    fn edit_conversation(&mut self, text: String) {
        let owner = self.owner().map(str::to_owned);
        if let Some(store) = self.store_mut() {
            store.edit(owner.as_deref(), text);
        }
    }

    #[cfg(target_os = "ios")]
    fn continue_new_conversation(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Screen::Conversation, ComposerOwner::Conversation(_, None, _)) =
            (self.screen, &self.composer_owner)
        else {
            return;
        };
        let Some(id) = self.owner().map(str::to_owned) else {
            return;
        };
        if let Some(store) = self.store_mut() {
            let next_draft = store.draft(None).to_owned();
            if !next_draft.is_empty() {
                store.edit(None, String::new());
                store.edit(Some(&id), next_draft);
            }
        }
        self.schedule_draft_save(window, cx);
        // This is the same visible conversation. Keep accepting edits already
        // sent by UIKit while the host was assigning its new thread ID.
        self.composer_owner = self.current_composer_owner(cx);
    }

    pub(crate) fn failure(&mut self, error: io::Error, cx: &mut Context<Self>) {
        self.error = Some(error.to_string());
        cx.notify();
    }

    /// The cached load failed before a screen was shown. Only unreadable bytes
    /// offer the structural reset, and only a typed local defect offers the
    /// damaged-pairing removal; a temporary access failure keeps the data and
    /// shows the error alone.
    fn load_failed(&mut self, error: io::Error, cx: &mut Context<Self>) {
        self.note_load_failure(&error);
        self.failure(error, cx);
    }

    /// Remember which explicit recovery, if any, this load error allows.
    fn note_load_failure(&mut self, error: &io::Error) {
        if let Some(damaged) = error
            .get_ref()
            .and_then(|inner| inner.downcast_ref::<remote::DamagedPairing>())
        {
            self.damaged_pairing = Some(damaged.clone());
            self.unreadable_storage = false;
        } else {
            self.damaged_pairing = None;
            self.unreadable_storage = error.kind() == io::ErrorKind::InvalidData;
        }
    }

    /// Explicitly discard stored pairing data this build cannot read, then let
    /// the user pair again. Never runs on its own and needs no confirmation.
    fn reset_storage(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        self.interrupt_tap();
        self.busy = true;
        self.navigation_locked = true;
        self.error = None;
        self.notice = None;
        window.blur(cx);
        let task = cx.background_spawn(async move { remote::reset() });
        self.request = Some(cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |app, window, cx| {
                app.busy = false;
                app.navigation_locked = false;
                match result {
                    Ok(true) => {
                        // Flush and park the open host first, then discard every
                        // draft file this phone can identify. Only names that are
                        // the legacy file or one validated pairing reference are
                        // touched, so the reset cannot reach another path.
                        app.abandon_host(window, cx);
                        app._handoff_brokers_sync = None;
                        app.handoff_brokers.clear();
                        app.inline_terminals.clear();
                        let _ = DraftStorage::reset_all();
                        crate::launch_cache::clear_all();
                        app.drafts.clear();
                        app.hosts.clear();
                        app.pairing = None;
                        app.pair_back = None;
                        app.client = None;
                        app.origin.clear();
                        app.updates.reset();
                        app.unreadable_storage = false;
                        app.notice = Some(
                            "Unreadable pairing data was reset. Pair with the host again.".into(),
                        );
                    }
                    Ok(false) => {
                        app.unreadable_storage = false;
                        app.notice =
                            Some("Stored pairing data is readable; nothing was reset.".into());
                    }
                    Err(error) => app.failure(error, cx),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    /// Explicitly remove one pairing whose saved device key or session is
    /// damaged, then let the user pair again. Never runs on its own. The
    /// identity is revalidated against the stored record under the storage
    /// lock, so a changed or usable record is preserved.
    fn reset_damaged_pairing(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(damaged) = self.damaged_pairing.clone() else {
            return;
        };
        if self.busy || self.screen != Screen::Pair {
            return;
        }
        self.busy = true;
        self.error = None;
        self.notice = None;
        window.blur(cx);
        let removed = damaged.pairing().to_owned();
        let task = cx.background_spawn(async move { remote::discard_damaged(damaged) });
        self.request = Some(cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |app, window, cx| {
                app.busy = false;
                match result {
                    Ok(true) => {
                        app._handoff_brokers_sync = None;
                        app.handoff_brokers.remove(&removed);
                        app.inline_terminals.retain(|key, _| key.pairing != removed);
                        app.damaged_pairing = None;
                        app.open_hosts(window, cx);
                        app.notice = Some(
                            "Pairing removed from this phone. Revoke the old device on the host, then pair again."
                                .into(),
                        );
                    }
                    Ok(false) => {
                        app.damaged_pairing = None;
                        app.open_hosts(window, cx);
                        app.notice = Some(
                            "The saved pairing changed or is usable; nothing was removed.".into(),
                        );
                    }
                    Err(error) => app.failure(error, cx),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    pub(crate) fn clear_error(&mut self) {
        self.error = None;
    }

    fn navigate(&mut self, screen: Screen, window: &mut Window, cx: &mut Context<Self>) {
        if screen != Screen::Conversation {
            self.hide_inline_terminal(window, cx);
            self.composer_over_inline_terminal = None;
            self.planner_sheet = None;
            self.portable_task_sheet = None;
        }
        let from = self.screen;
        if screen != Screen::Projects {
            self.cancel_invitation_open();
        }
        if from != screen {
            self.leave_host_list_extras(from);
            let tab =
                |screen| matches!(screen, Screen::Projects | Screen::Hosts | Screen::Settings);
            self.arrival = (
                Motion::between(
                    self.screen_back(cx) == Some(screen),
                    self.has_host_tab() && tab(from) && tab(screen),
                ),
                self.arrival.1 + 1,
            );
            self.tab_scroll = ScrollHandle::new();
        }
        #[cfg(any(target_os = "ios", all(target_os = "android", feature = "android-fcm")))]
        if self.opening_cross_host_tap && self.tap.phase().is_some() && self.screen != screen {
            self.interrupt_tap();
        }
        if self.screen == Screen::Conversation && screen != Screen::Conversation {
            #[cfg(target_os = "android")]
            self.clear_native_transcript_entry();
            #[cfg(any(target_os = "ios", all(target_os = "android", feature = "android-fcm")))]
            {
                self.opened_ask = None;
            }
            self.clear_move_offer();
            self.flush_drafts();
            self.image_picker.invalidate();
            self.finale.clear();
        }
        if self.screen != screen {
            self.leave_pocket_cabinet(cx);
        }
        // The offer to go back to a game belongs to the conversation that interrupted it. The
        // run stays for the next time the cabinet opens.
        if self.screen == Screen::Conversation
            && screen != Screen::Conversation
            && let Some(stash) = &mut self.stashed_cabinet
        {
            stash.remind = false;
        }
        if self.recovery.is_opening() && !link_recovery::shows_session(screen) {
            self.request = None;
            self.busy = false;
            self.recovery.abandoned(Instant::now());
        }
        if link_recovery::shows_session(screen) && !link_recovery::shows_session(from) {
            self.recovery.activated(Instant::now());
        }
        self.session_actions.navigate();
        self.access_picker.navigate();
        self.file_preview.close();
        self.file_preview_task = None;
        self.conversation_tools_open = false;
        self.ask_page = None;
        let returning_from_find =
            self.screen == Screen::FindTranscript && screen == Screen::Conversation;
        if self.screen == Screen::FindTranscript && screen != Screen::FindTranscript {
            self.find_owner = None;
            self.find_results = None;
            self.find_list.replace(Vec::new());
            self.find_list.scroll_to_start();
            self.find_input
                .update(cx, |input, cx| input.set_value("", window, cx));
        }
        let opening_from = self.catalog.pending().map(|pending| pending.from_screen);
        if opening_from == Some(self.screen) && screen != self.screen {
            self.request = None;
            self.busy = false;
            self.catalog.clear_pending();
        }
        self.projects_ui.navigate(screen);
        // An armed removal belongs to the Settings screen. Leaving it, including
        // through Switch host, cannot leave the confirm waiting for a later tap.
        if screen != Screen::Settings {
            self.settings_ui.remove_paired_host.cancel();
        }
        if screen == Screen::Projects {
            // A scratch folder whose route was never chosen opens like any folder.
            self.start_thread_in = None;
            self.carry_draft = None;
        }
        let leaving_route_pick = self.route_pick;
        let leaving_route_back = self.route_back;
        if screen != Screen::Routes {
            self.route_pick = RoutePick::Folder;
            self.error_report_route = None;
        }
        if screen == Screen::Routes {
            if from != Screen::Routes {
                self.route_back = Some(from);
            }
        } else {
            self.route_back = None;
        }
        // Top-level badges and the conversation's cross-checkout worker list
        // both read the host-wide catalog.
        let uses_catalog = matches!(
            screen,
            Screen::Projects
                | Screen::Catalog
                | Screen::Settings
                | Screen::Conversation
                | Screen::LinkedWorkers
                | Screen::Routines
                | Screen::Project
        );
        if !uses_catalog {
            self.catalog.stop();
        } else if !self.catalog.is_active()
            && let Some(client) = self.client.clone()
        {
            self.catalog.start(client, window, cx);
        }
        let returning_from_linked_workers =
            self.screen == Screen::LinkedWorkers && screen == Screen::Conversation;
        // The linked-worker list belongs to the conversation in front. Leaving
        // either surface closes it; opening it again re-reads the active thread.
        if screen != Screen::LinkedWorkers {
            self.cancel_linked_worker_open();
            self.linked_workers_owner = None;
        }
        if self.screen == Screen::StarredModels && screen != Screen::StarredModels {
            self.starred_models = None;
            self.refresh_favorites(window, cx);
        }
        if self.screen == Screen::ProviderKeys && screen != Screen::ProviderKeys {
            self.provider_keys = None;
        }
        if self.screen == Screen::WebSearch && screen != Screen::WebSearch {
            if let Some(enabled) = self
                .web_search
                .as_ref()
                .and_then(|screen| screen.read(cx).enabled_state())
            {
                self.web_search_enabled = Some(enabled);
            }
            self.web_search = None;
        }
        if self.screen == Screen::AdvancedConfiguration && screen != Screen::AdvancedConfiguration {
            self.advanced_configuration = None;
        }
        // A key transfer reply belongs to the selected destination and the
        // screen that selected it. Leaving drops the wait and the selection.
        if self.screen == Screen::KeyTransfer && screen != Screen::KeyTransfer {
            self.key_transfer.cancel();
        }
        let returning_to_conversation = matches!(
            self.screen,
            Screen::Handoff | Screen::TurnReview | Screen::SessionDetails
        ) && screen == Screen::Conversation;
        if screen != Screen::SessionDetails {
            self.session_details_open = None;
        }
        if self.screen == Screen::Terminal && screen != Screen::Terminal {
            // Back detaches the view while the host keeps the terminal running.
            self.host_terminal = None;
        }
        if screen != Screen::Settings {
            self.device_protection_request = None;
        }
        Self::dismiss_keyboard(window, cx);
        // The provider screen holds the paired client it was opened for.
        // Leaving it drops the wait and the form. Its key prompt is a step
        // within it, so a half-typed provider is still there on Back.
        if !matches!(screen, Screen::Providers | Screen::ProviderKeys) {
            self.providers = None;
        }
        let sign_in = |screen| {
            matches!(
                screen,
                Screen::ChatGpt | Screen::Claude | Screen::Antigravity
            )
        };
        if sign_in(self.screen) && self.screen != screen {
            // Leaving the sign-in screen ends the process on the host, so no
            // terminal output or pasted code outlives the view. Switching
            // provider also cancels the old login before the new screen can
            // start another.
            self.cancel_login(window, cx);
        }
        // The connection status follows a live link. Leaving the screen closes
        // it, so no later sample lands on another screen.
        if self.screen == Screen::Connection && screen != Screen::Connection {
            self.host_connection.reset();
        }
        // An update reply belongs to the screen that asked. Leaving it drops
        // the wait, and coming back asks the host again.
        if self.screen == Screen::Updates && screen != Screen::Updates {
            self.updates.cancel();
        }
        if self.screen == Screen::HostDetails && screen != Screen::HostDetails {
            self.details.cancel();
        }
        if self.screen == Screen::AgentsSessions && screen != Screen::AgentsSessions {
            self.details.leave_sessions();
        }
        if self.screen == Screen::Settings && screen != Screen::Settings {
            self.details.leave_service();
        }
        // The process list is a snapshot too. A reply for the screen that was
        // left must not land on the one now showing.
        if self.screen == Screen::Running && screen != Screen::Running {
            self.running.cancel();
        }
        let leaving_project_memory =
            self.screen == Screen::ProjectMemory && screen != Screen::ProjectMemory;
        if leaving_project_memory {
            self.project_memory.reset();
        }
        // The destination list is a read for the conversation that was left.
        // Its reply must not land on a later review.
        if self.screen == Screen::MoveDestinations && screen != Screen::MoveDestinations {
            self.move_destinations.close();
            self.move_review_task = None;
        }
        if self.screen == Screen::Devices && screen != Screen::Devices {
            self.devices.leave();
        }
        if self.screen == Screen::Hosts && screen != Screen::Hosts {
            self.fleet.pause();
        }
        if self.screen == Screen::WorkerLinks && screen != Screen::WorkerLinks {
            self.worker_links = None;
        }
        if screen == Screen::Conversation {
            match self.screen {
                // Activity opened over a conversation is a detour. Both
                // screens leading to each other would trap Back between them.
                Screen::Catalog if self.catalog_back == Screen::Conversation => {
                    self.catalog_back = Screen::Projects;
                }
                Screen::Projects
                | Screen::Project
                | Screen::Catalog
                | Screen::Sessions
                | Screen::Routines => {
                    self.conversation_back = self.screen;
                }
                Screen::Routes if leaving_route_pick == RoutePick::NewThread => {
                    // Back from a thread started from Project Hub returns to the
                    // hub, not all the way Home.
                    self.conversation_back = leaving_route_back.unwrap_or(Screen::Projects);
                }
                _ => {}
            }
        }
        self.screen = screen;
        self.warm_session_link_if_picking(cx);
        if screen == Screen::Projects && from != Screen::Projects {
            self.watch_home_routines(window, cx);
            self.read_overview_hosts(window, cx);
        } else if from == Screen::Projects && screen != Screen::Projects {
            self.fleet.pause_home();
        }
        if (screen == Screen::Hosts) != (from == Screen::Hosts) {
            // Entering starts the fleet's polls; leaving stops them and closes
            // the other hosts' read links.
            self.watch_fleet(window, cx);
        }
        // The All hosts overview follows the other hosts only while it shows.
        // After the fleet closed its links, so none of these reads is cut.
        self.sync_overview(window, cx);
        if from == Screen::Routines && screen != Screen::Routines {
            self.leave_routines();
        } else if from == Screen::Conversation && screen == Screen::Routines {
            self.refresh_routines(window, cx);
        }
        if screen == Screen::Routes {
            let preferred = self.route_picker_preferred();
            self.projects_ui.make_default = false;
            self.route_picker.seed(preferred.as_ref(), window, cx);
        } else if screen == Screen::Handoff {
            let preferred = self.handoff.as_ref().and_then(|form| form.route.clone());
            self.route_picker.seed(preferred.as_ref(), window, cx);
        } else if screen == Screen::Model {
            self.model_search
                .update(cx, |input, cx| input.set_value("", window, cx));
        }
        if screen == Screen::Conversation {
            self.refresh_move_offer(window, cx);
        }
        self.error = None;
        self.notice = None;
        // A tap or move can adopt a host whose project list was not read yet.
        if screen == Screen::Projects
            && (matches!(self.projects_refresh, ProjectsRefresh::Interrupted)
                || (self.directory.support.projects && self.directory.defined.is_none()))
        {
            self.refresh_projects(window, cx);
        }
        #[cfg(target_os = "android")]
        self.sync_native_pairing_entry();
        if returning_to_conversation || returning_from_linked_workers || returning_from_find {
            self.refresh_conversation(window, cx);
        }
        if screen != Screen::Usage {
            let left_usage = self.usage_open.take().is_some();
            if left_usage && screen == Screen::Conversation {
                self.refresh_conversation(window, cx);
            }
        }
        if screen != Screen::Model
            && !(screen == Screen::Routes && self.route_back == Some(Screen::Model))
            && self.model_open.take().is_some()
            && screen == Screen::Conversation
        {
            self.refresh_conversation(window, cx);
        }
        if screen == Screen::Settings {
            self.interrupt_tap();
            self.read_overview_hosts(window, cx);
            host_details::service::refresh_in_background(self, window, cx);
            self.refresh_preview_access(window, cx);
            self.refresh_host_push(window, cx);
            self.refresh_settings_rows(window, cx);
        }
        if leaving_project_memory && screen == Screen::Conversation {
            self.refresh_conversation(window, cx);
        }
        cx.notify();
        // The preview belongs to one open conversation. Leaving it ends the
        // activity and clears the in-memory opt-in.
        if screen != Screen::Conversation {
            self.find_jump = None;
            self.stop_live_activity();
            if self.mention_task.is_some() {
                self.clear_mention_search();
            }
        }
    }

    fn start_pair(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let address = self.address.read(cx).value().to_string();
        let code = self.code.read(cx).value().to_string();
        self.pair_values(address, code, false, window, cx);
    }

    /// Fill the form from the clipboard, and pair at once when it holds a
    /// complete invitation.
    fn paste_pairing_invitation(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        self.interrupt_tap();
        self.error = None;
        let pasted = pairing_open::pasted(Self::read_clipboard(cx).as_deref());
        let (address, hint) = match pasted {
            Pasted::Invitation(link) => (link, None),
            Pasted::Address(address) => (address, Some(PairHint::AddressNeedsCode)),
            Pasted::Other(hint) => {
                self.pair_hint = Some(hint);
                cx.notify();
                return;
            }
        };
        self.address
            .update(cx, |input, cx| input.set_value(address, window, cx));
        self.code
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.pair_hint = hint;
        if hint.is_none() {
            self.start_pair(window, cx);
        }
        cx.notify();
    }

    fn pair_values(
        &mut self,
        address: String,
        code: String,
        _native_form: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy {
            return;
        }
        if address.trim().is_empty() {
            self.pair_hint = Some(PairHint::NoAddress);
            self.address.read(cx).focus_handle(cx).focus(window, cx);
            show_keyboard_for(KeyboardType::URL);
            cx.notify();
            return;
        }
        self.pair_hint = None;
        // A fresh pairing is saved inside this request; drop alerts that
        // arrived for no current host before that can happen.
        #[cfg(any(target_os = "ios", all(target_os = "android", feature = "android-fcm")))]
        self.discard_taps();
        self.busy = true;
        self.navigation_locked = true;
        self.error = None;
        self.notice = None;
        self.open_note = None;
        window.blur(cx);
        let task = cx.background_spawn(async move { remote::pair(address, code) });
        self.request = Some(cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |app, window, cx| {
                app.busy = false;
                app.navigation_locked = false;
                match result {
                    Ok(paired) => {
                        // Taps buffered while the pairing was in flight
                        // belong to no host; drop them before this one is
                        // followed.
                        #[cfg(any(target_os = "ios", all(target_os = "android", feature = "android-fcm")))]
                        app.discard_taps();
                        app.address
                            .update(cx, |input, cx| input.set_value("", window, cx));
                        app.code
                            .update(cx, |input, cx| input.set_value("", window, cx));
                        app.connected(
                            paired.pairing,
                            paired.origin,
                            paired.client,
                            paired.identity,
                            paired.target,
                            window,
                            cx,
                        );
                        arcade::haptics::trigger(arcade::haptics::Haptic::Success);
                        app.notice = Some(format!(
                            "PLAYER 2 HAS JOINED · {} is paired.",
                            app.home_host_name()
                        ));
                    }
                    Err(error) => {
                        if error.kind() == io::ErrorKind::InvalidData {
                            app.note_load_failure(&error);
                        }
                        let error = if matches!(
                            error.kind(),
                            io::ErrorKind::NotConnected | io::ErrorKind::ConnectionAborted
                        ) {
                            io::Error::new(
                                error.kind(),
                                "Couldn’t reach the host. Check that OX is running there and your phone is online, then try again.",
                            )
                        } else {
                            error
                        };
                        #[cfg(target_os = "android")]
                        {
                            app.sync_native_pairing_entry();
                            if _native_form {
                                crate::native_pairing::show_error(
                                    "Check the host address and pairing code, then try again.",
                                );
                            }
                        }
                        app.failure(error, cx);
                    }
                }
            });
        }));
        cx.notify();
    }

    fn open_qr_scanner(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy || self.qr_scanning {
            return;
        }
        self.interrupt_tap();
        self.pair_hint = None;
        self.qr_scanning = true;
        self.error = None;
        window.blur(cx);
        qr::start();
        cx.notify();
    }

    fn scanned(&mut self, event: qr::Event, window: &mut Window, cx: &mut Context<Self>) {
        self.qr_scanning = false;
        if self.screen != Screen::Pair {
            cx.notify();
            return;
        }
        match event {
            qr::Event::Cancelled => cx.notify(),
            qr::Event::Denied => {
                self.error = Some(
                    "Camera access is off. Allow camera access in Settings, then scan again, or paste the invitation link."
                        .into(),
                );
                cx.notify();
            }
            qr::Event::Unavailable => {
                self.error = Some(
                    "This device cannot open the pairing camera. Paste the invitation link.".into(),
                );
                cx.notify();
            }
            qr::Event::Failed(message) => {
                self.error = Some(message);
                cx.notify();
            }
            qr::Event::Code(code) => {
                if self.busy {
                    return;
                }
                self.address
                    .update(cx, |input, cx| input.set_value(code, window, cx));
                self.code
                    .update(cx, |input, cx| input.set_value("", window, cx));
                self.start_pair(window, cx);
            }
        }
    }

    /// Adopt a freshly opened client and start from its projects. Any state
    /// attached to the previous host is saved or dropped here, so nothing from
    /// one host can land in another host's store, catalog or composer.
    fn connected(
        &mut self,
        pairing: String,
        origin: String,
        client: PairedClient,
        identity: String,
        invitation: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let binding = client.local_pairing_id().to_owned();
        #[cfg(any(target_os = "ios", all(target_os = "android", feature = "android-fcm")))]
        let alert_pairing = binding.clone();
        self.adopt_host(pairing, origin, client, identity, window, cx);
        self.navigate(Screen::Projects, window, cx);
        // Home and the host picker share the saved host list.
        self.read_overview_hosts(window, cx);
        // `adopt_host` ran while still on the previous screen (e.g. Hosts), so
        // pre-warm the standby session link now that Home is active.
        self.warm_session_link_if_picking(cx);
        if let Some(target) = invitation {
            self.invitation_pending
                .arm(target, self.origin.clone(), binding, self.pairing_epoch);
        }
        // Start directory refresh before session_history so it is not queued
        // behind a multi-second history scan on the shared ReadLink.
        self.refresh_projects(window, cx);
        self.open_saved_home(window, cx);
        #[cfg(any(target_os = "ios", all(target_os = "android", feature = "android-fcm")))]
        self.tap.host_changed(&alert_pairing);
        #[cfg(target_os = "ios")]
        {
            self.bind_alerts(window, cx);
            self.tapped(window, cx);
        }
        #[cfg(all(target_os = "android", feature = "android-fcm"))]
        {
            self.bind_android_alerts(window, cx);
            if let Some(tap) = self.pending_android_tap.take() {
                self.follow_android_tap(tap, window, cx);
            }
        }
    }

    fn cancel_invitation_open(&mut self) {
        self.invitation_pending.clear();
        if std::mem::take(&mut self.invitation_opening) {
            self.request = None;
            self.busy = false;
        }
    }

    /// Resolve an invitation's conversation after its pairing is already saved.
    ///
    /// The user may leave Projects while this one-shot catalog read is
    /// in flight. Leaving, switching hosts or replacing the pairing wins; the
    /// saved credential and the host's projects remain available.
    fn open_invitation(
        &mut self,
        target: String,
        origin: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy {
            return;
        }
        let Some(client) = self.client.clone() else {
            return;
        };
        self.open_note = None;
        let epoch = self.pairing_epoch;
        let pairing = client.local_pairing_id().to_owned();
        let resolving_origin = origin.clone();
        self.invitation_opening = true;
        self.busy = true;
        let task = cx
            .background_spawn(async move { remote::resolve_invitation(&client, &origin, &target) });
        self.request = Some(cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |app, window, cx| {
                app.invitation_opening = false;
                app.busy = false;
                if app.pairing_epoch != epoch
                    || app
                        .client
                        .as_ref()
                        .is_none_or(|client| client.local_pairing_id() != pairing)
                    || app.origin != resolving_origin.as_str()
                    || app.screen != Screen::Projects
                {
                    cx.notify();
                    return;
                }
                match result {
                    Ok(resolved) => app.connect(
                        resolved.scope,
                        SessionOpen::Invitation {
                            origin: resolved.origin,
                            thread: resolved.thread,
                        },
                        window,
                        cx,
                    ),
                    Err(_) => {
                        app.open_note = Some(OPEN_SESSION_NOTE.into());
                        cx.notify();
                    }
                }
            });
        }));
        cx.notify();
    }

    /// Read a session link from the clipboard after the user asked to paste it.
    ///
    /// The clipboard is never read at any other point. A link for another host
    /// is reported without switching hosts, because the person must select
    /// that paired host first; the resolution path is the same one a pairing
    /// invitation uses once its directory read has finished.
    fn paste_session_link(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        // A new attempt replaces whatever the previous one reported.
        self.open_note = None;
        let Some(text) = Self::read_clipboard(cx) else {
            self.open_note = Some("The clipboard has no text to open.".into());
            cx.notify();
            return;
        };
        match session_link::classify(&text, &self.origin) {
            session_link::Paste::Current(link) => {
                self.open_invitation(link.target.as_str().to_owned(), link.origin, window, cx);
            }
            session_link::Paste::OtherHost(origin) => {
                self.open_note = Some(format!(
                    "That session link is for {origin}. Select that paired host in Hosts first, then paste it again."
                ));
                cx.notify();
            }
            session_link::Paste::Invalid => {
                self.open_note = Some(
                    "That is not a session link. Copy the link shown for a session on its host, then paste it again."
                        .into(),
                );
                cx.notify();
            }
        }
    }

    /// Read the system clipboard from an explicit user action.
    pub(crate) fn read_clipboard(cx: &gpui::App) -> Option<String> {
        cx.read_from_clipboard().and_then(|item| item.text())
    }

    fn sync_handoff_brokers(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let existing: BTreeSet<String> = self.handoff_brokers.keys().cloned().collect();
        let task = cx.background_spawn(async move { remote::sync_handoff_brokers(existing) });
        self._handoff_brokers_sync = Some(cx.spawn_in(window, async move |this, cx| {
            let (receipt_hosts, started) = task.await;
            let _ = this.update_in(cx, |app, _, _| {
                for (pairing, broker) in started {
                    app.handoff_brokers.entry(pairing).or_insert(broker);
                }
                app.handoff_brokers.retain(|pairing, _| {
                    receipt_hosts.contains(pairing)
                        || app.pairing.as_deref() == Some(pairing.as_str())
                        || app
                            .remote_handoff
                            .as_ref()
                            .is_some_and(|pending| pending.dest_pairing == *pairing)
                });
            });
        }));
    }

    fn adopt_host(
        &mut self,
        pairing: String,
        origin: String,
        client: PairedClient,
        identity: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Flush and drop the previous host first, while its drafts still have
        // their original pairing and credential identity. Preserve an in-flight
        // cross-host handoff when adopting its destination to answer a
        // `YoloAsksEveryTime` approval on that scope.
        let awaiting_handoff = self
            .remote_handoff
            .take()
            .filter(|pending| pending.awaiting_approval && pending.dest_pairing == pairing);
        self.abandon_host(window, cx);
        self.remote_handoff = awaiting_handoff;
        self.inline_terminals
            .retain(|key, _| key.pairing != pairing || key.credential == identity);
        self.drafts
            .retain(|key, _| key.pairing != pairing || key.credential == identity);
        self.draft_storage = DraftStorage::open(pairing.clone(), identity)
            .ok()
            .map(DraftWriter::new);
        self.handoff_brokers
            .entry(pairing.clone())
            .or_insert_with(|| remote::HandoffBroker::start(client.clone()));
        self.pairing = Some(pairing);
        self.origin = origin;
        self.client = Some(client);
        self.warm_session_link_if_picking(cx);
        self.sync_handoff_brokers(window, cx);
        if self.screen == Screen::Settings {
            self.refresh_preview_access(window, cx);
        }
        if self.screen == Screen::Settings {
            host_details::service::read_if_needed(self, window, cx);
            self.refresh_settings_rows(window, cx);
        }
        #[cfg(any(target_os = "ios", all(target_os = "android", feature = "android-fcm")))]
        {
            self.recovering_tap_startup = false;
        }
        self.pair_back = None;
        self.unreadable_storage = false;
    }

    fn warm_session_link_if_picking(&self, cx: &mut Context<Self>) {
        if !matches!(
            self.screen,
            Screen::Projects | Screen::Project | Screen::Catalog | Screen::Routes | Screen::Folders
        ) {
            return;
        }
        let Some(client) = self.client.clone() else {
            return;
        };
        cx.background_spawn(async move {
            remote::warm_session_link(client);
        })
        .detach();
    }

    fn draft_key(&self, scope: Scope) -> Option<DraftKey> {
        Some(DraftKey {
            pairing: self.pairing.clone()?,
            credential: self.client.as_ref()?.local_pairing_id().to_owned(),
            scope,
        })
    }

    /// Put the current host's local drafts aside under its pairing and credential
    /// and reset everything scoped to it. The drafts stay in memory so
    /// switching back to the same pairing and scope restores them.
    ///
    /// The open composer is written to this host's own file first, then the
    /// pending save and the file handle are dropped, so a delayed save on the
    /// host being left can neither run under the new host nor write its text
    /// into the new host's file.
    #[cfg_attr(not(target_os = "android"), allow(unused_variables))]
    fn abandon_host(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.hide_inline_terminal(window, cx);
        self.composer_over_inline_terminal = None;
        #[cfg(target_os = "android")]
        self.clear_native_transcript_entry();
        self.cancel_linked_worker_open();
        self.fleet.pause_home();
        self.pause_overview();
        remote::close_read_links(None);
        self.protocol_update = Default::default();
        self.error = None;
        self.pairing_epoch = self.pairing_epoch.wrapping_add(1);
        self.remote_handoff = None;
        self.temporary_host = false;
        self.clear_move_offer();
        self.key_transfer.reset();
        self.cancel_invitation_open();
        self.open_note = None;
        self.settings_ui.remove_paired_host.cancel();
        self.settings_ui.facts = settings_ui::HostFacts::default();
        self.reset_settings_scroll();
        self.flush_drafts();
        self.draft_save = None;
        self.draft_storage = None;
        self.markdown_cache.borrow_mut().clear();
        self.keep_departing_host();
        self.catalog.stop();
        self.catalog.clear_search(window, cx);
        self.stop_live_activity();
        self.clear_mention_search();
        if let Some(key) = self.scope.clone().and_then(|scope| self.draft_key(scope))
            && let Some(drafts) = self.store_mut().and_then(Store::take_replica_drafts)
        {
            self.drafts.insert(key, drafts);
        }
        self.events = None;
        self.recovery = Recovery::default();
        self.session = None;
        self.scope = None;
        self.host_terminal = None;
        self.stash_active_review_note(cx);
        self.clear_review_note_field(window, cx);
        self.turn_review = None;
        self.usage_open = None;
        self.session_details_open = None;
        self.model_open = None;
        self.find_owner = None;
        self.find_input
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.worker_form = None;
        self.linked_workers_owner = None;
        self.access_picker = access_picker::AccessPicker::default();
        self.file_preview.close();
        self.file_preview_task = None;
        self.move_destinations.close();
        self.move_review_task = None;
        self.creating = false;
        #[cfg(any(target_os = "ios", all(target_os = "android", feature = "android-fcm")))]
        {
            self.opened_ask = None;
        }
        self.question_fields = None;
        self.question_asked = None;
        self.question_subscriptions.clear();
        if let Some(mut field) = self.secret_field.take() {
            field.clear(window, cx);
        }
        self.dismissed_secret_ask = None;
        // Host settings, the handoff form and the process list belong to the
        // host being left, and a status read still in flight must not fill
        // them for the next one.
        self.host_connection.reset();
        self.account = Account::default();
        self.damaged_pairing = None;
        self.terminal = None;
        self.cancel_login(window, cx);
        self.status = None;
        #[cfg(any(target_os = "ios", all(target_os = "android", feature = "android-fcm")))]
        if self.client.is_some() {
            self.discard_taps();
        }
        #[cfg(target_os = "ios")]
        {
            self.notifications = notifications::Notifications::default();
        }
        #[cfg(all(target_os = "android", feature = "android-fcm"))]
        {
            self.alerts = android_alerts::Alerts::default();
        }
        self.running.reset();
        self.keep_routine_draft(cx);
        self.routines.reset();
        self.project_memory.reset();
        self.updates.reset();
        self.devices = devices::Devices::default();
        self.details.reset(window, cx);
        self.preview_access.reset();
        self.provider_keys = None;
        self.web_search = None;
        self.web_search_enabled = None;
        self.host_push.reset(window, cx);
        self.providers = None;
        self.handoff = None;
        self.file_patch = None;
        self.open_command = None;
        self.open_context = None;
        self.open_sent.clear();
        self.tool_page = None;
        self.project = None;
        self.folders = None;
        self.new_folder = None;
        self.browsing_unavailable = false;
        self.directory = Directory::default();
        self.projects_refresh = ProjectsRefresh::Idle;
        self.projects_ui.reset();
        self.catalog.invalidate_rows();
        self.conversation_worker_count.set(None);
        self.favorite_models.clear();
        self.favorites_task = None;
        self.last_route = None;
        self.start_thread_in = None;
        self.error_report_route = None;
        self.sessions_list.replace(Vec::new());
        self.sessions_list.scroll_to_start();
        self.sessions_signature = None;
        self.sessions_fold.clear();
        self.sessions_other_workers_open = false;
        self.sessions_rows.clear();
        self.sessions_counts = TreeCounts::default();
        self.list.reset(0);
        self.list_owner = None;
        self.list_len = 0;
        self.list_prepended = 0;
        self.observe_older_history(None, true);
        #[cfg(target_os = "android")]
        self.composer
            .update(cx, |input, cx| input.set_value("", window, cx));
    }

    pub(super) fn is_projects_refreshing(&self) -> bool {
        matches!(self.projects_refresh, ProjectsRefresh::Loading { .. })
    }

    fn can_open_hosts(&self) -> bool {
        !self.busy
    }

    /// Show the saved host list. Reads this phone's storage only.
    fn open_hosts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_open_hosts() {
            return;
        }
        if self.is_projects_refreshing() {
            // Drop the old host's reply before the picker takes over the UI.
            self.projects_refresh = ProjectsRefresh::Interrupted;
        }
        if self.screen != Screen::Hosts {
            self.hosts_back = if self.screen == Screen::Pair {
                Screen::Projects
            } else {
                self.screen
            };
        }
        self.navigate(Screen::Hosts, window, cx);
        self.refresh_hosts(window, cx);
    }

    fn refresh_hosts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.error = None;
        let task = cx.background_spawn(async move { remote::hosts() });
        self.hosts_refresh = Some(cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |app, window, cx| {
                app.hosts_refresh = None;
                if app.screen != Screen::Hosts {
                    if app.screen == Screen::Projects
                        && matches!(app.projects_refresh, ProjectsRefresh::Interrupted)
                    {
                        app.refresh_projects(window, cx);
                    }
                    cx.notify();
                    return;
                }
                match result {
                    Ok(hosts) if app.hosts != hosts => {
                        app.hosts = hosts;
                        app.overview_hosts_read();
                        app.settle_host_list_extras();
                        app.watch_fleet(window, cx);
                    }
                    Ok(_) => app.overview_hosts_read(),
                    Err(error) => app.failure(error, cx),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    /// Open one saved pairing. Its local reference selects the credential, so
    /// two hosts can never be confused for one another even if they share a
    /// display name.
    fn open_paired_host(
        &mut self,
        pairing: String,
        destination: fleet::Destination,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy {
            return;
        }
        if self.pairing.as_deref() == Some(pairing.as_str())
            && self.client.is_some()
            && !self.temporary_host
        {
            self.open_fleet_destination(destination, window, cx);
            return;
        }
        self.busy = true;
        self.navigation_locked = true;
        self.error = None;
        self.notice = None;
        window.blur(cx);
        let selected = pairing.clone();
        let task = cx.background_spawn(async move { remote::select(&pairing) });
        self.request = Some(cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |app, window, cx| {
                app.busy = false;
                app.navigation_locked = false;
                match result {
                    Ok((origin, client, identity)) => {
                        app.connected(selected.clone(), origin, client, identity, None, window, cx);
                        if app.pairing.as_deref() == Some(selected.as_str()) && app.client.is_some()
                        {
                            app.open_fleet_destination(destination, window, cx);
                        }
                    }
                    Err(error) => app.failure(error, cx),
                }
            });
        }));
        cx.notify();
    }

    /// With no host to open, read the saved list once so the pair form can
    /// say why pairings made through Tailscale stopped working.
    fn show_tailscale_pairings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let task = cx.background_spawn(async move { remote::hosts() });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(hosts) = task.await else {
                return;
            };
            let _ = this.update(cx, |app, cx| {
                if app.client.is_none() && app.hosts.is_empty() {
                    app.hosts = hosts;
                    app.settle_host_list_extras();
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Remove a pairing made through Tailscale from this phone. Its host is
    /// not reachable that way any more, so there is nothing to revoke.
    fn remove_tailscale_host(
        &mut self,
        pairing: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy {
            return;
        }
        self.busy = true;
        self.error = None;
        let removed = pairing.clone();
        let task = cx.background_spawn(async move { remote::remove_tailscale(&pairing) });
        self.request = Some(cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |app, window, cx| {
                app.busy = false;
                match result {
                    Ok(()) => {
                        app._handoff_brokers_sync = None;
                        app.handoff_brokers.remove(&removed);
                        app.inline_terminals.retain(|key, _| key.pairing != removed);
                        app.drafts.retain(|key, _| key.pairing != removed);
                        app.hosts.retain(|host| host.pairing != removed);
                        app.settle_host_list_extras();
                        if app.hosts.is_empty() && app.client.is_none() {
                            app.navigate(Screen::Pair, window, cx);
                        }
                    }
                    Err(error) => app.failure(error, cx),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    /// Leave the host list for the existing pair form, keeping a way back.
    fn add_host(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        self.pair_back = Some(Screen::Hosts);
        self.navigate(Screen::Pair, window, cx);
    }

    /// Back from the pair form. A pairing request already sent holds Back, so
    /// this only runs once it has finished. Cancelling "Add a host" discards
    /// what was typed, so the next visit starts blank.
    fn leave_pair(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.navigation_locked {
            return;
        }
        let Some(back) = self.pair_back else {
            return;
        };
        self.address
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.code
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.pair_hint = None;
        // `navigate` reads `pair_back` to tell that this is Back, so it is
        // cleared only afterwards.
        self.navigate(back, window, cx);
        self.pair_back = None;
    }

    /// Silently read the host's starred model aliases so the mobile route
    /// picker prioritizes the same favorites as OX Desktop.
    fn refresh_favorites(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let binding = client.local_pairing_id().to_owned();
        let task = cx.background_spawn(async move { remote::favorite_models(client) });
        self.favorites_task = Some(cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |app, _, cx| {
                if app
                    .client
                    .as_ref()
                    .is_none_or(|client| client.local_pairing_id() != binding)
                {
                    return;
                }
                if let Ok(favorites) = result {
                    app.favorite_models = favorites;
                    cx.notify();
                }
            });
        }));
    }

    fn refresh_projects(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy || self.is_projects_refreshing() {
            return;
        }
        let Some(client) = self.client.clone() else {
            return;
        };
        let epoch = self.pairing_epoch;
        let binding = client.local_pairing_id().to_owned();
        self.error = None;
        let executor = cx.background_executor().clone();
        let task = cx.background_spawn(async move {
            remote::read_with_retry(executor, || remote::directory(client.clone())).await
        });
        let request = cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |app, window, cx| {
                if app.pairing_epoch != epoch
                    || app
                        .client
                        .as_ref()
                        .is_none_or(|client| client.local_pairing_id() != binding)
                {
                    return;
                }
                app.projects_refresh = ProjectsRefresh::Idle;
                match result {
                    Ok(mut directory) => {
                        // A listing older than an edit this phone already saw
                        // keeps the newer projects. A saved copy from the
                        // last visit is no such edit.
                        if !app.shows_saved_directory()
                            && !crate::defined_projects::is_current(
                                app.directory.projects_revision,
                                directory.projects_revision,
                            )
                        {
                            directory.defined = app.directory.defined.take();
                            directory.projects_error = app.directory.projects_error.take();
                            directory.projects_revision = app.directory.projects_revision;
                            directory.new_thread_route = app.directory.new_thread_route.take();
                        }
                        app.directory = directory;
                        app.projects_loaded(window, cx);
                        app.directory_arrived(cx);
                    }
                    Err(error) => {
                        let revoked = error.kind() == io::ErrorKind::PermissionDenied;
                        if revoked {
                            app.forget_saved_home();
                            app.catalog.refuse();
                        }
                        // The saved copy's own line says that the host did not
                        // answer, and the live list keeps asking.
                        let away = crate::reconnect::transient(error.kind())
                            && app.projects_ui.saved_at().is_some();
                        // Home's own card says that this phone must pair again.
                        if app.screen == Screen::Projects && !away && !revoked {
                            app.failure(error, cx);
                        }
                    }
                }
                let invitation = app.invitation_pending.after_directory(
                    app.busy,
                    app.pairing_epoch,
                    app.screen == Screen::Projects,
                    app.client.as_ref().map(|client| client.local_pairing_id()),
                    &app.origin,
                );
                if let Some((target, origin)) = invitation {
                    app.open_invitation(target, origin, window, cx);
                }
                #[cfg(any(
                    target_os = "ios",
                    all(target_os = "android", feature = "android-fcm")
                ))]
                app.pump_tap(window, cx);
                cx.notify();
            });
        });
        self.projects_refresh = ProjectsRefresh::Loading { _task: request };
        cx.notify();
    }

    /// Open the host folder picker at the last folder browsed, or at the
    /// host's home directory the first time.
    fn open_browse(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let path = self.folders.as_ref().map(|folders| folders.path.clone());
        self.navigate(Screen::Folders, window, cx);
        self.browse(path, None, window, cx);
    }

    /// One page of host folders. `after` continues the current listing; any
    /// other request replaces it, so a slow page cannot merge into a folder
    /// the user has already left.
    fn browse(
        &mut self,
        path: Option<PathBuf>,
        after: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(client) = self.client.clone().filter(|_| !self.busy) else {
            return;
        };
        self.busy = true;
        self.error = None;
        let append = after.is_some();
        let show_hidden = self.show_hidden_folders;
        let task = cx.background_spawn(async move {
            remote::folders_with_hidden(client, path, after, show_hidden)
        });
        self.request = Some(cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |app, _window, cx| {
                app.busy = false;
                if app.screen == Screen::Folders {
                    match result {
                        Ok(folders) => {
                            app.browsing_unavailable = false;
                            match (&mut app.folders, append) {
                                (Some(listing), true) if listing.path == folders.path => {
                                    listing.folders.extend(folders.folders);
                                    listing.more = folders.more;
                                }
                                _ => app.folders = Some(folders),
                            }
                        }
                        Err(error) => {
                            app.browsing_unavailable = error.kind() == io::ErrorKind::Unsupported;
                            app.failure(error, cx);
                        }
                    }
                }
                #[cfg(any(
                    target_os = "ios",
                    all(target_os = "android", feature = "android-fcm")
                ))]
                app.pump_tap(_window, cx);
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn create_remote_folder(
        &mut self,
        parent: PathBuf,
        name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(client) = self.client.clone().filter(|_| !self.busy) else {
            return;
        };
        if let Some(why) = ox_desk_core::host_protocol::folder_name_error(&name) {
            self.error = Some(why.into());
            cx.notify();
            return;
        }
        let trimmed = name.trim().to_owned();
        self.busy = true;
        self.error = None;
        let task =
            cx.background_spawn(async move { remote::create_folder(client, parent, trimmed) });
        self.request = Some(cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |app, window, cx| {
                app.busy = false;
                if app.screen == Screen::Folders {
                    match result {
                        Ok(created) => {
                            if app.new_folder.take().is_some() {
                                gpui_mobile::hide_keyboard();
                            }
                            app.browse(Some(created), None, window, cx);
                            return;
                        }
                        Err(error) => app.failure(error, cx),
                    }
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn connect_scope(&mut self, scope: Scope, window: &mut Window, cx: &mut Context<Self>) {
        self.connect(scope, SessionOpen::Normal, window, cx);
    }

    /// Open one ordinary subscription.
    ///
    /// When `tap` is set, the new subscription stays provisional: the host's
    /// exact scope snapshot is checked before the app's session, scope or
    /// screen moves. A stale, cancelled or expired tap leaves the current
    /// screen and draft untouched.
    fn connect(
        &mut self,
        scope: Scope,
        intent: SessionOpen,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy {
            return;
        }
        #[cfg(any(target_os = "ios", all(target_os = "android", feature = "android-fcm")))]
        let cross_tap = match &intent {
            SessionOpen::Tap {
                destination: Some(destination),
                ..
            } if !self.is_tap_host_current(destination) => Some(destination.client.clone()),
            _ => None,
        };
        #[cfg(not(any(target_os = "ios", all(target_os = "android", feature = "android-fcm"))))]
        let cross_tap: Option<PairedClient> = None;
        let switching_for_tap = cross_tap.is_some();
        #[cfg(any(target_os = "ios", all(target_os = "android", feature = "android-fcm")))]
        let exact_session_tap = matches!(
            &intent,
            SessionOpen::Tap {
                thread: tap::Thread::Session(_),
                ..
            }
        );
        let Some(client) = cross_tap.or_else(|| self.client.clone()) else {
            return;
        };
        let binding = client.local_pairing_id().to_owned();
        let source_epoch = self.pairing_epoch;
        self.busy = true;
        let recovering = matches!(intent, SessionOpen::Recover);
        // An attempt nobody asked for leaves what is on screen alone.
        if !recovering && !switching_for_tap && !matches!(&intent, SessionOpen::LinkedWorker(_)) {
            self.error = None;
        }
        let from_catalog = matches!(&intent, SessionOpen::Catalog(_));
        // A replica whose link closed continues from where it stopped.
        let resume = recovering
            .then(|| self.store().and_then(Store::resume_point))
            .flatten();
        let subscribing = scope.clone();
        let target = match &intent {
            SessionOpen::Moved(opening) => {
                Some((opening.source.receipt.clone(), opening.saved.clone()))
            }
            _ => None,
        };
        let remote_handoff = match &intent {
            SessionOpen::RemoteHandoff(opening) => Some(opening.clone()),
            _ => None,
        };
        let remote_handoff_task = remote_handoff.clone();
        let worker = match &intent {
            SessionOpen::LinkedWorker(worker) => Some(worker.clone()),
            _ => None,
        };
        let invitation = match &intent {
            SessionOpen::Invitation { origin, thread } => Some((origin.clone(), thread.clone())),
            _ => None,
        };
        self.invitation_opening = invitation.is_some();
        let invitation_task = invitation.clone();
        let task = cx.background_spawn(async move {
            #[cfg(any(target_os = "ios", all(target_os = "android", feature = "android-fcm")))]
            if switching_for_tap {
                return remote::subscribe_approval(&client, subscribing)
                    .map(|(session, directory)| (session, Some((client, directory))));
            }
            #[cfg(any(target_os = "ios", all(target_os = "android", feature = "android-fcm")))]
            if exact_session_tap {
                return remote::resubscribe(&client, subscribing, None)
                    .map(|subscription| (subscription, None));
            }
            if recovering {
                return remote::resubscribe(&client, subscribing, resume)
                    .map(|subscription| (subscription, None));
            }
            if let Some((origin, thread)) = invitation_task {
                return remote::subscribe_invitation(&client, &origin, subscribing, thread)
                    .map(|verified| (verified.session, None))
                    .map_err(|_| remote::invitation_unavailable());
            }
            if let Some((receipt, saved)) = target {
                remote::subscribe_move(&receipt, &saved)
                    .map(|moved| (moved.session, Some((moved.client, moved.directory))))
                    .map_err(|_| remote::moved_unavailable())
            } else if let Some(opening) = remote_handoff_task {
                remote::subscribe_remote_handoff(
                    &opening.pairing,
                    &opening.origin,
                    &opening.host_id,
                    &subscribing,
                )
                .map(|verified| {
                    (
                        verified.session,
                        Some((verified.client, verified.directory)),
                    )
                })
            } else if let Some(worker) = worker {
                worker.subscribe().map(|verified| {
                    (
                        verified.session,
                        Some((verified.client, verified.directory)),
                    )
                })
            } else {
                remote::subscribe(client, subscribing).map(|subscription| (subscription, None))
            }
        });
        self.request = Some(cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |app, window, cx| {
                let opened = match &intent {
                    SessionOpen::Catalog(opened) => Some(opened),
                    _ => None,
                };
                let moved = match &intent {
                    SessionOpen::Moved(moved) => Some(moved),
                    _ => None,
                };
                let worker = match &intent {
                    SessionOpen::LinkedWorker(worker) => Some(worker.as_ref()),
                    _ => None,
                };
                if worker.is_some_and(|opening| !app.finish_linked_worker_open(opening)) {
                    cx.notify();
                    return;
                }
                #[cfg(any(target_os = "ios", all(target_os = "android", feature = "android-fcm")))]
                let tap = match &intent {
                    SessionOpen::Tap {
                        generation,
                        thread,
                        destination,
                    } => Some((generation, thread, destination.as_deref())),
                    _ => None,
                };
                #[cfg(any(target_os = "ios", all(target_os = "android", feature = "android-fcm")))]
                let from_tap = tap.is_some();
                #[cfg(not(any(
                    target_os = "ios",
                    all(target_os = "android", feature = "android-fcm")
                )))]
                let from_tap = false;
                if let Some(opened) = opened
                    && (app.screen != opened.from_screen
                        || opened.origin != app.origin
                        || app.catalog.pending() != Some(opened))
                {
                    // The screen or host changed while this open was in flight.
                    // Drop the request without leaving the app busy: nothing in
                    // front will ever claim this result.
                    if app.catalog.pending() == Some(opened) {
                        app.catalog.clear_pending();
                    }
                    app.busy = false;
                    cx.notify();
                    return;
                }
                app.busy = false;
                if invitation.is_some() {
                    app.invitation_opening = false;
                }
                if invitation.as_ref().is_some_and(|(origin, _)| {
                    app.origin != origin.as_str() || app.screen != Screen::Projects
                }) {
                    cx.notify();
                    return;
                }
                if moved.is_some_and(|moved| {
                    moved.generation != app.move_offer_generation
                        || app.move_source().as_ref() != Some(&moved.source)
                }) {
                    cx.notify();
                    return;
                }
                // The pairing can be removed while the subscription opens. A
                // session from the old host must not replace the pairing
                // screen, and no completion from it may navigate.
                if app.pairing_epoch != source_epoch
                    || (!switching_for_tap
                        && app
                            .client
                            .as_ref()
                            .is_none_or(|client| client.local_pairing_id() != binding))
                {
                    cx.notify();
                    return;
                }
                let ((mut session, incoming), target) = match result {
                    Ok(connection) => connection,
                    Err(error) => {
                        if recovering {
                            app.recovery_failed(error, window, cx);
                            return;
                        }
                        if worker.is_some() {
                            app.linked_worker_unavailable(cx);
                            return;
                        }
                        if from_catalog {
                            app.catalog.clear_pending();
                        }
                        if invitation.is_some() {
                            app.open_note = Some(OPEN_SESSION_NOTE.into());
                            cx.notify();
                            return;
                        }
                        // A tapped approval that cannot be opened says so
                        // calmly; it is not a red host error the user caused.
                        #[cfg(any(
                            target_os = "ios",
                            all(target_os = "android", feature = "android-fcm")
                        ))]
                        if let Some((generation, _, _)) = tap {
                            app.tap.settle(*generation, tap::Notice::Unreachable);
                            app.pump_tap(window, cx);
                            cx.notify();
                            return;
                        }
                        app.failure(error, cx);
                        #[cfg(any(
                            target_os = "ios",
                            all(target_os = "android", feature = "android-fcm")
                        ))]
                        app.pump_tap(window, cx);
                        return;
                    }
                };
                let resolved = Scope {
                    project: session.store.profile().project.clone(),
                    route: scope.route.clone(),
                };
                if opened.is_some_and(|opened| opened.scope != resolved) {
                    app.catalog.clear_pending();
                    return app.failure(
                        io::Error::other(
                            "That session's project or route changed. Refresh the list.",
                        ),
                        cx,
                    );
                }
                // A tap verifies the exact live ask before taking any drafts
                // from the active session. Keep its first snapshot until the
                // replacement store has those drafts and restore markers.
                #[cfg(any(target_os = "ios", all(target_os = "android", feature = "android-fcm")))]
                let mut target = target;
                #[cfg(any(target_os = "ios", all(target_os = "android", feature = "android-fcm")))]
                let (tap_snapshot, exact) = if let Some((generation, thread, destination)) = tap {
                    if !app.tap.bound_to(*generation, &binding) {
                        app.pump_tap(window, cx);
                        cx.notify();
                        return;
                    }
                    if destination.is_some_and(|destination| !destination.still_eligible()) {
                        app.tap.settle(*generation, tap::Notice::ChoosePairedHost);
                        cx.notify();
                        return;
                    }
                    let Ok(first) = incoming.try_recv() else {
                        app.tap.settle(*generation, tap::Notice::Offline);
                        app.pump_tap(window, cx);
                        cx.notify();
                        return;
                    };
                    let expected_scope =
                        if switching_for_tap || matches!(thread, tap::Thread::Session(_)) {
                            &scope
                        } else {
                            &resolved
                        };
                    let Some(reference) = app.tap.reference(*generation) else {
                        return;
                    };
                    let live =
                        match thread.verify(&first, expected_scope, reference, switching_for_tap) {
                            Ok(live) => live,
                            Err(notice) => {
                                app.tap.settle(*generation, notice);
                                app.pump_tap(window, cx);
                                cx.notify();
                                return;
                            }
                        };
                    if !app.tap.advance(*generation, TapPhase::Verifying) {
                        app.tap.settle(*generation, tap::Notice::Unreachable);
                        app.pump_tap(window, cx);
                        cx.notify();
                        return;
                    }
                    let confirmed = match &live {
                        Some(tap::Verified::Approval(_, ask, _)) => {
                            app.tap.confirm(*generation, ask.reference().as_deref()) == Some(true)
                        }
                        Some(tap::Verified::Session(_)) => app.tap.confirm_session(*generation),
                        None => {
                            app.tap.settle(*generation, tap::Notice::Gone);
                            false
                        }
                    };
                    if !confirmed {
                        app.pump_tap(window, cx);
                        cx.notify();
                        return;
                    }
                    if let (Some(destination), Some((client, directory))) =
                        (destination, target.take())
                    {
                        app.adopt_host(
                            destination.pairing.clone(),
                            destination.origin.clone(),
                            client,
                            destination.identity.clone(),
                            window,
                            cx,
                        );
                        app.temporary_host = true;
                        app.opening_cross_host_tap = false;
                        app.project = Some(resolved.project.clone());
                        app.directory = directory;
                    }
                    if let Some(destination) = destination {
                        app.bind_tapped_alerts(&destination.identity);
                    }
                    (Some(first), live)
                } else {
                    (None, None)
                };
                let (worker_snapshot, target) = if let Some(worker) = worker {
                    let Some(first) = target.and_then(|target| {
                        app.adopt_linked_worker(
                            worker,
                            target,
                            (&mut session, &incoming),
                            window,
                            cx,
                        )
                    }) else {
                        app.linked_worker_unavailable(cx);
                        return;
                    };
                    (Some(first), None)
                } else {
                    (None, target)
                };
                let moved_snapshot = match (moved, remote_handoff.as_ref(), target) {
                    (Some(moved), _, Some((client, directory))) => {
                        let receipt = &moved.source.receipt;
                        if !move_open::same_scope(&receipt.scope, &resolved)
                            || !moved.saved.still_saved(&receipt.origin)
                        {
                            return app.failure(remote::moved_unavailable(), cx);
                        }
                        let Ok(first) = incoming.try_recv() else {
                            return app.failure(remote::moved_unavailable(), cx);
                        };
                        app.adopt_host(
                            moved.saved.pairing.clone(),
                            receipt.origin.clone(),
                            client,
                            moved.saved.identity.clone(),
                            window,
                            cx,
                        );
                        app.temporary_host = true;
                        app.project = Some(resolved.project.clone());
                        app.directory = directory;
                        Some(first)
                    }
                    (_, Some(opening), Some((client, directory))) => {
                        let first = incoming.try_recv().ok();
                        let identity = client.local_pairing_id().to_owned();
                        app.adopt_host(
                            opening.pairing.clone(),
                            opening.origin.clone(),
                            client,
                            identity,
                            window,
                            cx,
                        );
                        app.temporary_host = false;
                        let _ = crate::credentials::activate(&opening.pairing);
                        app.project = Some(resolved.project.clone());
                        app.directory = directory;
                        first
                    }
                    _ => None,
                };
                let invitation_snapshot = if invitation.is_some() {
                    let Ok(first) = incoming.try_recv() else {
                        app.open_note = Some(OPEN_SESSION_NOTE.into());
                        cx.notify();
                        return;
                    };
                    Some(first)
                } else {
                    None
                };
                if !app.directory.projects.contains(&resolved.project) {
                    app.directory.projects.push(resolved.project.clone());
                    app.projects_ui.invalidate_lists();
                }
                #[cfg(target_os = "android")]
                app.clear_native_transcript_entry();
                let reconnecting = app.scope.as_ref() == Some(&resolved);
                // This open is the new conversation a route switch is waiting for.
                let start_thread_in_here =
                    !from_tap && app.start_thread_in.as_ref() == Some(&resolved.project);
                if reconnecting {
                    if let Some(previous) = app.store_mut() {
                        session.store.recover_from(previous);
                    }
                } else {
                    #[cfg(any(
                        target_os = "ios",
                        all(target_os = "android", feature = "android-fcm")
                    ))]
                    {
                        app.opened_ask = None;
                    }
                    // A draft moving to this route leaves its old route empty, so
                    // switching back cannot bring back text that has moved on.
                    if let Some(moving) = &app.carry_draft
                        && app.scope.as_ref() == Some(&moving.from)
                        && start_thread_in_here
                        && crate::new_thread_route::draft_plan(&moving.text).clear_source
                        && let Some(store) = app.store_mut()
                    {
                        store.edit(None, String::new());
                    }
                    app.flush_drafts();
                    if let Some(key) = app.scope.clone().and_then(|scope| app.draft_key(scope))
                        && let Some(drafts) = app.store_mut().and_then(Store::take_replica_drafts)
                    {
                        app.drafts.insert(key, drafts);
                    }
                    let cached = app
                        .draft_key(resolved.clone())
                        .and_then(|key| app.drafts.remove(&key));
                    if let Some(drafts) = cached {
                        session.store.restore_replica_drafts(drafts);
                    } else {
                        app.restore_persisted_drafts(&resolved, &mut session.store);
                    }
                    app.question_fields = None;
                    app.question_asked = None;
                    app.question_subscriptions.clear();
                    if let Some(mut field) = app.secret_field.take() {
                        field.clear(window, cx);
                    }
                    app.dismissed_secret_ask = None;
                    app.stash_active_review_note(cx);
                    app.review_note_field_key = None;
                    app.turn_review = None;
                    // The memory screen read the previous scope's project.
                    app.project_memory.reset();
                }
                let first = moved_snapshot.or(worker_snapshot).or(invitation_snapshot);
                #[cfg(any(target_os = "ios", all(target_os = "android", feature = "android-fcm")))]
                let first = first.or(tap_snapshot);
                let draft_changed = first.is_some_and(|first| {
                    session.store.drain(vec![first], Instant::now()).surfaces() & Changed::DRAFT
                        != 0
                });
                app.events = None;
                if !reconnecting {
                    app.image_picker.invalidate();
                }
                if app.scope.as_ref() != Some(&resolved) {
                    app.markdown_cache.borrow_mut().clear();
                    app.sessions_list.replace(Vec::new());
                    app.sessions_list.scroll_to_start();
                    app.sessions_fold.clear();
                    app.sessions_other_workers_open = false;
                    app.sessions_rows.clear();
                    app.sessions_counts = TreeCounts::default();
                }
                app.sessions_signature = None;
                if !recovering {
                    app.recovery = Recovery::default();
                }
                app.recovery.opened(Instant::now());
                let pending_report = match &intent {
                    SessionOpen::ErrorReport(report) => {
                        Some(report.prompt(None, session.host_info.as_ref()))
                    }
                    _ => None,
                };
                app.session = Some(session);
                app.last_route = Some(resolved.route.clone());
                let start_thread = app.start_thread_in.take() == Some(resolved.project.clone());
                app.scope = Some(resolved);
                if draft_changed {
                    app.schedule_draft_save(window, cx);
                }
                // The subscription this form sent through is gone. Its reply
                // cannot arrive on the new one, so a sent request is unknown.
                // A form not sent yet is still the user's.
                if !reconnecting {
                    app.handoff = None;
                } else if app
                    .handoff
                    .as_ref()
                    .is_some_and(|form| form.request_id.is_some())
                {
                    app.finish_handoff(handoff::Reply::Unknown, window, cx);
                }
                app.worker_connection_replaced();
                // A destination review belongs to the connection that read it.
                app.move_destinations.close();
                app.move_review_task = None;
                app.move_control_connection_replaced();
                app.clear_move_offer();
                if from_catalog {
                    app.creating = false;
                } else if worker.is_some() {
                    app.creating = false;
                    app.navigate(Screen::Conversation, window, cx);
                } else if pending_report.is_some() {
                    app.begin_new_draft();
                    app.navigate(Screen::Conversation, window, cx);
                } else if start_thread && !from_tap {
                    // "New thread" made this folder for one new conversation.
                    app.begin_new_draft();
                    // The text on screen wins over a draft this route cached.
                    if let Some(text) = app.carry_draft.take().and_then(|moving| {
                        crate::new_thread_route::draft_plan(&moving.text).destination
                    }) && let Some(store) = app.store_mut()
                    {
                        store.edit(None, text);
                        app.schedule_draft_save(window, cx);
                    }
                    app.navigate(Screen::Conversation, window, cx);
                    app.refresh_conversation(window, cx);
                } else if matches!(intent, SessionOpen::CatalogDraftApproval)
                    || (!reconnecting && !from_tap)
                {
                    app.creating = false;
                    app.navigate(Screen::Sessions, window, cx);
                }
                #[cfg(any(target_os = "ios", all(target_os = "android", feature = "android-fcm")))]
                match exact {
                    Some(tap::Verified::Approval(thread, ask, intent)) => {
                        app.show_tapped(thread, ask, intent, window, cx);
                    }
                    Some(tap::Verified::Session(thread)) => app.open_thread(thread, window, cx),
                    None => {}
                }
                app.events = Some(cx.spawn_in(window, async move |app, cx| {
                    let (tick, frames) = flume::bounded::<()>(1);
                    let frame_pending = Rc::new(Cell::new(false));
                    let waiting_frame = Rc::new(Cell::new(false));
                    let drained = Rc::new(Cell::new(false));
                    let pump_alive = Rc::new(());
                    let pending_first: Rc<RefCell<Option<ox_desk_core::links::LinkEvent>>> =
                        Rc::new(RefCell::new(None));
                    let pending_report = Rc::new(RefCell::new(pending_report));
                    while let Ok(first) = incoming.recv_async().await {
                        let unblocks = first.unblocks_interaction();
                        *pending_first.borrow_mut() = Some(first);
                        let wait_for_frame = if unblocks {
                            Ok(false)
                        } else {
                            app.update_in(cx, |_, window, cx| {
                                if !window.is_window_active() {
                                    return false;
                                }
                                while frames.try_recv().is_ok() {}
                                waiting_frame.set(true);
                                if !frame_pending.replace(true) {
                                    let send = tick.clone();
                                    let frame_pending = frame_pending.clone();
                                    let waiting_frame = waiting_frame.clone();
                                    let drained = drained.clone();
                                    let pump = Rc::downgrade(&pump_alive);
                                    let app_weak = cx.weak_entity();
                                    let pending_first = pending_first.clone();
                                    let incoming = incoming.clone();
                                    let pending_report = pending_report.clone();
                                    window.on_next_frame(move |window, cx| {
                                        frame_pending.set(false);
                                        if pump.upgrade().is_some() && waiting_frame.replace(false)
                                        {
                                            let mut events = Vec::new();
                                            if let Some(first) = pending_first.borrow_mut().take() {
                                                events.push(first);
                                            }
                                            events.extend(incoming.try_iter().take(255));
                                            if !events.is_empty()
                                                && app_weak
                                                    .update(cx, |app, cx| {
                                                        app.apply_incoming_events(
                                                            events,
                                                            &mut pending_report.borrow_mut(),
                                                            from_catalog,
                                                            window,
                                                            cx,
                                                        );
                                                    })
                                                    .is_ok()
                                            {
                                                drained.set(true);
                                            }
                                        }
                                        let _ = send.try_send(());
                                    });
                                }
                                true
                            })
                        };
                        match wait_for_frame {
                            Ok(true) => {
                                let timer = cx
                                    .background_executor()
                                    .timer(std::time::Duration::from_millis(80));
                                let timeout_tx = tick.clone();
                                let fallback = cx.background_spawn(async move {
                                    timer.await;
                                    let _ = timeout_tx.try_send(());
                                });
                                let _ = frames.recv_async().await;
                                waiting_frame.set(false);
                                drop(fallback);
                            }
                            Ok(false) => {}
                            Err(_) => break,
                        }
                        if drained.replace(false) {
                            continue;
                        }
                        let mut events = Vec::new();
                        if let Some(first) = pending_first.borrow_mut().take() {
                            events.push(first);
                        }
                        events.extend(incoming.try_iter().take(255));
                        if events.is_empty() {
                            continue;
                        }
                        if app
                            .update_in(cx, |app, window, cx| {
                                app.apply_incoming_events(
                                    events,
                                    &mut pending_report.borrow_mut(),
                                    from_catalog,
                                    window,
                                    cx,
                                );
                            })
                            .is_err()
                        {
                            break;
                        }
                    }
                }));
                if let Some(moved) = moved {
                    app.open_thread(moved.source.receipt.thread.clone(), window, cx);
                }
                if let Some(opening) = remote_handoff
                    && let Some(thread) = opening.thread
                {
                    app.open_thread(thread, window, cx);
                }
                if let Some((_, thread)) = invitation {
                    app.open_thread(thread, window, cx);
                }
                app.refresh_conversation(window, cx);
                #[cfg(any(
                    target_os = "ios",
                    all(target_os = "android", feature = "android-fcm")
                ))]
                app.pump_tap(window, cx);
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn apply_incoming_events(
        &mut self,
        events: Vec<ox_desk_core::links::LinkEvent>,
        pending_report: &mut Option<String>,
        from_catalog: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        #[cfg(all(target_os = "ios", feature = "live-activity"))]
        let host_update = events
            .iter()
            .any(|event| matches!(event, ox_desk_core::links::LinkEvent::Host(_)));
        let transport_closed = events
            .iter()
            .any(|event| matches!(event, ox_desk_core::links::LinkEvent::Closed { .. }));
        if events
            .iter()
            .any(|event| matches!(event, ox_desk_core::links::LinkEvent::Host(_)))
        {
            self.host_seen = Some(projects_view::now_millis());
        }
        self.apply_move_control_reply(&events);
        let was_opening = self.store().is_some_and(Store::opening_thread);
        let old_selection = self.store().and_then(Store::selected).map(str::to_owned);
        let handoff_reply = self
            .handoff
            .as_ref()
            .and_then(|form| form.request_id.as_deref())
            .and_then(|id| events.iter().find_map(|event| handoff::reply(id, event)));
        // Only the source host's answer to this move's
        // own request settles a scheduled move.
        let move_reply = self.move_destinations.request_id().and_then(|id| {
            events
                .iter()
                .find_map(|event| move_destinations::reply(id, event))
        });
        let worker_reply = self.worker_reply(&events);
        let unconfirmed = self.store().map(Store::unconfirmed_sends);
        let (draft_changed, replaced_active) = match self.store_mut() {
            Some(store) => {
                let changed = store.drain(events, Instant::now());
                let draft_changed = changed.surfaces() & Changed::DRAFT != 0;
                let replaced_active = old_selection
                    .as_deref()
                    .is_some_and(|id| changed.replaced_threads().iter().any(|r| r == id));
                (draft_changed, replaced_active)
            }
            None => (false, false),
        };
        if replaced_active {
            self.markdown_cache.borrow_mut().clear();
        }
        if self.screen != Screen::Conversation || !self.creating {
            *pending_report = None;
        }
        if pending_report.is_some()
            && let Some(store) = self.store_mut()
        {
            match store.state() {
                Connection::Ready => {
                    if let Some(prompt) = pending_report.take()
                        && let Err(error) = store.start_error_report(prompt)
                    {
                        self.failure(error, cx);
                    }
                }
                Connection::Closed(_) | Connection::SignInRequired => {
                    *pending_report = None;
                }
                Connection::Connecting => {}
            }
        }
        if transport_closed
            && self
                .store()
                .is_some_and(|store| matches!(store.state(), Connection::Closed(_)))
        {
            self.recovery.transport_closed(Instant::now());
        }
        let continued = self.store_mut().and_then(Store::take_continued);
        if self.screen == Screen::TurnReview {
            if let Some((scope, session)) = continued {
                self.open_catalog_row(scope, session, window, cx);
            } else if was_opening
                && let Some(selected) = self.store().and_then(Store::selected).map(str::to_owned)
                && Some(&selected) != old_selection.as_ref()
            {
                self.open_thread(selected, window, cx);
            }
        }
        if let Some(reply) = handoff_reply {
            self.finish_handoff(reply, window, cx);
        }
        if let Some(reply) = worker_reply {
            self.finish_worker(reply);
        }
        if let Some(reply) = move_reply {
            self.move_destinations.finish(reply);
        }
        // An archived thread leaves every client's list. If it was
        // the open conversation, go back to the list the way the
        // browser client does, and say what happened.
        let archived_open = old_selection.as_deref().is_some_and(|id| {
            !self.creating
                && self.store().is_some_and(|store| {
                    store.selected().is_none() && store.archived_threads().contains(id)
                })
        });
        let mut confirmation = None;
        if archived_open
            && matches!(
                self.screen,
                Screen::Conversation | Screen::Usage | Screen::SessionDetails | Screen::Model
            )
        {
            let requested = self.session_actions.archive_requested();
            self.navigate(Screen::Sessions, window, cx);
            confirmation = self.session_actions.archived(requested);
        }
        // Archiving the open thread already settled its request above, so
        // reconcile has nothing left to confirm for it.
        if let Some(session) = self.session.as_ref() {
            confirmation = self
                .session_actions
                .reconcile(&session.store)
                .or(confirmation);
        }
        if let Some(stamp) = confirmation {
            cx.spawn(async move |view, cx| {
                cx.background_executor()
                    .timer(session_actions::CONFIRMATION_FOR)
                    .await;
                let _ = view.update(cx, |app, cx| {
                    app.session_actions.fade_feedback(stamp);
                    cx.notify();
                });
            })
            .detach();
        }
        if self.creating
            && was_opening
            && self.store().and_then(Store::selected) != old_selection.as_deref()
        {
            self.creating = false;
            #[cfg(target_os = "ios")]
            self.continue_new_conversation(window, cx);
        }
        // The host confirmed a send, or its connection closed before it could.
        if draft_changed || self.store().map(Store::unconfirmed_sends) != unconfirmed {
            self.flush_drafts();
        }
        let owner = self.owner().map(str::to_owned);
        let scope = self.scope.clone();
        if let Some(session) = self.session.as_ref() {
            self.access_picker
                .reconcile(&session.store, scope.as_ref(), owner.as_deref());
        }
        self.refresh_conversation(window, cx);
        self.release_held_attachment(cx);
        self.feel_new_ask();
        #[cfg(target_os = "android")]
        self.publish_native_transcript();
        if from_catalog {
            self.advance_catalog_open(window, cx);
        }
        #[cfg(any(target_os = "ios", all(target_os = "android", feature = "android-fcm")))]
        self.pump_tap(window, cx);
        cx.notify();
        #[cfg(all(target_os = "ios", feature = "live-activity"))]
        if host_update {
            self.sync_live_activity(cx);
        }
    }

    fn open_catalog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            return;
        };
        if self.screen != Screen::Catalog {
            self.catalog_back = Screen::Projects;
        }
        self.navigate(Screen::Catalog, window, cx);
        if !self.catalog.is_active() {
            self.catalog.start(client, window, cx);
        }
    }

    /// Home's "N conversations need you": the Activity screen's ordinary
    /// navigation, with its existing Needs you filter chosen and the old
    /// search cleared. It approves nothing, opens no session and switches no
    /// host; the sort and the running catalog watch are left alone.
    fn open_needs_approval(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.client.is_none()
            || self.busy
            || self.navigation_locked
            || self.catalog.pending().is_some()
            || self.catalog.visible_waiting_count() == 0
        {
            return;
        }
        self.interrupt_tap();
        self.catalog.show_needs_approval(window, cx);
        self.open_catalog(window, cx);
    }

    /// The compact secondary action Home shows while this paired host's ready
    /// catalog lists sessions waiting for the user. It is the same waiting and
    /// per-scope archived row facts as Activity's Needs you filter.
    fn needs_you_action(&self, entity: &Entity<Self>, window: &Window) -> Option<impl IntoElement> {
        if self.client.is_none()
            || self.busy
            || self.navigation_locked
            || self.catalog.pending().is_some()
        {
            return None;
        }
        let count = self.catalog.visible_waiting_count();
        if count == 0 {
            return None;
        }
        let label = match count {
            1 => "1 conversation needs you".to_owned(),
            count => format!("{count} conversations need you"),
        };
        let spoken = format!("{label}. Open Activity showing sessions that need you.");
        Some(
            div().flex().flex_wrap().gap_2().child(
                button("home-needs-you", label)
                    .flex_1()
                    .accessibility_label(spoken)
                    .on_click(window.listener_for(entity, |app, _, window, cx| {
                        arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                        app.open_needs_approval(window, cx);
                    })),
            ),
        )
    }

    /// The same shortcut inside a conversation, for the others. An alert is
    /// easily missed while OX itself is open.
    fn needs_you_elsewhere(
        &self,
        entity: &Entity<Self>,
        window: &Window,
    ) -> Option<impl IntoElement> {
        if self.screen != Screen::Conversation || self.navigation_locked {
            return None;
        }
        let count = self
            .catalog
            .waiting_elsewhere(self.scope.as_ref()?, self.owner());
        let label = match count {
            0 => return None,
            1 => "1 other conversation needs you".to_owned(),
            count => format!("{count} other conversations need you"),
        };
        Some(
            button("conversation-needs-you", label)
                .w_full()
                .flex_shrink_0()
                .min_h(px(arcade::TOUCH_TARGET))
                .disabled(self.busy)
                .on_click(window.listener_for(entity, |app, _, window, cx| {
                    arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                    app.open_needs_approval(window, cx);
                    if app.screen == Screen::Catalog {
                        app.catalog_back = Screen::Conversation;
                    }
                })),
        )
    }

    fn catalog_reconnect_action(
        &self,
        entity: &Entity<Self>,
        window: &Window,
        cx: &App,
    ) -> Option<AnyElement> {
        if self.catalog.refused() {
            return Some(self.refused_card(entity, true, window, cx));
        }
        self.catalog.disconnected().then(|| {
            button("reconnect-live-sessions", "Reconnect live sessions")
                .w_full()
                .disabled(self.busy || self.catalog.pending().is_some())
                .on_click(window.listener_for(entity, |app, _, window, cx| {
                    arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                    app.retry_catalog(window, cx);
                }))
                .into_any_element()
        })
    }

    /// Retry reads the catalog again on a fresh link; nothing is polled.
    pub(crate) fn retry_catalog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.protocol_update.retry(&mut self.error);
        let Some(client) = self
            .client
            .clone()
            .filter(|_| !self.busy && self.catalog.pending().is_none())
        else {
            return;
        };
        self.catalog.start(client, window, cx);
    }

    pub(crate) fn open_catalog_draft_approval(
        &mut self,
        scope: Scope,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.busy && self.catalog.has_draft_approval(&scope) {
            self.connect(scope, SessionOpen::CatalogDraftApproval, window, cx);
        }
    }

    /// Open the exact scoped thread from Home, Activity, or a worker's lead link.
    pub(crate) fn open_catalog_row(
        &mut self,
        scope: Scope,
        id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy || self.catalog.pending().is_some() || self.client.is_none() {
            return;
        }
        let current = self.scope.as_ref() == Some(&scope)
            && self
                .store()
                .is_some_and(|store| store.state() == &Connection::Ready);
        let opened = self
            .catalog
            .begin_open(scope.clone(), id, self.origin.clone(), self.screen);
        self.interrupt_tap();
        if current {
            self.advance_catalog_open(window, cx);
        } else {
            self.connect(scope, SessionOpen::Catalog(opened), window, cx);
        }
    }

    /// The scoped store can verify the target even if the independent
    /// Activity watch disconnected or the host dropped the thread from it.
    fn advance_catalog_open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(pending) = self.catalog.pending().cloned() else {
            return;
        };
        if self.busy
            || self.screen != pending.from_screen
            || self.scope.as_ref() != Some(&pending.scope)
        {
            return;
        }
        let Some(store) = self.store() else {
            return;
        };
        match store.state() {
            Connection::Connecting => {}
            Connection::SignInRequired | Connection::Closed(_) => {
                let message = match store.state() {
                    Connection::Closed(reason) if !reason.is_empty() => reason.clone(),
                    Connection::SignInRequired => SIGN_IN_TO_RUNTIME.to_owned(),
                    _ => "Could not connect to this session. Try opening it again.".into(),
                };
                self.catalog.clear_pending();
                self.failure(io::Error::other(message), cx);
            }
            Connection::Ready => match session_tree::thread_open(store, &pending.thread) {
                session_tree::ThreadOpen::Listed => {
                    self.catalog.clear_pending();
                    self.open_thread(pending.thread, window, cx);
                }
                session_tree::ThreadOpen::Archived => {
                    self.catalog.clear_pending();
                    self.failure(io::Error::other("That session was archived."), cx);
                }
                session_tree::ThreadOpen::Discover => self.discover_thread(pending, window, cx),
            },
        }
    }

    fn discover_thread(
        &mut self,
        pending: catalog::PendingOpen,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(client) = self.client.clone() else {
            self.catalog.clear_pending();
            return;
        };
        let binding = client.local_pairing_id().to_owned();
        self.busy = true;
        let scope = pending.scope.clone();
        let id = pending.thread.clone();
        let lookup = cx.background_spawn(async move {
            let rows = remote::session_history(client)?;
            session_tree::discovered_thread(&scope, &id, rows).ok_or_else(|| {
                io::Error::other("That session is no longer available in this project and route.")
            })
        });
        self.request = Some(cx.spawn_in(window, async move |this, cx| {
            let result = lookup.await;
            let _ = this.update_in(cx, |app, window, cx| {
                if app.catalog.pending() != Some(&pending)
                    || app.scope.as_ref() != Some(&pending.scope)
                    || app.screen != pending.from_screen
                    || app
                        .client
                        .as_ref()
                        .is_none_or(|c| c.local_pairing_id() != binding)
                {
                    return;
                }
                app.catalog.clear_pending();
                app.busy = false;
                let Some(store) = app.store() else { return };
                if store.state() != &Connection::Ready {
                    return app.failure(
                        io::Error::other(
                            "Could not connect to this session. Try opening it again.",
                        ),
                        cx,
                    );
                }
                match session_tree::thread_open(store, &pending.thread) {
                    session_tree::ThreadOpen::Archived => {
                        app.failure(io::Error::other("That session was archived."), cx);
                    }
                    session_tree::ThreadOpen::Listed => app.open_thread(pending.thread, window, cx),
                    session_tree::ThreadOpen::Discover => match result {
                        Ok(row) => app.open_thread_action(
                            Action::OpenCatalogRow(Box::new(row)),
                            window,
                            cx,
                        ),
                        Err(error) => app.failure(error, cx),
                    },
                }
            });
        }));
        cx.notify();
    }

    fn refresh_conversation(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.conversation_worker_count.set(None);
        self.refresh_move_offer(window, cx);
        let owner = self.owner().map(str::to_owned);
        // The authoritative thread changed under the open list (a different
        // conversation was selected or the connection was replaced). Close it
        // rather than keep showing another thread's workers.
        if self.screen == Screen::LinkedWorkers
            && !self.linked_workers_current()
            && self
                .catalog
                .pending()
                .is_none_or(|pending| pending.from_screen != Screen::LinkedWorkers)
        {
            self.navigate(Screen::Conversation, window, cx);
            return;
        }
        let (len, prepended) = owner
            .as_deref()
            .and_then(|id| self.store()?.transcript(id))
            .map_or((0, 0), |transcript| {
                (transcript.len(), transcript.prepended())
            });
        let reset =
            owner != self.list_owner || len < self.list_len || prepended < self.list_prepended;
        self.observe_older_history(owner.as_deref(), reset);
        if reset {
            self.file_patch = None;
            self.open_command = None;
            self.open_context = None;
            self.tool_page = None;
            self.markdown_cache.borrow_mut().clear();
            self.list.reset(len);
            self.list.set_follow_mode(gpui::FollowMode::Tail);
            self.seen_rows.set(len);
        } else if len > self.list_len {
            let added = prepended
                .saturating_sub(self.list_prepended)
                .min(len - self.list_len);
            if added > 0 {
                self.list.splice(0..0, added);
                self.seen_rows.set(self.seen_rows.get() + added);
            }
            let end = self.list_len + added;
            if end < len {
                self.list.splice(end..end, len - end);
            }
        }
        let mut transcript_changed = owner != self.list_owner || len != self.list_len;
        if let Some(id) = owner.as_deref()
            && let Some(store) = self.store_mut()
        {
            let changed = store.take_remeasure(id);
            transcript_changed |= !changed.is_empty();
            for range in ox_desk_core::transcript::coalesce_ranges(changed, len) {
                self.list.remeasure_items(range);
            }
        }
        if owner != self.list_owner {
            self.image_picker.invalidate();
        }
        if self.screen == Screen::FindTranscript && transcript_changed {
            self.find_results = None;
        }
        self.list_owner = owner.clone();
        self.list_len = len;
        self.list_prepended = prepended;
        if self.screen == Screen::Conversation {
            #[cfg(target_os = "android")]
            self.sync_android_draft(window, cx);
            self.refresh_questions(window, cx);
            self.try_fulfill_pending_turn_review(window, cx);
        }
    }

    #[cfg(target_os = "android")]
    fn sync_android_draft(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let value = self.store().map_or("", |store| store.draft(self.owner()));
        if self.composer.read(cx).value().as_ref() != value {
            let value = value.to_owned();
            self.composer
                .update(cx, |input, cx| input.set_value(value, window, cx));
        }
    }

    fn refresh_questions(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        #[cfg(any(target_os = "ios", all(target_os = "android", feature = "android-fcm")))]
        if let Some(opened) = &mut self.opened_ask
            && let Some(store) = self.session.as_ref().map(|session| &session.store)
            && store.state() == &Connection::Ready
            && opened.reconcile(
                store,
                if self.creating {
                    None
                } else {
                    store.selected()
                },
            )
        {
            self.tap.warn(tap::Notice::NoLongerWaiting);
        }
        match self.session.as_ref().map(|session| &session.store) {
            Some(store) => crate::ask_arrival::reconcile_dismissed_secret_ask(
                &mut self.dismissed_secret_ask,
                store.state() == &Connection::Ready,
                store.asks(),
            ),
            None => self.dismissed_secret_ask = None,
        }
        let current_secret = self
            .visible_approval()
            .filter(|ask| ask.secret_prompt().is_some())
            .filter(|ask| !self.is_dismissed_secret_ask(ask))
            .and_then(|ask| self.reviewed_ask(&ask.id));
        if current_secret.as_ref() != self.secret_field.as_ref().map(|f| &f.review) {
            if let Some(mut previous) = self.secret_field.take() {
                previous.clear(window, cx);
            }
            self.secret_field = current_secret.map(|review| {
                let input = cx.new(|cx| {
                    InputState::new(window, cx)
                        .placeholder("Enter secret value")
                        .masked(true)
                });
                let sub_review = review.clone();
                let subscription =
                    cx.subscribe_in(&input, window, move |app, _, event, window, cx| {
                        keyboard(event, window, cx);
                        if matches!(
                            event,
                            InputEvent::PressEnter {
                                secondary: false,
                                ..
                            }
                        ) {
                            app.submit_secret_request(&sub_review, window, cx);
                        }
                        cx.notify();
                    });
                SecretFieldState {
                    review,
                    input,
                    revealed: false,
                    _subscription: subscription,
                }
            });
        }

        let current = self
            .visible_approval()
            .filter(|ask| !ask.questions.is_empty())
            .and_then(|ask| {
                self.reviewed_ask(&ask.id)
                    .map(|review| (review, (ask.thread.clone(), ask.questions.clone())))
            });
        // A closed link clears the asks but not what the user has typed.
        if current.is_none()
            && self
                .store()
                .is_some_and(|store| store.state() != &Connection::Ready)
        {
            return;
        }
        if current.as_ref().map(|(review, _)| review)
            == self.question_fields.as_ref().map(|(review, _)| review)
        {
            return;
        }
        self.question_subscriptions.clear();
        let asked = current.as_ref().map(|(_, asked)| asked.clone());
        // A new connection gives the same ask another review token.
        let same = asked.is_some() && asked == self.question_asked;
        let kept: Vec<_> = self
            .question_fields
            .take()
            .filter(|(before, _)| {
                same && current
                    .as_ref()
                    .is_some_and(|(review, _)| review.id == before.id)
            })
            .map(|(_, fields)| fields.iter().map(|field| field.read(cx).value()).collect())
            .unwrap_or_default();
        self.question_asked = asked;
        self.question_fields = current.map(|(review, (_, questions))| {
            let fields: Vec<_> = questions
                .iter()
                .enumerate()
                .map(|(index, question)| {
                    cx.new(|cx| {
                        InputState::new(window, cx)
                            .default_value(kept.get(index).cloned().unwrap_or_default())
                            .placeholder(
                                if question.is_other
                                    && question.options.as_ref().is_some_and(|q| !q.is_empty())
                                {
                                    "Or write your own answer"
                                } else {
                                    "Answer"
                                },
                            )
                            .masked(question.is_secret)
                    })
                })
                .collect();
            self.question_subscriptions
                .extend(fields.iter().map(|field| {
                    cx.subscribe_in(field, window, |_, _, event, window, cx| {
                        keyboard(event, window, cx);
                        cx.notify();
                    })
                }));
            (review, fields)
        });
    }

    /// A request that stops the conversation on screen is felt, as a finished
    /// turn is. A game in front has its own signal.
    fn feel_new_ask(&mut self) {
        if self.screen != Screen::Conversation {
            self.ask_arrival.clear();
            return;
        }
        let Some(store) = self
            .store()
            .filter(|store| store.state() == &Connection::Ready)
        else {
            return;
        };
        let owner = self.owner().map(str::to_owned);
        let ask = store
            .asks()
            .iter()
            .find(|ask| ask.thread == owner)
            .map(|ask| format!("{:?}", ask.id));
        if self.ask_arrival.observe(owner.as_deref(), ask) && self.cabinet.is_none() {
            arcade::haptics::trigger(arcade::haptics::Haptic::Warning);
        }
    }

    fn reviewed_ask(&self, id: &RequestId) -> Option<ReviewedAsk> {
        Some(ReviewedAsk {
            id: id.clone(),
            token: self.store()?.command_review_token(id)?.to_owned(),
        })
    }

    fn review_is_current(&mut self, review: &ReviewedAsk, cx: &mut Context<Self>) -> bool {
        if self
            .visible_approval()
            .is_some_and(|ask| ask.id == review.id)
            && self
                .store()
                .and_then(|store| store.command_review_token(&review.id))
                == Some(review.token.as_str())
        {
            return true;
        }
        self.failure(
            io::Error::other("This request changed. Review the current request."),
            cx,
        );
        false
    }

    fn is_dismissed_secret_ask(&self, ask: &ox_desk_core::asks::Ask) -> bool {
        ask.secret_prompt().is_some() && self.dismissed_secret_ask.as_ref() == Some(&ask.id)
    }

    fn visible_approval(&self) -> Option<&ox_desk_core::asks::Ask> {
        match self.screen {
            Screen::Conversation => self.ask(),
            Screen::Sessions => self.store()?.asks().iter().find(|ask| ask.thread.is_none()),
            _ => None,
        }
    }

    fn ask(&self) -> Option<&ox_desk_core::asks::Ask> {
        let owner = self.owner();
        let store = self.store()?;
        #[cfg(any(target_os = "ios", all(target_os = "android", feature = "android-fcm")))]
        if let Some(opened) = &self.opened_ask {
            return opened.visible(store, owner);
        }
        store
            .asks()
            .iter()
            .find(|ask| ask.thread.as_deref() == owner)
    }

    fn action(&mut self, action: Action, window: &mut Window, cx: &mut Context<Self>) -> bool {
        self.error = None;
        if let Some(store) = self.store_mut()
            && let Err(error) = store.dispatch(action)
        {
            self.failure(error, cx);
            return false;
        }
        self.refresh_conversation(window, cx);
        cx.notify();
        true
    }

    fn terminal_project(&self) -> Option<&PathBuf> {
        self.scope
            .as_ref()
            .map(|scope| &scope.project)
            .or(self.project.as_ref())
    }

    /// The terminal on screen: the full-screen one, or the one in a conversation.
    fn shown_terminal(&self) -> Option<gpui::Entity<Terminal>> {
        match self.screen {
            Screen::Terminal => self.host_terminal.clone(),
            Screen::Conversation => self.visible_terminal(),
            _ => None,
        }
    }

    fn set_host_terminal(
        &mut self,
        terminal: gpui::Entity<Terminal>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.subscribe_in(
            &terminal,
            window,
            |app, terminal, event, window, cx| match event {
                // Closed from its menu: there is nothing left to look at.
                TerminalEvent::Closed
                    if app.screen == Screen::Terminal
                        && app.host_terminal.as_ref() == Some(terminal) =>
                {
                    app.navigate(app.host_terminal_back, window, cx);
                }
                TerminalEvent::Closed => {}
            },
        )
        .detach();
        self.host_terminal = Some(terminal);
    }

    fn open_project_terminal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy || !matches!(self.screen, Screen::Sessions | Screen::Conversation) {
            return;
        }
        let (Some(client), Some(project)) = (self.client.clone(), self.terminal_project().cloned())
        else {
            self.failure(
                io::Error::other("Choose a project before opening the project terminal."),
                cx,
            );
            return;
        };
        let terminal = cx.new(|cx| Terminal::new_project(client, project, window, cx));
        self.set_host_terminal(terminal, window, cx);
        self.host_terminal_back = self.screen;
        self.navigate(Screen::Terminal, window, cx);
    }

    fn open_host_terminal(
        &mut self,
        pairing: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.screen != Screen::Settings || self.busy {
            return;
        }
        let Some(client) = self
            .client
            .clone()
            .filter(|client| pairing == Some(client.local_pairing_id()))
        else {
            return;
        };
        self.show_host_terminal(client, self.screen, window, cx);
    }

    /// Resume or start the open host's own terminal; Back returns to `back`.
    fn show_host_terminal(
        &mut self,
        client: PairedClient,
        back: Screen,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let host = self.origin.clone();
        let terminal = cx.new(|cx| Terminal::new_host(client, host, window, cx));
        self.set_host_terminal(terminal, window, cx);
        self.host_terminal_back = back;
        self.navigate(Screen::Terminal, window, cx);
    }

    fn session_terminal_target(&self) -> Option<(&str, &Scope, &str)> {
        use ox_desk_core::runtime::Runtime;
        let scope = self.scope.as_ref()?;
        let thread = self.owner()?;
        let store = self.store()?;
        let row = store.catalog_row(thread)?;
        if self.screen != Screen::Conversation
            || self.busy
            || self.creating
            || store.state() != &Connection::Ready
            || store.selected() != Some(thread)
            || !matches!(
                scope.route.runtime,
                Runtime::Codex | Runtime::Claude | Runtime::Antigravity
            )
            || !(store.has_capability(thread, "send")
                || store
                    .session_mark(thread, "terminal")
                    .and_then(serde_json::Value::as_bool)
                    == Some(true))
            || store.sending(Some(thread))
            || store.has_capability(thread, "stop")
            || row.worker
            || row.parent_thread_id.is_some()
            || store.origin(thread).is_some()
            || store.session_mark(thread, "move").is_some_and(|status| {
                status["phase"]
                    .as_str()
                    .is_some_and(|phase| phase != "cancelled")
            })
        {
            return None;
        }
        Some((self.client.as_ref()?.local_pairing_id(), scope, thread))
    }

    fn show_session_terminal(
        &mut self,
        client: PairedClient,
        scope: Scope,
        thread: String,
        initial_command: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let terminal =
            cx.new(|cx| Terminal::new_session(client, scope, thread, initial_command, window, cx));
        self.set_host_terminal(terminal, window, cx);
        self.host_terminal_back = self.screen;
        self.navigate(Screen::Terminal, window, cx);
    }

    fn open_thread(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.catalog.pending().is_some() {
            self.request = None;
            self.busy = false;
            self.catalog.clear_pending();
        }
        self.open_thread_action(Action::SelectThread(id), window, cx);
    }

    fn open_thread_action(&mut self, action: Action, window: &mut Window, cx: &mut Context<Self>) {
        #[cfg(target_os = "android")]
        self.clear_native_transcript_entry();
        self.interrupt_tap();
        if self.action(action, window, cx) {
            self.creating = false;
            self.stash_active_review_note(cx);
            self.clear_review_note_field(window, cx);
            self.turn_review = None;
            self.navigate(Screen::Conversation, window, cx);
            self.refresh_conversation(window, cx);
        }
    }

    fn can_compose_turn(&self) -> bool {
        let owner = self.owner();
        self.store().is_some_and(|store| {
            (store.can_send(owner) || owner.is_some_and(|id| store.can_queue(id)))
                && !store.sending(owner)
                && store.state() == &Connection::Ready
        })
    }

    fn can_submit(&self) -> bool {
        (self.can_compose_turn()
            || self.draft_storage.is_some()
                && self
                    .store()
                    .is_some_and(|s| s.can_save_offline(self.owner())))
            && !self.attachment_on_its_way()
    }

    /// Slash commands the phone can run from the conversation itself. The
    /// Store decides what this particular thread supports; `/terminal` and
    /// informational hints stay out because only the host can act on them.
    fn slash_suggestions(&self) -> Vec<Suggestion> {
        let owner = self.owner();
        let Some(store) = self.store() else {
            return Vec::new();
        };
        let caps = store.command_caps(owner);
        slash::suggestions(store.draft(owner), &caps, |command| {
            matches!(
                store.parse_command(owner, command),
                Some(action)
                    if !matches!(action, slash::Action::Terminal | slash::Action::Hint(_))
            )
        })
    }

    fn is_composer_command(&self, text: &str) -> bool {
        self.store()
            .is_some_and(|store| store.parse_command(self.owner(), text).is_some())
    }

    /// The host advertised the scoped file search for this pairing and route,
    /// so this phone may ask it for `@` rows.
    fn can_mention(&self) -> bool {
        self.scope.is_some()
            && self
                .store()
                .is_some_and(|store| store.state() == &Connection::Ready && store.can_mention())
    }

    /// Rows above the composer. A slash draft owns the list; otherwise the
    /// token under the caret asks the Store for the exact answer it last
    /// received. Nothing here reads a file or sends a message.
    fn suggestion_rows(&self, text: &str, cursor: Option<usize>) -> Vec<SuggestionRow> {
        let commands = self.slash_suggestions();
        if !commands.is_empty() {
            return commands.into_iter().map(SuggestionRow::Command).collect();
        }
        if self.is_composer_command(text) {
            return Vec::new();
        }
        let Some(active) = cursor.and_then(|cursor| composer_mentions::active(text, cursor)) else {
            return Vec::new();
        };
        if active.query.len() > composer_mentions::QUERY_LIMIT {
            return Vec::new();
        }
        let Some(store) = self.store() else {
            return Vec::new();
        };
        let (paths, _) = store.mention_matches(self.owner(), &active.query);
        let mut rows = composer_mentions::matches(&active, paths, composer_mentions::ROW_LIMIT);
        let mut offset = rows.len().min(1);
        let refs = store.references(
            self.owner(),
            &active.query,
            self.hosts.iter().filter_map(|h| h.name.as_deref()),
        );
        for kind in ["HOST", "MODEL", "THREAD"] {
            for (i, (path, badge)) in refs
                .iter()
                .filter(|(_, badge)| *badge == kind)
                .take(composer_mentions::ROW_LIMIT)
                .enumerate()
            {
                let row = composer_mentions::Match {
                    path: path.clone(),
                    badge,
                    query: active.query.clone(),
                };
                if i == 0 {
                    rows.insert(offset, row);
                    offset += 1;
                } else {
                    rows.push(row);
                }
            }
        }
        rows.into_iter().map(SuggestionRow::File).collect()
    }

    /// Keep the word an Android keyboard is composing in the draft. The editor
    /// reports a change only once the word is accepted. Until then Send would
    /// stay off, and the next event of a running turn would restore the older
    /// draft over the word.
    #[cfg(target_os = "android")]
    fn keep_composing_text(
        &mut self,
        input: &Entity<TextareaState>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let composing = input.update(cx, |state, cx| {
            state.marked_text_range(window, cx).is_some()
        });
        let owner = self.owner().map(str::to_owned);
        // The box holds another conversation's text until the refresh that
        // follows a switch.
        if !(composing || self.android_composing) || owner != self.list_owner {
            return;
        }
        // A cancelled word is reported by this notification alone.
        self.android_composing = composing;
        let value = input.read(cx).value().to_string();
        if let Some(store) = self.store_mut()
            && store.draft(owner.as_deref()) != value
        {
            store.edit(owner.as_deref(), value);
            self.schedule_draft_save(window, cx);
            cx.notify();
        }
    }

    #[cfg(target_os = "android")]
    fn observe_android_mention(&mut self, input: &Entity<TextareaState>, cx: &mut Context<Self>) {
        let input = input.read(cx);
        let range = input.selected_range();
        let text = input.value();
        let query = (self.screen == Screen::Conversation
            && self.can_mention()
            && range.is_empty()
            && !self.is_composer_command(&text))
        .then(|| composer_mentions::active(&text, range.start))
        .flatten()
        .filter(|active| active.query.len() <= composer_mentions::QUERY_LIMIT)
        .map(|active| (self.owner().map(str::to_owned), active.query));
        if self.android_mention_query == query {
            return;
        }
        if query.is_some() {
            self.android_mention_query = query;
            self.schedule_mention_search(text.to_string(), range.start, cx);
        } else {
            self.clear_mention_search();
        }
        cx.notify();
    }

    /// Ask the host for the file rows of the token under `cursor`, once the
    /// person stops typing. Dropping the previous task cancels its answer.
    fn schedule_mention_search(&mut self, text: String, cursor: usize, cx: &mut Context<Self>) {
        self.mention_task = None;
        let query = composer_mentions::active(&text, cursor)
            .map(|active| active.query)
            .filter(|query| query.len() <= composer_mentions::QUERY_LIMIT);
        let Some(query) = query else {
            self.clear_mention_search();
            return;
        };
        if self.screen != Screen::Conversation || !self.can_mention() || self.store().is_none() {
            self.clear_mention_search();
            return;
        }
        let owner = self.owner().map(str::to_owned);
        let scope = self.scope.clone();
        let Some(client) = self.client.as_ref() else {
            return;
        };
        let pairing_id = client.local_pairing_id().to_owned();
        self.mention_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(150))
                .await;
            let _ = this.update(cx, |app, cx| {
                if app.screen != Screen::Conversation
                    || app.owner() != owner.as_deref()
                    || app.scope != scope
                    || app
                        .client
                        .as_ref()
                        .is_none_or(|client| client.local_pairing_id() != pairing_id)
                    || !app.can_mention()
                {
                    return;
                }
                if let Some(store) = app.store_mut()
                    && let Err(error) = store.find_mention(owner.as_deref(), Some(&query))
                {
                    app.error = Some(error.to_string());
                }
                cx.notify();
            });
        }));
    }

    /// Drop the file answer with the draft that asked for it.
    fn clear_mention_search(&mut self) {
        self.mention_task = None;
        #[cfg(target_os = "android")]
        {
            self.android_mention_query = None;
        }
        let owner = self.owner().map(str::to_owned);
        if let Some(store) = self.store_mut() {
            let _ = store.find_mention(owner.as_deref(), None);
        }
    }

    /// UIKit rows. A file row carries the exact draft to set and the UTF-16
    /// carets it is bound to, computed from the same text UIKit displays; its
    /// `insert` is empty only for a slash row. Slash commands read the whole
    /// draft, so they stay available before UIKit has reported a caret, but a
    /// file row needs the caret the tap must still match.
    #[cfg(target_os = "ios")]
    fn ios_suggestions(&self, text: &str, caret: Option<usize>) -> Vec<ios_composer::Suggestion> {
        self.suggestion_rows(text, caret)
            .into_iter()
            .filter_map(|row| match row {
                SuggestionRow::Command(command) => Some(ios_composer::Suggestion {
                    command: command.command,
                    label: command.label,
                    insert: String::new(),
                    mention: None,
                }),
                SuggestionRow::File(file) => {
                    let row =
                        composer_mentions::mention_row(text, caret?, &file.query, &file.path)?;
                    Some(ios_composer::Suggestion {
                        command: file.path,
                        label: file.badge.into(),
                        insert: row.text,
                        mention: Some(ios_composer::Mention {
                            caret: row.caret,
                            caret_after: row.caret_after,
                        }),
                    })
                }
            })
            .collect()
    }

    /// A suggestion only fills the composer; the person still presses Send.
    #[cfg(target_os = "android")]
    fn insert_suggestion(&mut self, command: String, window: &mut Window, cx: &mut Context<Self>) {
        let owner = self.owner().map(str::to_owned);
        if let Some(store) = self.store_mut() {
            store.edit(owner.as_deref(), command.clone());
        }
        // Commands are one line, so the caret belongs after the text a person
        // may still extend. `set_value` emits no change event, so the draft was
        // written above.
        let end = gpui_component::input::Position {
            line: 0,
            character: command.chars().count() as u32,
        };
        self.composer.update(cx, |input, cx| {
            input.set_value(command, window, cx);
            input.set_cursor_position(end, window, cx);
        });
        self.clear_mention_search();
        self.schedule_draft_save(window, cx);
        cx.notify();
    }

    #[cfg(target_os = "android")]
    fn choose_suggestion(
        &mut self,
        row: SuggestionRow,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match row {
            SuggestionRow::Command(command) => {
                self.insert_suggestion(command.command, window, cx);
            }
            SuggestionRow::File(file) => self.insert_file_mention(file, window, cx),
        }
    }

    /// Replace only the `@` token the row answered. The answer must still be
    /// the Store's answer for this thread and query, and the text must still
    /// contain that token, so a moved caret or a newer row inserts nothing.
    #[cfg(target_os = "android")]
    fn insert_file_mention(
        &mut self,
        file: composer_mentions::Match,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let owner = self.owner().map(str::to_owned);
        let Some(store) = self.store() else {
            return;
        };
        // Starting a new draft can leave the previous thread selected.
        if owner
            .as_deref()
            .is_some_and(|thread| store.selected() != Some(thread))
        {
            return;
        }
        let (paths, _) = store.mention_matches(owner.as_deref(), &file.query);
        if !paths
            .iter()
            .any(|path| path.to_str() == Some(file.path.as_str()))
            && !store
                .references(
                    owner.as_deref(),
                    &file.query,
                    self.hosts.iter().filter_map(|h| h.name.as_deref()),
                )
                .iter()
                .any(|(path, badge)| *path == file.path && *badge == file.badge)
        {
            return;
        }
        let (value, cursor) = {
            let input = self.composer.read(cx);
            let range = input.selected_range();
            if !range.is_empty() {
                return;
            }
            (input.value().to_string(), range.start)
        };
        let Some(inserted) = composer_mentions::insert(&value, cursor, &file.query, &file.path)
        else {
            return;
        };
        if let Some(store) = self.store_mut() {
            store.edit(owner.as_deref(), inserted.text.clone());
        }
        self.composer.update(cx, |input, cx| {
            input.set_value(inserted.text, window, cx);
            input.set_selected_range(inserted.caret..inserted.caret, cx);
            input.focus_handle(cx).focus(window, cx);
        });
        self.clear_mention_search();
        self.schedule_draft_save(window, cx);
        cx.notify();
    }

    fn bring_answer(
        &mut self,
        chip: ox_desk_core::mentions::ComposerContext,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(store) = self.store() else {
            return false;
        };
        if store.contexts(self.owner()).len() >= ox_desk_core::mentions::MAX_QUEUE_DEPTH {
            self.failure(
                io::Error::other("Remove a draft attachment before adding another."),
                cx,
            );
            return false;
        }
        self.add_context(chip, cx);
        self.flush_drafts();
        true
    }
    fn add_context(
        &mut self,
        context: ox_desk_core::mentions::ComposerContext,
        cx: &mut Context<Self>,
    ) {
        let owner = self.owner().map(str::to_owned);
        if let Some(store) = self.store_mut() {
            store.contexts_mut(owner.as_deref()).push(context);
            arcade::haptics::trigger(arcade::haptics::Haptic::Light);
            cx.notify();
        }
    }
    fn paste_document(&mut self, text: &str, cx: &mut Context<Self>) -> bool {
        let owner = self.owner().map(str::to_owned);
        let Some(store) = self.store_mut() else {
            return false;
        };
        match store.attach_pasted_document(owner.as_deref(), text) {
            Ok(false) => return false,
            Ok(true) => {
                let image = store.draft_images(owner.as_deref()).last().cloned();
                if let (Some(storage), Some(image)) = (&self.draft_storage, image) {
                    storage.stage(&image);
                }
                cx.notify();
            }
            Err(error) => self.failure(error, cx),
        }
        true
    }
    fn submit(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.submit_as(self.queue_next, w, cx);
    }
    fn submit_as(&mut self, queue: bool, window: &mut Window, cx: &mut Context<Self>) {
        #[cfg(target_os = "android")]
        {
            let input = self.composer.clone();
            self.keep_composing_text(&input, window, cx);
            if self.android_composing {
                input.update(cx, |state, cx| state.unmark_text(window, cx));
                self.android_composing = false;
            }
        }
        if self.attachment_on_its_way() {
            return;
        }
        self.image_picker.invalidate();
        let owner = self.owner().map(str::to_owned);
        let Some(store) = self.store() else { return };
        if let Some(edit) = store.editing_prompt(owner.as_deref()) {
            let tool = ox_desk_core::mentions::ComposerTool::Save(edit.to_owned());
            if let Some(action) = self
                .store_mut()
                .and_then(|s| s.use_tool(owner.as_deref(), tool))
            {
                self.action(action, window, cx);
            }
            return;
        }
        if store.can_save_offline(owner.as_deref()) {
            if self.draft_storage.is_none() {
                return;
            }
            let action = if let Some(id) = owner.as_deref()
                && store.was_running(id)
                && (queue || !store.can_steer(id))
                && store.has_capability(id, ox_desk_core::host_protocol::PROMPT_QUEUE_CAPABILITY)
            {
                let Some(mut prompt) = store.offline_prompt(id) else {
                    return;
                };
                prompt.id = uuid::Uuid::new_v4().to_string();
                Action::QueuePrompt(id.into(), prompt)
            } else {
                Action::Submit(owner.clone())
            };
            if let Err(e) = self.persist_outbox(&action) {
                if let Some(s) = self.store_mut() {
                    s.clear_prepared();
                }
                self.failure(e, cx);
                return;
            }
            let queue = if let Action::QueuePrompt(_, p) = action {
                Some(p)
            } else {
                None
            };
            if let Some(s) = self.store_mut() {
                s.hold_offline(owner.as_deref(), queue);
            }
            self.refresh_conversation(window, cx);
            cx.notify();
            return;
        }
        let draft = store.draft(owner.as_deref());
        use ox_desk_core::slash::Action as Command;
        let action = match store.parse_command(owner.as_deref(), draft) {
            Some(Command::New) => {
                self.interrupt_tap();
                self.stop_live_activity();
                self.begin_new_draft();
                if let Some(store) = self.store_mut() {
                    store.edit(owner.as_deref(), String::new());
                }
                self.flush_drafts();
                self.refresh_conversation(window, cx);
                cx.notify();
                return;
            }
            Some(Command::Resume) => {
                if let Some(store) = self.store_mut() {
                    store.edit(owner.as_deref(), String::new());
                }
                self.navigate(Screen::Sessions, window, cx);
                return;
            }
            Some(Command::Terminal) => {
                let command = draft.trim().to_owned();
                self.open_composer_terminal(owner.as_deref(), command, window, cx);
                return;
            }
            Some(_) => {
                self.persist_send(owner.as_deref());
                Action::ExecuteCommand(owner)
            }
            None if owner
                .as_deref()
                .is_some_and(|id| store.can_queue(id) && (queue || !store.can_steer(id))) =>
            {
                if let Some(warning) = owner.as_deref().and_then(|id| store.queue_warning(id)) {
                    self.failure(io::Error::other(warning), cx);
                    return;
                }
                let Some(action) = owner.as_deref().and_then(|id| store.queue_action(id)) else {
                    return;
                };
                action
            }
            None => Action::Submit(owner),
        };
        self.dispatch_submission(action, window, cx);
    }
    fn dispatch_submission(&mut self, action: Action, window: &mut Window, cx: &mut Context<Self>) {
        let (sent, warning) = crate::drafts::dispatch_online(self.persist_outbox(&action), || {
            self.action(action, window, cx)
        });
        if let Some(error) = warning {
            self.failure(error, cx);
        }
        if let Some(store) = self.store_mut() {
            store.clear_prepared();
        }
        // A refused send put the draft back in memory; save it again.
        self.flush_drafts();
        if sent {
            #[cfg(target_os = "android")]
            arcade::haptics::trigger(arcade::haptics::Haptic::Light);
            self.list.scroll_to_end();
        }
    }

    fn open_composer_terminal(
        &mut self,
        owner: Option<&str>,
        command: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let plain_terminal = command == "/terminal";
        let target = self
            .session_terminal_target()
            .map(|(_, scope, thread)| (scope.clone(), thread.to_owned()));
        if let (Some(client), Some((scope, thread))) = (self.client.clone(), target)
            && !self.session_actions.has_pending()
        {
            // Only single-line commands are offered for review in the
            // terminal. Multiline drafts stay in the conversation.
            let initial = (!plain_terminal && !command.contains(['\r', '\n'])).then_some(command);
            self.show_session_terminal(client, scope, thread, initial, window, cx);
        } else if plain_terminal {
            self.open_project_terminal(window, cx);
        } else {
            self.failure(
                io::Error::other(
                    "This command needs an available session terminal. Your draft is still here.",
                ),
                cx,
            );
        }
        if plain_terminal && self.screen == Screen::Terminal {
            if let Some(store) = self.store_mut() {
                store.edit(owner, String::new());
            }
            self.flush_drafts();
        }
    }

    /// The opened conversation may be reviewed for a move only when the host's
    /// signed capabilities say so. This is the same test the browser's move
    /// controls use before they show the move menu.
    pub(crate) fn can_review_move_destinations(&self) -> bool {
        let Some(store) = self.store() else {
            return false;
        };
        if store.state() != &Connection::Ready {
            return false;
        }
        let Some(thread) = self.owner() else {
            return false;
        };
        let Some(row) = store.catalog_row(thread) else {
            return false;
        };
        let route = store.thread_route(Some(thread));
        let session_moves = self.session.as_ref().is_some_and(|session| {
            session
                .caps
                .iter()
                .any(|capability| capability == "session_moves")
        });
        move_destinations::eligible(&move_destinations::Source::read(
            store,
            thread,
            row.parent_thread_id.is_some(),
            row.worker,
            &route,
            session_moves,
        ))
    }

    /// Open the read-only review for the selected conversation. It binds to
    /// this exact scope, thread and paired host.
    fn open_move_destinations(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_review_move_destinations() {
            return;
        }
        let (Some(scope), Some(thread)) = (self.scope.clone(), self.owner().map(str::to_owned))
        else {
            return;
        };
        self.move_destinations.open(handoff::Binding {
            scope,
            thread,
            origin: self.origin.clone(),
        });
        self.navigate(Screen::MoveDestinations, window, cx);
        destination_review::load(self, window, cx);
    }

    /// Open "Continue in…" for the selected conversation. The form records the
    /// exact scope, thread and paired host it was opened against.
    fn open_handoff(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(scope) = self.scope.clone() else {
            return;
        };
        let Some(thread) = self.owner().map(str::to_owned) else {
            return;
        };
        if self.store().is_none() {
            return;
        }
        // Keep a form that still belongs to this conversation, so going back
        // and returning does not lose a pending request, its typed text or the
        // way to a session that started meanwhile.
        let reusable = self.handoff.as_ref().is_some_and(|form| {
            handoff::keeps_form(form.done, form.started.is_some())
                && form
                    .binding
                    .is_current(Some(&scope), Some(&thread), &self.origin)
        });
        if reusable {
            self.navigate(Screen::Handoff, window, cx);
            return;
        }
        self.handoff_request
            .update(cx, |input, cx| input.set_value("", window, cx));
        let source_repo = self
            .directory
            .checkouts
            .iter()
            .find(|checkout| checkout.path == scope.project)
            .and_then(|checkout| checkout.repository.clone());
        let current_pairing = self.pairing.clone();
        let hosts = self.hosts.clone();
        let has_other_hosts = hosts
            .iter()
            .any(|host| !host.legacy && current_pairing.as_deref() != Some(host.pairing.as_str()));
        let binding = handoff::Binding {
            scope: scope.clone(),
            thread,
            origin: self.origin.clone(),
        };
        let discover_task = if let Some(repo) = source_repo.filter(|_| has_other_hosts) {
            let expected_binding = binding.clone();
            let epoch = self.pairing_epoch;
            let task = cx.background_spawn(async move {
                remote::discover_handoff_destinations(&repo, current_pairing.as_deref(), &hosts)
            });
            Some(cx.spawn_in(window, async move |this, cx| {
                let destinations = task.await;
                let _ = this.update_in(cx, |app, _, cx| {
                    if app.pairing_epoch != epoch {
                        return;
                    }
                    // Hosts in the operator's order; each host's checkouts
                    // keep their order.
                    let destinations = app
                        .arrange_by_host(destinations, |destination| destination.pairing.as_str());
                    if let Some(form) = app.handoff.as_mut()
                        && form.binding == expected_binding
                    {
                        form.discovering_hosts = false;
                        form.remote_destinations = destinations;
                        cx.notify();
                    }
                });
            }))
        } else {
            None
        };
        let discovering_hosts = discover_task.is_some();
        self.handoff = Some(HandoffForm {
            target_host: handoff::TargetHost::Current,
            remote_destinations: Vec::new(),
            discovering_hosts,
            route: handoff::default_route(&scope, &self.directory.routes),
            mode: ox_desk_core::modes::ModeRequest::Inherit,
            binding,
            request_id: None,
            remote_phase: handoff::RemotePhase::Idle,
            status: None,
            error: None,
            done: false,
            started: None,
            _discover_task: discover_task,
        });
        self.navigate(Screen::Handoff, window, cx);
    }

    /// Send the typed, host-side `StartHandoff` (same host) or cross-host
    /// `InspectHandoffTarget` → `PrepareRemoteHandoff` → `ReceiveRemoteHandoff`.
    fn start_handoff(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(form) = self.handoff.as_ref() else {
            return;
        };
        if form.request_id.is_some()
            || form.remote_phase.in_flight()
            || self.remote_handoff.is_some()
            || form.done
        {
            return;
        }
        let binding = form.binding.clone();
        let target_host = form.target_host.clone();
        let mode = form.mode;
        let Some(route) = form.route.clone() else {
            if let Some(form) = self.handoff.as_mut() {
                form.error = Some("No model route is available on this host.".into());
            }
            cx.notify();
            return;
        };
        if !binding.is_current(self.scope.as_ref(), self.owner(), &self.origin) {
            if let Some(form) = self.handoff.as_mut() {
                form.error =
                    Some("This form belongs to a conversation that is no longer selected. Open Continue in… again.".into());
            }
            cx.notify();
            return;
        }
        let request = self.handoff_request.read(cx).value().to_string();
        let source_is_yolo = self.store().is_some_and(|store| {
            store.applied_ceiling(Some(&binding.thread)) == Some(ox_desk_core::modes::Level::Yolo)
                || store
                    .displayed_access(Some(&binding.thread))
                    .is_some_and(ox_desk_core::runtime::Access::bypasses_permissions)
        });
        let available_routes = target_host.routes(&self.directory.routes).to_vec();
        let start = match handoff::start(
            &binding,
            &route,
            &available_routes,
            &request,
            mode,
            source_is_yolo,
        ) {
            Ok(start) => start,
            Err(error) => {
                if let Some(form) = self.handoff.as_mut() {
                    form.error = Some(error);
                }
                cx.notify();
                return;
            }
        };
        if let Some(dest) = target_host.remote().cloned() {
            let (Some(source_pairing), Some(source_client)) =
                (self.pairing.clone(), self.client.clone())
            else {
                if let Some(form) = self.handoff.as_mut() {
                    form.error = Some("Reconnect to the host before starting a handoff.".into());
                }
                cx.notify();
                return;
            };
            let source_scope = binding.scope.clone();
            let approval_scope = Scope {
                project: dest.project.clone(),
                route: start.route(),
            };
            let expected_binding = binding.clone();
            let phase_binding = binding.clone();
            self.remote_handoff_generation = self.remote_handoff_generation.wrapping_add(1);
            let handoff_gen = self.remote_handoff_generation;
            let dest_pairing = dest.pairing.clone();
            let dest_for_task = dest.clone();
            let approval_dest = dest.clone();
            let (phase_tx, phase_rx) = flume::unbounded();
            let task = cx.background_spawn(async move {
                remote::execute_remote_handoff(
                    source_pairing,
                    source_client,
                    source_scope,
                    start,
                    dest_for_task,
                    phase_tx,
                )
            });
            window.blur(cx);
            let phase_task = cx.spawn_in(window, async move |this, cx| {
                while let Ok(phase) = phase_rx.recv_async().await {
                    if this
                        .update_in(cx, |app, window, cx| {
                            if !app
                                .remote_handoff
                                .as_ref()
                                .is_some_and(|pending| pending.generation == handoff_gen)
                            {
                                return;
                            }
                            if let Some(form) =
                                app.handoff.as_mut().filter(|f| f.binding == phase_binding)
                                && !form.done
                            {
                                form.remote_phase = phase;
                            }
                            if phase == handoff::RemotePhase::AwaitingApproval {
                                let should_open =
                                    if let Some(pending) = app.remote_handoff.as_mut().filter(|p| {
                                        p.generation == handoff_gen && !p.awaiting_approval
                                    }) {
                                        pending.awaiting_approval = true;
                                        true
                                    } else {
                                        false
                                    };
                                if should_open {
                                    app.connect(
                                        approval_scope.clone(),
                                        SessionOpen::RemoteHandoff(RemoteHandoffOpen {
                                            pairing: approval_dest.pairing.clone(),
                                            origin: approval_dest.origin.clone(),
                                            host_id: approval_dest.host_id.clone(),
                                            thread: None,
                                        }),
                                        window,
                                        cx,
                                    );
                                }
                            }
                            cx.notify();
                        })
                        .is_err()
                    {
                        break;
                    }
                }
            });
            let remote_task = cx.spawn_in(window, async move |this, cx| {
                let result = task.await;
                let _ = this.update_in(cx, |app, window, cx| {
                    let Some(pending) = app
                        .remote_handoff
                        .take_if(|pending| pending.generation == handoff_gen)
                    else {
                        return;
                    };
                    let was_awaiting_approval = pending.awaiting_approval;
                    drop(pending);
                    match result {
                        Ok((target_scope, session, dest_broker)) => {
                            app.handoff_brokers
                                .entry(dest.pairing.clone())
                                .or_insert(dest_broker);
                            if let Some(form) = app
                                .handoff
                                .as_mut()
                                .filter(|f| f.binding == expected_binding)
                            {
                                form.remote_phase = handoff::RemotePhase::Completed;
                                form.status = Some(format!(
                                    "Continued on {} ({}).",
                                    dest.host_name,
                                    target_scope.route.label()
                                ));
                                form.done = true;
                            }
                            app.handoff_request
                                .update(cx, |input, cx| input.set_value("", window, cx));
                            if app.pairing.as_deref() == Some(dest.pairing.as_str())
                                && app.scope.as_ref() == Some(&target_scope)
                                && app.session.is_some()
                            {
                                app.open_thread(session, window, cx);
                            } else {
                                if was_awaiting_approval && app.busy {
                                    app.request = None;
                                    app.busy = false;
                                }
                                app.connect(
                                    target_scope,
                                    SessionOpen::RemoteHandoff(RemoteHandoffOpen {
                                        pairing: dest.pairing.clone(),
                                        origin: dest.origin.clone(),
                                        host_id: dest.host_id.clone(),
                                        thread: Some(session),
                                    }),
                                    window,
                                    cx,
                                );
                            }
                        }
                        Err(error) => {
                            if let Some(form) = app
                                .handoff
                                .as_mut()
                                .filter(|f| f.binding == expected_binding)
                            {
                                form.remote_phase.on_failed();
                                form.error = Some(error.to_string());
                            } else if was_awaiting_approval {
                                app.failure(error, cx);
                            }
                        }
                    }
                    cx.notify();
                });
            });
            self.remote_handoff = Some(PendingRemoteHandoff {
                generation: handoff_gen,
                dest_pairing,
                awaiting_approval: false,
                _remote_task: remote_task,
                _phase_task: phase_task,
            });
            if let Some(form) = self.handoff.as_mut() {
                form.remote_phase.begin();
                form.status = None;
                form.error = None;
            }
            cx.notify();
            return;
        }
        let Some(store) = self
            .store()
            .filter(|store| store.state() == &Connection::Ready)
        else {
            if let Some(form) = self.handoff.as_mut() {
                form.error = Some("Reconnect to the host before starting a handoff.".into());
            }
            cx.notify();
            return;
        };
        let result = store.start_replica_handoff(start);
        if let Some(form) = self.handoff.as_mut() {
            match result {
                Ok(id) => {
                    form.request_id = Some(id);
                    form.status = None;
                    form.error = None;
                    window.blur(cx);
                }
                Err(error) => form.error = Some(error.to_string()),
            }
        }
        cx.notify();
    }

    fn finish_handoff(
        &mut self,
        reply: handoff::Reply,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Someone who moved on keeps their place, and the form keeps a button
        // that opens the session.
        let watching = self.screen == Screen::Handoff
            && self.handoff.as_ref().is_some_and(|form| {
                form.binding
                    .is_current(self.scope.as_ref(), self.owner(), &self.origin)
            });
        // Opening does nothing while another one is under way; the button stays then.
        let opens =
            watching && !self.busy && self.catalog.pending().is_none() && self.client.is_some();
        let Some(form) = self.handoff.as_mut() else {
            return;
        };
        form.request_id = None;
        match reply {
            handoff::Reply::Started { scope, session } => {
                form.status = Some(format!("Continued in {}.", scope.route.label()));
                form.done = true;
                form.started = (!opens).then(|| (scope.clone(), session.clone()));
                self.handoff_request
                    .update(cx, |input, cx| input.set_value("", window, cx));
                if opens {
                    self.open_catalog_row(scope, session, window, cx);
                }
            }
            handoff::Reply::Refused(message) => form.error = Some(message),
            handoff::Reply::Unknown => {
                form.error = Some(
                    "The host did not confirm this handoff. Check the session list before trying again."
                        .into(),
                );
                form.done = true;
            }
        }
    }

    fn forget(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.interrupt_tap();
        let Some(client) = self.client.clone().filter(|_| !self.busy) else {
            return;
        };
        let Some(pairing) = self.pairing.clone() else {
            // A client without a local reference was not saved by this build.
            // Refuse rather than fall back to clearing every saved host.
            self.failure(
                io::Error::other("This host is not stored on this phone."),
                cx,
            );
            return;
        };
        // Drop the in-flight enrollment before removal. The local opt-in is
        // removed only once the credential is gone.
        #[cfg(all(target_os = "android", feature = "android-fcm"))]
        self.clear_android_alerts();
        self.busy = true;
        self.error = None;
        self.notice = None;
        window.blur(cx);
        let removed = pairing.clone();
        let task = cx.background_spawn(async move { remote::remove(client, pairing) });
        self.request = Some(cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |app, window, cx| {
                app.busy = false;
                match result {
                    Ok((next, warning)) => {
                        app.abandon_host(window, cx);
                        app._handoff_brokers_sync = None;
                        app.handoff_brokers.remove(&removed);
                        // Only this host's drafts go; the other hosts keep theirs.
                        app.inline_terminals.retain(|key, _| key.pairing != removed);
                        app.drafts.retain(|key, _| key.pairing != removed);
                        app.routines.forget_drafts(&removed);
                        let _ = DraftStorage::clear_pairing(&removed);
                        crate::launch_cache::clear_pairing(&removed);
                        app.hosts.retain(|host| host.pairing != removed);
                        app.settle_host_list_extras();
                        app.client = None;
                        app.origin.clear();
                        app.pairing = next.clone();
                        app.pair_back = None;
                        match next {
                            Some(_) => {
                                app.navigate(Screen::Hosts, window, cx);
                                app.refresh_hosts(window, cx);
                            }
                            None => app.navigate(Screen::Pair, window, cx),
                        }
                        app.error = warning;
                    }
                    Err(error) => {
                        // The pairing is still usable. Reload its alert preference
                        // instead of leaving the card in its unbound checking state.
                        #[cfg(all(target_os = "android", feature = "android-fcm"))]
                        app.bind_android_alerts(window, cx);
                        app.failure(error, cx);
                    }
                }
                #[cfg(any(
                    target_os = "ios",
                    all(target_os = "android", feature = "android-fcm")
                ))]
                app.pump_tap(window, cx);
                cx.notify();
            });
        }));
        cx.notify();
    }

    /// The user moved on by their own action; a tap still in flight loses.
    fn interrupt_tap(&mut self) {
        #[cfg(target_os = "ios")]
        push::clear_approval_notice();
        #[cfg(any(target_os = "ios", all(target_os = "android", feature = "android-fcm")))]
        {
            self.recovering_tap_startup = false;
            self.opening_cross_host_tap = false;
            self.opened_ask = None;
            self.tap.cancel();
            drop(self.tap_task.take());
        }
        #[cfg(all(target_os = "android", feature = "android-fcm"))]
        {
            self.pending_android_tap = None;
        }
    }
}

#[cfg(any(target_os = "ios", all(target_os = "android", feature = "android-fcm")))]
impl Mobile {
    /// Drop the tap in flight and every tap buffered in the push inbox.
    fn discard_taps(&mut self) {
        self.interrupt_tap();
        #[cfg(target_os = "ios")]
        let _ = push::drain_taps();
        #[cfg(all(target_os = "android", feature = "android-fcm"))]
        crate::android_fcm::discard_pending_taps();
    }

    /// Follow buffered notification taps once the pairing and host UI can take one.
    ///
    /// A tap that arrives before a host is paired stays in the bounded push
    /// inbox: this returns without sending anything.
    #[cfg(target_os = "ios")]
    fn tapped(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if (self.client.is_none() || self.screen == Screen::Pair) && !self.recovering_tap_startup {
            return;
        }
        let Some(tap) = push::drain_taps().into_iter().last() else {
            return;
        };
        self.follow_notification(
            tap.kind,
            tap.reference.as_str(),
            &tap.pairing_hint,
            tap.intent,
            window,
            cx,
        );
    }

    fn save_alert_routing_hint(&self, hint: Option<crate::approval_routing::PairingHint>) {
        if let (Some(pairing), Some(client)) = (&self.pairing, &self.client) {
            let _ = crate::credentials::save_routing_hint(pairing, client.local_pairing_id(), hint);
        }
    }

    /// Follow one typed Android launch tap through the shared tap path.
    ///
    /// A session alert is only produced for an explicit launch envelope with
    /// its exact per-pairing hint, so it takes the signed session branch. An
    /// approval keeps its existing legacy and routed behaviour.
    #[cfg(all(target_os = "android", feature = "android-fcm"))]
    fn follow_android_tap(
        &mut self,
        tap: crate::android_fcm::AlertTap,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use crate::android_fcm::{AlertTap, ApprovalDecision};

        match &tap {
            AlertTap::Approval(reference) => self.follow_notification(
                AlertKind::Approval,
                reference.as_str(),
                reference.pairing_hint(),
                match reference.decision() {
                    Some(ApprovalDecision::AllowOnce) => AlertIntent::AllowOnce,
                    Some(ApprovalDecision::Deny) => AlertIntent::Deny,
                    None => AlertIntent::Default,
                },
                window,
                cx,
            ),
            AlertTap::Session(alert) => self.follow_tap(
                AlertKind::Session,
                alert.as_str(),
                alert.pairing_hint(),
                window,
                cx,
            ),
        }
    }

    #[cfg(all(target_os = "android", feature = "android-fcm"))]
    fn follow_tap(
        &mut self,
        kind: AlertKind,
        reference: &str,
        hint: &crate::approval_routing::TapHint,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.follow_notification(kind, reference, hint, AlertIntent::Default, window, cx);
    }

    fn follow_notification(
        &mut self,
        kind: AlertKind,
        reference: &str,
        hint: &crate::approval_routing::TapHint,
        intent: AlertIntent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use crate::approval_routing::TapHint;

        let intent = if kind == AlertKind::Approval && matches!(hint, TapHint::Routed(_)) {
            intent
        } else {
            AlertIntent::Default
        };
        if self.screen == Screen::Pair && !self.recovering_tap_startup {
            return;
        }
        #[cfg(target_os = "ios")]
        push::clear_approval_notice();
        let destination = match hint {
            TapHint::Routed(hint) => match remote::ApprovalPairing::open(hint) {
                Ok(Some(destination)) => Some(destination),
                _ => return self.tap_needs_pairing(kind, cx),
            },
            TapHint::Legacy if kind == AlertKind::Approval && !self.temporary_host => None,
            _ => return self.tap_needs_pairing(kind, cx),
        };
        let client = match &destination {
            Some(destination) => destination.client.clone(),
            None => {
                let Some(client) = self.client.clone() else {
                    return self.tap_needs_pairing(kind, cx);
                };
                if !self.pairing.as_ref().is_some_and(|saved| {
                    crate::credentials::accepts_approval_tap(saved, client.local_pairing_id(), hint)
                        .unwrap_or(false)
                }) {
                    return self.tap_needs_pairing(kind, cx);
                }
                client
            }
        };
        let identity = client.local_pairing_id().to_owned();
        self.tap_again = Some(tap::Again::new(kind, reference, hint));
        let generation = self.tap.begin(reference, &identity, kind);
        self.opening_cross_host_tap = destination
            .as_ref()
            .is_some_and(|destination| !self.is_tap_host_current(destination));
        drop(self.tap_task.take());
        if !approval_ref::is_ref(reference) {
            self.tap
                .resolve(generation, &identity, tap::Lookup::Malformed);
            cx.notify();
            return;
        }
        let reference = reference.to_owned();
        if let Some(destination) = destination {
            if !destination.still_eligible() {
                return self.tap_needs_pairing(kind, cx);
            }
            let checking = destination.clone();
            let check = cx.background_spawn(async move { checking.host_confirms() });
            self.tap_task = Some(cx.spawn_in(window, async move |this, cx| {
                let status = check.await;
                let _ = this.update_in(cx, |app, window, cx| {
                    if !app.tap.bound_to(generation, &identity) {
                        return;
                    }
                    match status {
                        Ok(true) if destination.still_eligible() => {
                            app.lookup_tap(
                                (client, Some(destination)),
                                (kind, reference, intent),
                                generation,
                                window,
                                cx,
                            );
                        }
                        Ok(_) => {
                            app.tap.settle(generation, tap::Notice::ChoosePairedHost);
                            cx.notify();
                        }
                        Err(error) => app.tap_looked_up(
                            generation,
                            identity,
                            Some(destination),
                            Err(error),
                            window,
                            cx,
                        ),
                    }
                });
            }));
            cx.notify();
        } else {
            self.lookup_tap(
                (client, None),
                (kind, reference, intent),
                generation,
                window,
                cx,
            );
        }
    }

    /// Follow the alert whose host did not answer once more. It opens for
    /// review only, whatever its first tap asked for.
    fn follow_tap_again(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(again) = self.tap_again.clone() else {
            return;
        };
        self.follow_notification(
            again.kind,
            &again.reference,
            &again.hint,
            AlertIntent::Default,
            window,
            cx,
        );
        // Following it counts as the one automatic attempt.
        if let Some(next) = &mut self.tap_again {
            next.take_automatic(Some(tap::Notice::Offline));
        }
    }

    /// The host answers again: open what the user already asked for.
    fn retry_tap_when_back(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let notice = self.tap.notice();
        if self.tap.phase().is_none()
            && self
                .tap_again
                .as_mut()
                .is_some_and(|again| again.take_automatic(notice))
        {
            self.follow_tap_again(window, cx);
        }
    }

    fn tap_needs_pairing(&mut self, kind: AlertKind, cx: &mut Context<Self>) {
        self.opening_cross_host_tap = false;
        self.tap.cancel();
        drop(self.tap_task.take());
        self.tap.warn(tap::Notice::ChoosePairedHost.for_kind(kind));
        cx.notify();
    }

    fn lookup_tap(
        &mut self,
        (client, destination): (PairedClient, Option<remote::ApprovalPairing>),
        (kind, reference, intent): (AlertKind, String, AlertIntent),
        generation: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let identity = client.local_pairing_id().to_owned();
        let lookup = cx.background_spawn(async move {
            host_client::runtime()?.block_on(async {
                match kind {
                    AlertKind::Approval => Ok(match client.lookup_approval(&reference).await? {
                        ApprovalLookup::Available { scope, thread } => {
                            // The tap remains review-only unless the same signed
                            // pairing confirms the explicit notification opt-in.
                            #[cfg(all(target_os = "android", feature = "android-fcm"))]
                            let intent = if intent != AlertIntent::Default {
                                let status =
                                    crate::approval_routing::read_status(&client).await.ok();
                                tap::fcm_opted_in_intent(intent, status.as_ref())
                            } else {
                                intent
                            };
                            #[cfg(not(all(target_os = "android", feature = "android-fcm")))]
                            let intent = {
                                let preference = if intent != AlertIntent::Default {
                                    client
                                        .settings(crate::alert_settings::approval_actions_request(
                                            None,
                                        ))
                                        .await
                                        .ok()
                                } else {
                                    None
                                };
                                tap::opted_in_intent(intent, preference.as_ref())
                            };
                            Some((scope, tap::Thread::Approval(thread, intent)))
                        }
                        ApprovalLookup::Unavailable => None,
                    }),
                    AlertKind::Session => {
                        let reply = client
                            .settings(serde_json::json!({
                                "action": "lookup_session_alert",
                                "reference": reference,
                            }))
                            .await?;
                        tap::session_lookup_address(reply)
                    }
                }
            })
        });
        self.tap_task = Some(cx.spawn_in(window, async move |this, cx| {
            let result = lookup.await;
            let _ = this.update_in(cx, |app, window, cx| {
                app.tap_looked_up(generation, identity, destination, result, window, cx);
            });
        }));
        cx.notify();
    }

    fn tap_looked_up(
        &mut self,
        generation: u64,
        pairing: String,
        destination: Option<remote::ApprovalPairing>,
        result: io::Result<Option<(Scope, tap::Thread)>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let lookup = match result {
            Ok(Some((scope, thread))) => tap::Lookup::Available(TappedAlert {
                scope,
                thread,
                destination,
            }),
            Ok(None) => tap::Lookup::Unavailable,
            Err(error) if error.kind() == io::ErrorKind::InvalidInput => tap::Lookup::Malformed,
            Err(_) => tap::Lookup::Offline,
        };
        match self.tap.resolve(generation, &pairing, lookup) {
            TapResolution::Open => self.pump_tap(window, cx),
            #[cfg(any(target_os = "ios", all(target_os = "android", feature = "android-fcm")))]
            TapResolution::Settled(notice @ (tap::Notice::Gone | tap::Notice::Offline)) => {
                #[cfg(target_os = "ios")]
                crate::push::show_approval_notice(notice.text());
                #[cfg(all(target_os = "android", feature = "android-fcm"))]
                crate::android_fcm::show_approval_notice(notice.text());
            }
            _ => {}
        }
        cx.notify();
    }

    /// Open the current tap's address with one ordinary subscription.
    ///
    /// It waits while another host request is in flight, so a tap taken during
    /// launch does not race the directory load or a route the user chose.
    fn pump_tap(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy
            || (self.screen == Screen::Pair && !self.recovering_tap_startup)
            || self.catalog.pending().is_some()
        {
            return;
        }
        let Some((generation, target)) = self.tap.target() else {
            return;
        };
        let identity = target
            .destination
            .as_ref()
            .map(|destination| destination.identity.as_str())
            .or_else(|| self.client.as_ref().map(PairedClient::local_pairing_id));
        if !identity.is_some_and(|identity| self.tap.bound_to(generation, identity)) {
            return;
        }
        if target
            .destination
            .as_ref()
            .is_some_and(|destination| !destination.still_eligible())
        {
            self.tap.settle(generation, tap::Notice::ChoosePairedHost);
            cx.notify();
            return;
        }
        let same_host = target
            .destination
            .as_ref()
            .is_none_or(|destination| self.is_tap_host_current(destination));
        let same_scope = same_host && self.scope.as_ref() == Some(&target.scope);
        let state = self.store().map(Store::state);
        if matches!(target.thread, tap::Thread::Session(_)) {
            self.subscribe_tap(generation, target, window, cx);
            return;
        }
        match self.tap.phase() {
            // Only a store whose snapshot has been applied can answer for the
            // live ask. A store that is still connecting waits for its event
            // drain to call this again.
            Some(TapPhase::Resolved) if same_scope && state == Some(&Connection::Ready) => {
                self.open_tap(generation, target, window, cx)
            }
            Some(TapPhase::Resolved) if same_scope && state == Some(&Connection::Connecting) => {}
            Some(TapPhase::Resolved) => {
                self.subscribe_tap(generation, target, window, cx);
            }
            _ => {}
        }
    }

    fn is_tap_host_current(&self, destination: &remote::ApprovalPairing) -> bool {
        self.pairing.as_deref() == Some(&destination.pairing)
            && self
                .client
                .as_ref()
                .is_some_and(|client| client.local_pairing_id() == destination.identity)
    }

    fn open_tap(
        &mut self,
        generation: u64,
        target: TappedAlert,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.tap.advance(generation, TapPhase::Verifying) {
            self.open_tapped(generation, target, window, cx);
        }
    }

    fn subscribe_tap(
        &mut self,
        generation: u64,
        target: TappedAlert,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.tap.phase() == Some(TapPhase::Resolved)
            && self.tap.advance(generation, TapPhase::Subscribing)
        {
            let scope = target.scope;
            self.connect(
                scope,
                SessionOpen::Tap {
                    generation,
                    thread: target.thread,
                    destination: target.destination.map(Box::new),
                },
                window,
                cx,
            );
        }
    }

    /// Show the tapped approval only when the live token hashes to its reference.
    ///
    /// The thread's ask is checked before the selection or the composer moves,
    /// so an expired tap leaves the current screen and draft exactly as they
    /// were. A default tap opens the approval for review.
    fn open_tapped(
        &mut self,
        generation: u64,
        target: TappedAlert,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let tap::Thread::Approval(thread, intent) = target.thread else {
            return;
        };
        let Some(reference) = self.tap.reference(generation) else {
            return;
        };
        let live = self
            .store()
            .and_then(|store| tap::replica_ask(store, thread.as_deref(), reference));
        let reference = live.as_ref().and_then(tap::OpenAsk::reference);
        match (self.tap.confirm(generation, reference.as_deref()), live) {
            (Some(true), Some(ask)) => {
                if let Some(destination) = &target.destination {
                    self.bind_tapped_alerts(&destination.identity);
                }
                self.show_tapped(thread, ask, intent, window, cx);
            }
            _ => cx.notify(),
        }
    }

    /// Navigate to an approval already checked against its live token.
    fn show_tapped(
        &mut self,
        thread: Option<String>,
        ask: tap::OpenAsk,
        intent: AlertIntent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        #[cfg(target_os = "android")]
        self.clear_native_transcript_entry();
        if let Some(thread) = thread {
            self.creating = false;
            let selected = self
                .store_mut()
                .is_some_and(|store| store.dispatch(Action::SelectThread(thread)).is_ok());
            if !selected {
                self.tap.warn(tap::Notice::Unreachable);
                cx.notify();
                return;
            }
        } else {
            // A YOLO-style ask for a session that does not exist yet is
            // addressed by its scope alone; it lives on the new-conversation
            // owner, so no thread is selected.
            self.begin_new_draft();
        }
        self.navigate(Screen::Conversation, window, cx);
        // The rendered store must still hold the same live token and owner.
        let decision = self
            .store()
            .filter(|store| store.state() == &Connection::Ready)
            .and_then(|store| ask.decision(store, self.owner(), intent));
        // Local dispatch can succeed before the host sees the decision. Keep
        // the pinned request until the host removes it, so it can be retried.
        self.opened_ask = Some(tap::OpenedAsk::Live(ask));
        if let Some(decision) = decision
            && self.action(decision, window, cx)
        {
            self.notice = Some(match intent {
                AlertIntent::AllowOnce => "Approval sent.".into(),
                AlertIntent::Deny => "Denial sent.".into(),
                AlertIntent::Default => unreachable!("a default tap cannot send a decision"),
            });
        }
        self.refresh_conversation(window, cx);
        cx.notify();
    }
}

thread_local! {
    static KEYBOARD_ROOT_FOCUS: std::cell::RefCell<Option<gpui::FocusHandle>> =
        const { std::cell::RefCell::new(None) };
    static KEYBOARD_GENERATION: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    static KEYBOARD_TYPE: std::cell::Cell<KeyboardType> =
        const { std::cell::Cell::new(KeyboardType::Default) };
}

/// The room an Android window has beside its system bars and the keyboard.
#[cfg(target_os = "android")]
pub(crate) fn android_room(window: &Window, keyboard_px: i32) -> Room {
    let size = window.viewport_size();
    let bars = window.insets().effective();
    let open = crate::screen_insets::android(window, keyboard_px);
    Room::new(
        f32::from(size.width - bars.left - bars.right),
        f32::from(size.height - bars.top - bars.bottom),
        f32::from(open.bottom - bars.bottom),
    )
}

fn next_keyboard_generation() -> u64 {
    KEYBOARD_GENERATION.with(|generation| {
        let next = generation.get().wrapping_add(1);
        generation.set(next);
        next
    })
}

fn keyboard_generation() -> u64 {
    KEYBOARD_GENERATION.with(std::cell::Cell::get)
}

fn any_field_focused(window: &Window, cx: &App) -> bool {
    window.focused(cx).is_some_and(|focused| {
        KEYBOARD_ROOT_FOCUS.with(|root| root.borrow().as_ref() != Some(&focused))
    })
}

pub(crate) fn show_keyboard() {
    show_keyboard_for(KeyboardType::Default);
}

/// Bring back the keyboard of the field that already has focus.
pub(crate) fn reopen_keyboard() {
    show_keyboard_for(KEYBOARD_TYPE.with(std::cell::Cell::get));
}

fn show_keyboard_for(kind: KeyboardType) {
    next_keyboard_generation();
    let previous = KEYBOARD_TYPE.with(|current| current.replace(kind));
    gpui_mobile::show_keyboard_with_type(kind);
    #[cfg(target_os = "ios")]
    if previous != kind {
        unsafe extern "C" {
            fn ox_ios_reload_keyboard();
        }
        // Every field shares one UIKit view. While it stays the first
        // responder, UIKit keeps the previous field's keys until told.
        unsafe { ox_ios_reload_keyboard() };
    }
    #[cfg(not(target_os = "ios"))]
    let _ = previous;
}

#[cfg(target_os = "ios")]
pub(crate) fn begin_native_editing() {
    ios_keyboard::begin_editing();
}

#[cfg(target_os = "ios")]
pub(crate) fn end_native_editing() {
    ios_keyboard::end_editing();
}

pub(crate) fn hide_keyboard_now() {
    next_keyboard_generation();
    gpui_mobile::hide_keyboard();
}

/// Hide the software keyboard once the current focus update settles, unless
/// another text field took focus or a newer `show_keyboard` call superseded it.
pub(crate) fn hide_keyboard_on_blur(window: &mut Window, cx: &mut App) {
    let generation = keyboard_generation();
    window.defer(cx, move |window, cx| {
        let same_generation = keyboard_generation() == generation;
        if crate::keyboard_dismiss::should_hide_on_blur(
            same_generation,
            any_field_focused(window, cx),
        ) {
            gpui_mobile::hide_keyboard();
        }
    });
}

pub(crate) fn keyboard(event: &InputEvent, window: &mut Window, cx: &mut App) {
    keyboard_for(KeyboardType::Default, event, window, cx);
}

/// [`keyboard`] for a field whose content has a keyboard of its own, such as a
/// number or an address.
pub(crate) fn keyboard_for(
    kind: KeyboardType,
    event: &InputEvent,
    window: &mut Window,
    cx: &mut App,
) {
    match event {
        InputEvent::Focus => show_keyboard_for(kind),
        InputEvent::Blur => hide_keyboard_on_blur(window, cx),
        _ => {}
    }
}

pub(crate) fn button(id: impl Into<gpui::ElementId>, label: impl Into<SharedString>) -> Button {
    Button::new(id)
        .label(label)
        .h(px(arcade::TOUCH_TARGET))
        .min_h(px(arcade::TOUCH_TARGET))
        .flex_shrink_0()
}

pub(crate) fn column() -> gpui::Div {
    div().flex().flex_col().flex_shrink_0().min_h_0().gap_2()
}

pub(crate) fn scroll(id: &'static str) -> gpui::Stateful<gpui::Div> {
    scroll_rows::across_gutters(column().id(id).flex_1().overflow_y_scroll())
}

/// Whether the phone itself is in dark appearance right now.
#[cfg(target_os = "android")]
fn platform_is_dark() -> bool {
    // The pinned Android platform starts its window at Light and only learns
    // the night-mode configuration after a config change, so ask the system.
    gpui_mobile::android::jni::query_night_mode_via_jni()
}

#[cfg(target_os = "ios")]
fn platform_is_dark() -> bool {
    ios_appearance::system_is_dark()
}

/// The native composer's keyboard, put away by a pan over GPUI content.
#[cfg(target_os = "ios")]
mod ios_keyboard {
    unsafe extern "C" {
        fn ox_ios_composer_end_editing();
        fn ox_ios_composer_begin_editing();
    }

    pub(super) fn begin_editing() {
        // The composer may only be shown by this turn's render, so UIKit
        // takes the keyboard once both have happened.
        unsafe { ox_ios_composer_begin_editing() }
    }

    pub(super) fn end_editing() {
        // UIKit ends editing on its own next turn; a composer that is not
        // editing ignores it.
        unsafe { ox_ios_composer_end_editing() }
    }
}

/// The UIKit surfaces behind the GPUI view: the window's interface style and
/// the native composer's keyboard. Both use system colours, so they need the
/// same choice the GPUI theme uses to stay legible.
#[cfg(target_os = "ios")]
mod ios_appearance {
    use std::sync::Mutex;

    unsafe extern "C" {
        /// UIKit's `UIUserInterfaceStyle`: 0 follows the system, 1 light, 2 dark.
        fn ox_ios_set_appearance(style: i32);
        /// The same value for the native composer's editor and keyboard.
        fn ox_ios_composer_set_appearance(style: i32);
        /// `TextSize` for the native composer: 0 default, 1 larger, 2 largest.
        fn ox_ios_composer_set_text_size(size: i32);
        fn ox_ios_system_is_dark() -> bool;
    }

    /// The latest subscriber, woken by the UIKit trait handler. Only one view
    /// exists, so a new subscriber replaces the previous one.
    static CHANGES: Mutex<Option<flume::Sender<()>>> = Mutex::new(None);

    /// Starts listening before the first frame, so a change that lands during
    /// launch is still read once the app is up.
    pub(super) fn watch() -> flume::Receiver<()> {
        let (sender, receiver) = flume::unbounded();
        *CHANGES
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(sender);
        receiver
    }

    /// UIKit reports the phone's new light or dark appearance on the main
    /// thread. Sending wakes the GPUI task, which re-reads the phone setting
    /// on its own turn instead of running inside UIKit's trait change.
    #[unsafe(no_mangle)]
    extern "C" fn ox_mobile_appearance_changed() {
        let changes = CHANGES
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(changes) = changes.as_ref() {
            let _ = changes.send(());
        }
    }

    pub(super) fn apply(style: i32) {
        // GPUI renders on the UIKit main thread, and the launch path needs the
        // value before the first frame, so this is not deferred.
        unsafe {
            ox_ios_set_appearance(style);
            ox_ios_composer_set_appearance(style);
        }
    }

    pub(super) fn apply_text_size(size: super::TextSize) {
        unsafe { ox_ios_composer_set_text_size(size as i32) };
    }

    pub(super) fn system_is_dark() -> bool {
        // Read `UIScreen` rather than the window: the window inherits the
        // override above, while the screen keeps reporting the phone's own
        // setting. The GPUI view is also not in the window hierarchy yet when
        // the stored choice is applied during launch.
        unsafe { ox_ios_system_is_dark() }
    }
}

#[cfg(target_os = "android")]
fn set_android_system_chrome(cx: &mut Context<Mobile>, dark: bool) {
    use gpui_mobile::{StatusBarContentStyle, SystemChromeStyle};

    let color = Palette::get(cx).nav;
    gpui_mobile::set_system_chrome(&SystemChromeStyle {
        status_bar_color: Some(color),
        status_bar_style: if dark {
            StatusBarContentStyle::Light
        } else {
            StatusBarContentStyle::Dark
        },
        navigation_bar_color: Some(color),
    });
}

fn key_transfer_section(title: &str, cx: &mut Context<Mobile>) -> gpui::Div {
    arcade::section_rule(Palette::get(cx), title.to_uppercase(), cx)
}

fn key_transfer_row(
    index: usize,
    row: &key_transfer::Row,
    chosen: bool,
    disabled: bool,
    cx: &mut Context<Mobile>,
) -> impl IntoElement {
    let palette = Palette::get(cx);
    let selection = row.selection();
    let interactive = !disabled && row.available;
    let card_selection = selection.clone();
    let mut card = arcade::tappable_card(("key-transfer-card", index), palette, chosen)
        .gap(px(4.))
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap_2()
                .min_h(px(arcade::TOUCH_TARGET))
                .child(
                    Checkbox::new(("key-transfer-row", index))
                        .label(row.label())
                        .checked(chosen)
                        .disabled(!interactive)
                        .on_change(cx.listener(move |app, checked: &bool, _, cx| {
                            cx.stop_propagation();
                            arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                            app.set_key_transfer_choice(selection.clone(), *checked, cx);
                        })),
                )
                .when(!row.available, |header| {
                    header.child(arcade::status_pill(palette, Tone::Error, "UNAVAILABLE", cx))
                }),
        )
        .child(
            div()
                .min_w_0()
                .truncate()
                .font_family(cx.theme().mono_font_family.clone())
                .text_xs()
                .text_color(rgb(palette.muted))
                .child(row.key.scope.clone()),
        )
        .child(
            div()
                .text_xs()
                .text_color(rgb(palette.muted))
                .child(row.status.clone()),
        );
    if interactive {
        card = card.on_click(cx.listener(move |app, _, _, cx| {
            arcade::haptics::trigger(arcade::haptics::Haptic::Light);
            app.set_key_transfer_choice(card_selection.clone(), !chosen, cx);
        }));
    }
    card
}

async fn fetch_destinations(client: PairedClient) -> io::Result<Vec<key_transfer::Destination>> {
    let request =
        serde_json::to_value(key_transfer::Request::KeyDestinations).map_err(io::Error::other)?;
    let reply = client.settings(request).await?;
    let reply: key_transfer::Destinations =
        serde_json::from_value(reply).map_err(io::Error::other)?;
    Ok(reply.hosts)
}

async fn fetch_review(client: PairedClient, host: String) -> io::Result<key_transfer::Review> {
    let request = serde_json::to_value(key_transfer::Request::ReviewKeyTransfer { host })
        .map_err(io::Error::other)?;
    let reply = client.settings(request).await?;
    serde_json::from_value(reply).map_err(io::Error::other)
}

/// Send exactly the request the reviewed rows produced. The paired client
/// retries only a host-busy refusal, which the host returns before the action
/// runs; a timeout or closed connection is returned to the screen and never
/// replayed here.
async fn send_review(
    client: PairedClient,
    request: key_transfer::Request,
) -> io::Result<key_transfer::Receipt> {
    let request = serde_json::to_value(request).map_err(io::Error::other)?;
    let reply = client.settings(request).await?;
    serde_json::from_value(reply).map_err(io::Error::other)
}

impl Render for Mobile {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.watch_guide(window, cx);
        self.sync_inline_terminal(window, cx);
        self.drive_recovery(window, cx);
        self.drive_catalog(window, cx);
        let protocol_card = self.protocol_card(window, cx);
        #[cfg(target_os = "ios")]
        self.follow_delivered_alerts();
        let restoring_session = matches!(self.screen, Screen::Sessions | Screen::Conversation)
            && self.recovery.in_progress();
        #[cfg(target_os = "ios")]
        self.sync_native_composer(cx);
        #[cfg(target_os = "android")]
        {
            self.sync_native_transcript_entry();
            self.publish_native_transcript();
        }

        let title = match self.screen {
            Screen::Usage => "Usage",
            Screen::SessionDetails => "Session details",
            Screen::Model => "Conversation model",
            Screen::Pair => "OX Mobile",
            Screen::FindTranscript => "Find in conversation",
            Screen::Appearance => "Appearance",
            Screen::TextSize => "Text size",
            Screen::EnterKey => "Hardware Enter key",
            Screen::AllHosts => "All hosts overview",
            Screen::Projects if self.all_hosts_selected() => "All hosts",
            Screen::Projects => "Home",
            Screen::Project => "Project",
            Screen::NewProject => "New project",
            Screen::AddToProject => "Add to project",
            Screen::Hosts => "Hosts",
            Screen::Folders => "Choose a folder",
            Screen::Routes => self.route_pick.title(),
            Screen::ProjectMemory => "OX Memory",
            Screen::Routines => self.routines.title(),
            Screen::Catalog => "Activity",
            Screen::Sessions => "Sessions",
            Screen::Conversation => self
                .owner()
                .and_then(|id| {
                    self.store()?
                        .threads()
                        .iter()
                        .find(|thread| thread.id == id)
                        .map(|thread| thread.title())
                })
                .filter(|title| !title.trim().is_empty())
                .unwrap_or("New conversation"),
            Screen::TurnReview => "Changes & plan",
            Screen::StarredModels => "Starred models",
            Screen::Terminal => self
                .host_terminal
                .as_ref()
                .map_or("Terminal", |terminal| terminal.read(cx).header_title()),
            Screen::WorkerLaunch => "Start worker",
            Screen::Handoff => "Continue in…",
            Screen::MoveDestinations => "Move destinations",
            Screen::WorkerLinks => "Worker links",
            Screen::LinkedWorkers => "Workers",
            Screen::Settings => "Settings",
            Screen::Connection => "Host connection",
            Screen::ChatGpt => "Sign in to ChatGPT",
            Screen::KeyTransfer => "Send API keys",
            Screen::Devices => "Paired devices",
            Screen::Updates => "Host updates",
            Screen::HostDetails => "Host details",
            Screen::AgentsSessions => "Agents & sessions",
            Screen::AdvancedConfiguration => "Advanced configuration",
            Screen::Running => "Running processes",
            Screen::Claude => "Sign in to Claude Code",
            Screen::Antigravity => "Sign in to Antigravity",
            Screen::Providers => "Providers",
            Screen::InputTest => "Input test",
            Screen::ArcadeGallery => self
                .gallery_scene
                .map_or("OX Arcade", arcade::gallery::GalleryScene::title),
            Screen::ProviderKeys => "API keys",
            Screen::WebSearch => "Web search",
            Screen::About => "About OX Mobile",
        }
        .to_owned();
        let title = if self.screen == Screen::Projects
            && !self.all_hosts_selected()
            && !self.directory.support.scratch
            && !self.directory.support.projects
        {
            self.home_host_name()
        } else {
            title
        };
        let error_location = format!("Mobile → {title}");
        let back = self.screen_back(cx);
        let room = self.room(window);
        // The terminal uses every column it can get.
        let gutter = if self.screen == Screen::Terminal {
            0.
        } else {
            room.gutter
        };
        scroll_rows::set_gutter(gutter);
        #[cfg(target_os = "android")]
        if self.composer_lines != room.composer_lines() {
            self.composer_lines = room.composer_lines();
            let (least, most) = self.composer_lines;
            self.composer
                .update(cx, |composer, cx| composer.set_auto_grow(least, most, cx));
        }
        let keyboard_done = self.keyboard_done_offered(window, cx);
        #[cfg(target_os = "android")]
        crate::android_back::set_enabled(self.back_step(cx).is_some(), cx);
        let palette = Palette::get(cx);
        let mut activity = match self.screen {
            _ if restoring_session => Some((Scene::Loading, 0)),
            Screen::Conversation => self
                .owner()
                .and_then(|id| scene::live_for_thread(self.store()?, id)),
            Screen::ArcadeGallery
                if self.gallery_scene == Some(arcade::gallery::GalleryScene::Conversation) =>
            {
                Some((Scene::Waiting, 0))
            }
            Screen::Pair => Some((Scene::Loading, 0)),
            // The saved-copy line already says what Home is waiting for.
            Screen::Projects
                if self.projects_ui.saved_at().is_some()
                    && !self.navigation_locked
                    && self.catalog.pending().is_none() =>
            {
                None
            }
            _ if self.busy => Some((Scene::Loading, 0)),
            _ => None,
        };
        // A turn that leaves the active slot plays its one-shot finale. The
        // state machine tracks the last turn per thread, so switching
        // conversations never shows another thread's finale, and it seeds
        // every replay so two Done finales both animate and both finish.
        if self.screen == Screen::Conversation
            && !self.busy
            && !self.creating
            && let Some(session) = &self.session
            && let Some(id) = session.store.selected()
        {
            let transcript = session.store.transcript(id);
            let result = session.store.last_result(id);
            let mut finale = self.finale.observe(
                id,
                transcript.and_then(Transcript::active_turn),
                result,
                palette.motion,
            );
            if let Some((scene, seed)) = finale
                && seed != self.last_finale_haptic_seed
            {
                self.last_finale_haptic_seed = seed;
                if scene.is_success() {
                    arcade::haptics::trigger(arcade::haptics::Haptic::Success);
                    if let (Some(transcript), Some(result)) = (transcript, result) {
                        self.finale
                            .celebrate(activity::finale_for(transcript, &result.turn));
                        finale = self.finale.shown();
                    }
                } else if scene == Scene::GameOver {
                    arcade::haptics::trigger(arcade::haptics::Haptic::Error);
                }
            }
            if activity.is_none() {
                activity = finale;
            }
        } else {
            self.finale.clear();
        }
        if let Some((scene, seed)) = activity {
            let needs_update = {
                let current = self.arcade_runner.read(cx);
                current.scene != scene || current.seed != seed
            };
            if needs_update {
                self.arcade_runner
                    .update(cx, |runner, cx| runner.set_scene(scene, seed, cx));
            }
        }
        // Pair already showcases the full-size OX marquee in its hero card;
        // show the compact cabinet marquee on the Projects root header.
        let show_header_settings =
            self.screen == Screen::Projects && self.client.is_none() && !self.overview.fixture;
        let home_controls = self.screen == Screen::Projects && !show_header_settings;
        let show_marquee = self.screen == Screen::Projects
            || (self.screen == Screen::ArcadeGallery
                && self.gallery_scene == Some(arcade::gallery::GalleryScene::Projects));
        // Give large titles their own row when navigation controls share a narrow header.
        let narrow_large_text = window.viewport_size().width < px(380.)
            && cx.theme().font_size >= px(TextSize::Largest.base_font_px());
        let separate_title = narrow_large_text && (show_marquee || back.is_some());
        // A second header line, unless the terminal needs its height.
        let terminal_context = self
            .host_terminal
            .as_ref()
            .filter(|_| {
                self.screen == Screen::Terminal && self.height_above_keyboard(window) >= px(480.)
            })
            .and_then(|terminal| terminal.read(cx).header_context());
        let opens_tools =
            self.screen == Screen::Conversation && self.owner().is_some() && !self.creating;
        let title = div()
            .id("screen-title")
            .min_w_0()
            .text_lg()
            .font_weight(gpui::FontWeight::SEMIBOLD)
            .text_color(rgb(palette.fg))
            .when(opens_tools, |view| {
                view.py(px(8.))
                    .role(gpui::Role::Button)
                    .aria_label(format!("{title}. Show tools"))
                    .active(move |view| view.text_color(rgb(palette.accent)))
                    .on_click(cx.listener(|app, _, window, cx| {
                        app.toggle_conversation_tools(window, cx);
                    }))
            })
            .child(title)
            .when_some(terminal_context, |title, context| {
                title.child(
                    div()
                        .truncate()
                        .text_xs()
                        .font_weight(gpui::FontWeight::NORMAL)
                        .text_color(rgb(palette.muted))
                        .child(context),
                )
            });
        let (inline_title, below_controls) = if separate_title {
            (None, Some(title))
        } else {
            let title = title
                .flex_1()
                .when(!narrow_large_text, |title| title.truncate());
            (Some(title), None)
        };
        // Spend only the existing status slot. At large type or in a cramped
        // keyboard layout, leave that slot to the conversation status.
        let now = Instant::now();
        let rate_width = cx.theme().font_size * 5.2;
        let status_width = window.viewport_size().width * 0.40;
        let output_rate = (self.screen == Screen::Conversation
            && !restoring_session
            && !self.recovery.detached()
            && !room.slim
            && self.cabinet.is_none()
            && window.is_window_active()
            && status_width >= rate_width + px(52.)
            && matches!(activity, Some((Scene::Typing, _))))
        .then(|| self.store()?.output_rate(self.owner()?, now))
        .flatten();
        if let Some((_, expires)) = output_rate {
            if self.output_rate_expiry.is_none() {
                self.output_rate_expiry = Some(cx.spawn(async move |this, cx| {
                    cx.background_executor()
                        .timer(expires.saturating_duration_since(now))
                        .await;
                    let _ = this.update(cx, |app, cx| {
                        app.output_rate_expiry = None;
                        cx.notify();
                    });
                }));
            }
        } else {
            self.output_rate_expiry = None;
        }
        let conversation_state =
            (self.screen == Screen::Conversation && !restoring_session).then(|| {
                let owner = self.owner();
                let store = self.store();
                let transcript = owner.and_then(|id| store?.transcript(id));
                let has_ask = self.ask().is_some();
                let active_turn = transcript.and_then(Transcript::active_turn).is_some();
                let last_result = owner.and_then(|id| store?.last_result(id));
                let ended = scene::turn_ended(
                    last_result,
                    transcript.is_some_and(|t| t.error().is_some() || t.interrupted()),
                ) || store.is_some_and(|store| {
                    matches!(
                        store.state(),
                        Connection::Closed(_) | Connection::SignInRequired
                    )
                });
                // Without a link nothing is known to have ended.
                let link_status = if self.recovery.detached() {
                    Some("OFFLINE")
                } else {
                    owner
                        .and_then(|id| store?.stop_state(id))
                        .filter(|stop| *stop == StopState::Sent && !has_ask)
                        .map(|_| "STOPPING")
                };
                let status =
                    link_status.unwrap_or_else(|| scene::status_label(has_ask, active_turn, ended));
                let status_tone = match status {
                    "NEEDS YOU" => Tone::Warning,
                    "LIVE" => Tone::Success,
                    "ENDED" => Tone::Error,
                    _ => Tone::Muted,
                };
                let label = if has_ask || link_status.is_some() {
                    status
                } else {
                    activity.map_or(status, |(scene, _)| scene.label())
                };
                div()
                    .flex()
                    .items_center()
                    .gap(px(4.))
                    .max_w(relative(0.40))
                    .when_some(activity, |row, _| row.child(self.arcade_runner.clone()))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(rgb(status_tone.color(palette)))
                            .when_some(output_rate, |status, (estimate, _)| {
                                status
                                    .w(rate_width)
                                    .text_right()
                                    .font_family(cx.theme().mono_font_family.clone())
                                    .child(
                                        div()
                                            .id("live-output-rate")
                                            .role(gpui::Role::Label)
                                            .aria_label(estimate.accessible_label())
                                            .child(estimate.label()),
                                    )
                            })
                            .when(output_rate.is_none(), |status| status.child(label)),
                    )
            });
        // The terminal's connection state and menu sit in the header, so the
        // terminal screen keeps the rest of the height.
        let terminal_controls = self
            .host_terminal
            .clone()
            .filter(|_| self.screen == Screen::Terminal)
            .map(|terminal| {
                terminal.update(cx, |terminal, cx| {
                    terminal.header_controls(cx).into_any_element()
                })
            });
        let back_locked = self.navigation_locked;
        let header = div()
            .flex()
            .min_h(px(arcade::TOUCH_TARGET))
            .justify_between()
            .items_center()
            .gap_2()
            .when(back.is_some(), |header| {
                header.child(
                    button("back", "Back")
                        .when(
                            matches!(self.screen, Screen::Conversation | Screen::Terminal),
                            |back| back.ghost(),
                        )
                        // A switch or pairing request is already in flight; its
                        // reply owns this screen, so Back waits for it.
                        .disabled(back_locked)
                        .on_click(cx.listener(|app, _, window, cx| {
                            arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                            app.go_back(window, cx);
                        })),
                )
            })
            .when(show_marquee, |header| {
                let shimmer = self.marquee_egg.is_shimmering(std::time::Instant::now());
                header.child(
                    div()
                        .id("home-arcade-marquee")
                        .min_h(px(arcade::TOUCH_TARGET))
                        .flex()
                        .items_center()
                        .on_click(cx.listener(|app, _, window, cx| {
                            app.tap_home_marquee(window, cx);
                        }))
                        .child(arcade::marquee(palette, shimmer, true)),
                )
            })
            .children(inline_title)
            .when(home_controls, |header| {
                let more = self.overview.more_open;
                header
                    .when(self.overview.prefs.scene(), |header| {
                        header
                            .child(
                                button("home-pocket-game", "")
                                    .ghost()
                                    .w(px(arcade::TOUCH_TARGET))
                                    .px_0()
                                    .accessibility_label("Play Ox Jump")
                                    .child(arcade::home_scene::mascot(palette, self.overview.hunt))
                                    .on_click(cx.listener(|app, _, window, cx| {
                                        app.open_pocket_cabinet(
                                            Some(CartridgeGame::OxJump),
                                            window,
                                            cx,
                                        );
                                    })),
                            )
                            .child(
                                button("hide-home-scene", "Hide")
                                    .ghost()
                                    .accessibility_label("Hide the arcade scene")
                                    .on_click(
                                        cx.listener(|app, _, _, cx| app.toggle_home_scene(cx)),
                                    ),
                            )
                    })
                    .child(
                        button("home-more", if more { "Close" } else { "More" })
                            .ghost()
                            .accessibility_label(if more {
                                "Close Home actions"
                            } else {
                                "More Home actions"
                            })
                            .on_click(cx.listener(|app, _, window, cx| {
                                arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                                app.overview.more_open = !app.overview.more_open;
                                if app.overview.more_open {
                                    window.blur(cx);
                                    app.reveal_home_header();
                                }
                                cx.notify();
                            })),
                    )
            })
            .children(conversation_state)
            .children(terminal_controls)
            // With little height left the header carries Done, not a second bar.
            .when(keyboard_done && room.slim, |header| {
                header.child(Self::keyboard_done_button(cx))
            })
            .when(show_header_settings, |header| {
                let settings =
                    button("settings", "Settings").on_click(cx.listener(|app, _, window, cx| {
                        app.reset_settings_scroll();
                        app.navigate(Screen::Settings, window, cx);
                    }));
                #[cfg(all(target_os = "ios", target_abi = "sim"))]
                if self.settings_test {
                    return header.child(Self::settings_test_button(settings, cx));
                }
                header.child(settings)
            });
        let body: AnyElement = match self.screen {
            _ if self.showing_review_sheet() => self.review_overlay(cx),
            Screen::Usage => usage::screen(self, cx).into_any_element(),
            Screen::SessionDetails => session_details::screen(self, cx).into_any_element(),
            Screen::Model => model_picker::screen(self, cx).into_any_element(),
            Screen::Pair if self.booting => self.booting_screen(cx).into_any_element(),
            Screen::Pair => self.pair_screen(cx).into_any_element(),
            Screen::Appearance => self.appearance_screen(cx).into_any_element(),
            Screen::TextSize => self.text_size_screen(cx).into_any_element(),
            Screen::EnterKey => self.enter_key_screen(cx).into_any_element(),
            Screen::AllHosts => self.all_hosts_screen(cx).into_any_element(),
            Screen::Projects => self.home_screen(window, cx).into_any_element(),
            Screen::Project => self.project_screen(cx).into_any_element(),
            Screen::NewProject => self.new_project_screen(cx).into_any_element(),
            Screen::AddToProject => self.add_to_project_screen(cx).into_any_element(),
            Screen::Hosts => self.hosts_screen(cx).into_any_element(),
            Screen::Folders => self.folders_screen(cx).into_any_element(),
            Screen::Routes => self.routes_screen(cx).into_any_element(),
            Screen::ProjectMemory => self.project_memory_screen(cx).into_any_element(),
            Screen::Routines => self.routines_screen(cx).into_any_element(),
            Screen::Catalog => self
                .catalog
                .screen(
                    self.directory.defined.as_deref(),
                    self.projects_ui.history(),
                    cx,
                )
                .into_any_element(),
            Screen::Sessions => {
                let visible = self.visible_approval();
                let full_approval = visible.is_some_and(|ask| !self.is_dismissed_secret_ask(ask));
                let approval = visible.map(|ask| self.approval(ask, window, cx).into_any_element());
                // A short screen shows an active approval sheet alone, then the list.
                let list = !full_approval || !room.short;
                column()
                    .size_full()
                    .children(approval)
                    .when(list, |view| view.child(self.sessions_screen(cx)))
                    .into_any_element()
            }
            Screen::Conversation => self.conversation(window, cx).into_any_element(),
            Screen::TurnReview => self.turn_review_screen(cx).into_any_element(),
            Screen::StarredModels => self
                .starred_models
                .clone()
                .map_or_else(|| div().into_any_element(), IntoElement::into_any_element),
            Screen::FindTranscript => self.find_transcript_screen(cx).into_any_element(),
            Screen::Terminal if self.host_terminal_back == Screen::Conversation => column()
                .size_full()
                .child(
                    button("terminal-add-output", "Add to composer")
                        .min_h(px(arcade::TOUCH_TARGET))
                        .on_click(cx.listener(|app, _, w, cx| {
                            if let Some(excerpt) = app
                                .host_terminal
                                .as_ref()
                                .and_then(|t| t.read(cx).composer_excerpt())
                            {
                                app.add_context(
                                    ox_desk_core::mentions::ComposerContext::TerminalExcerpt {
                                        command: None,
                                        excerpt,
                                        exit_code: None,
                                    },
                                    cx,
                                );
                                app.navigate(Screen::Conversation, w, cx);
                            } else {
                                app.error =
                                    Some("Select terminal text or finish a command first.".into());
                                cx.notify();
                            }
                        })),
                )
                .child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .children(self.host_terminal.clone()),
                )
                .into_any_element(),
            Screen::Terminal => self
                .host_terminal
                .clone()
                .map_or_else(|| div().into_any_element(), IntoElement::into_any_element),
            Screen::WorkerLaunch => self.worker_launch_screen(cx).into_any_element(),
            Screen::Handoff => self.handoff_screen(cx).into_any_element(),
            Screen::MoveDestinations => destination_review::screen(self, cx).into_any_element(),
            Screen::WorkerLinks => self
                .worker_links
                .clone()
                .map_or_else(|| div().into_any_element(), IntoElement::into_any_element),
            Screen::LinkedWorkers => self.linked_workers_screen(cx).into_any_element(),
            Screen::Settings => self.settings_screen(cx).into_any_element(),
            Screen::Connection => host_connection::screen(self, cx).into_any_element(),
            Screen::ChatGpt => self.chatgpt_screen(cx).into_any_element(),
            Screen::KeyTransfer => self.key_transfer_screen(cx).into_any_element(),
            Screen::Devices => devices::screen(self, cx).into_any_element(),
            Screen::Updates => updates::screen(self, cx).into_any_element(),
            Screen::HostDetails => host_details::screen(self, cx).into_any_element(),
            Screen::AgentsSessions => host_details::sessions_screen(self, cx).into_any_element(),
            Screen::About => about::screen(self, cx).into_any_element(),
            Screen::AdvancedConfiguration => self
                .advanced_configuration
                .clone()
                .map_or_else(|| div().into_any_element(), IntoElement::into_any_element),
            Screen::Running => running::screen(self, cx).into_any_element(),
            Screen::Claude => self.claude_screen(cx).into_any_element(),
            Screen::Antigravity => self.antigravity_screen(cx).into_any_element(),
            Screen::Providers => self
                .providers
                .clone()
                .map_or_else(|| div().into_any_element(), IntoElement::into_any_element),
            Screen::InputTest => self
                .probe
                .clone()
                .map_or_else(|| div().into_any_element(), IntoElement::into_any_element),
            Screen::ArcadeGallery => arcade::gallery::render(
                self.gallery_scene
                    .unwrap_or(arcade::gallery::GalleryScene::Projects),
                cx,
            )
            .into_any_element(),
            Screen::ProviderKeys => self
                .provider_keys
                .clone()
                .map_or_else(|| div().into_any_element(), IntoElement::into_any_element),
            Screen::WebSearch => self
                .web_search
                .clone()
                .map_or_else(|| div().into_any_element(), IntoElement::into_any_element),
        };
        #[cfg(all(target_os = "ios", target_abi = "sim"))]
        let body = if self.stack_stress {
            stack_stress::render(cx)
        } else {
            body
        };
        #[cfg(target_os = "android")]
        // The host reports the system bars only; keep the content above the
        // software keyboard as well, which an edge-to-edge window no longer
        // does by itself.
        let insets = crate::screen_insets::android(window, self.keyboard_px);
        #[cfg(target_os = "ios")]
        let insets = {
            // UIKit already confines the GPUI view to the safe area and keyboard guide.
            let _ = window;
            gpui::Edges::<gpui::Pixels>::default()
        };
        #[cfg(any(target_os = "ios", all(target_os = "android", feature = "android-fcm")))]
        let tap_notice = self.tap.notice().map(tap::Notice::text);
        #[cfg(any(target_os = "ios", all(target_os = "android", feature = "android-fcm")))]
        let tap_retry =
            self.tap_again.is_some() && self.tap.notice().is_some_and(tap::Notice::can_retry);
        #[cfg(not(any(target_os = "ios", all(target_os = "android", feature = "android-fcm"))))]
        let tap_retry = false;
        #[cfg(not(any(target_os = "ios", all(target_os = "android", feature = "android-fcm"))))]
        let tap_notice: Option<&'static str> = None;
        let padding = px(12.);
        // Bars paint the whole width; what they hold stays in the column.
        let side = gpui::Edges {
            left: insets.left + padding + px(gutter),
            right: insets.right + padding + px(gutter),
            ..insets
        };
        let bar_padding = if room.slim { px(2.) } else { px(8.) };
        let header_bar = div()
            .relative()
            .overflow_hidden()
            .flex()
            .flex_col()
            .flex_shrink_0()
            .gap_1()
            .bg(rgb(palette.nav))
            .border_b_1()
            .border_color(rgb(palette.line))
            .pt(insets.top + bar_padding)
            .pr(side.right)
            .pb(bar_padding)
            .pl(side.left)
            .when(show_marquee && self.overview.prefs.scene(), |bar| {
                let text_scale = f32::from(cx.theme().font_size) / 16.;
                // A slim header carries the keyboard's Done as well.
                let done = if keyboard_done && room.slim {
                    40. + 40. * text_scale
                } else {
                    0.
                };
                bar.child(arcade::sky::horizon(
                    palette,
                    ox_desk_core::sky_clock::ClockSky::now(),
                    // The marquee and the title, then the ox, Hide and More.
                    f32::from(side.left) + 56. + 72. * text_scale,
                    f32::from(side.right) + 60. + 112. * text_scale + done,
                ))
            })
            .child(header)
            .children(below_controls);
        let activity_strip = activity
            .filter(|_| {
                self.screen != Screen::Pair
                    && (self.screen != Screen::Conversation || restoring_session)
            })
            .map(|(scene, _)| {
                let tone = match scene {
                    Scene::Waiting => Tone::Warning,
                    scene if scene.is_success() => Tone::Success,
                    Scene::GameOver => Tone::Error,
                    Scene::Stopped => Tone::Muted,
                    _ => Tone::Accent,
                };
                div()
                    .flex()
                    .items_center()
                    .flex_shrink_0()
                    .gap(px(10.))
                    .pl(side.left)
                    .pr(side.right)
                    .py(px(6.))
                    .bg(rgb(palette.panel))
                    .border_b_1()
                    .border_color(rgb(palette.line))
                    .child(self.arcade_runner.clone())
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font_family(cx.theme().mono_font_family.clone())
                            .text_xs()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(rgb(tone.color(palette)))
                            .child(if restoring_session {
                                "Reconnecting to host…"
                            } else if scene == Scene::Loading {
                                self.busy_label()
                            } else {
                                scene.label()
                            }),
                    )
            });
        #[cfg(target_os = "ios")]
        let alert_offer = self.alert_offer(cx);
        #[cfg(not(target_os = "ios"))]
        let alert_offer: Option<AnyElement> = None;
        // While the keyboard is up its Done bar takes the bottom edge, and the
        // tab bar waits under the keyboard as a UIKit tab bar does.
        let done_bar = (keyboard_done && !room.slim).then(|| Self::keyboard_done_bar(side, cx));
        let bottom_bar = (!keyboard_done)
            .then(|| {
                let tabs = gpui::Edges {
                    left: insets.left + px(gutter),
                    right: insets.right + px(gutter),
                    ..insets
                };
                self.bottom_nav_bar(palette, tabs, cx)
            })
            .flatten();
        // The terminal fills the screen edge to edge, less a hairline margin.
        let body_padding = if self.screen == Screen::Terminal {
            px(4.)
        } else {
            padding
        };
        let body_bottom = if bottom_bar.is_some() || done_bar.is_some() {
            body_padding
        } else {
            insets.bottom + body_padding
        };
        let (body_top, body_bottom) = if room.slim {
            (px(4.), body_bottom - body_padding + px(4.))
        } else {
            (body_padding, body_bottom)
        };
        let (arrived, arrivals) = self.arrival;
        let body = if arrived == Motion::None {
            body
        } else {
            // One animation per arrival; it is over at once under Reduce Motion.
            column()
                .relative()
                .flex_1()
                .child(body)
                .with_animation(
                    ("screen", arrivals),
                    Animation::new(std::time::Duration::from_millis(160))
                        .with_easing(gpui::ease_out_quint()),
                    move |body, delta| {
                        body.left(px(arrived.offset() * (1. - delta)))
                            .opacity(0.3 + 0.7 * delta)
                    },
                )
                .into_any_element()
        };
        // After the body, whose build brings the counts below up to date. Watched with the cabinet
        // closed too, so a game opened later knows which turn a result belongs to.
        let status = self.arcade_turn_status(activity);
        if let Some(cabinet) = &self.cabinet {
            let viewport = window.viewport_size();
            let header = insets.top + bar_padding * 2. + px(arcade::TOUCH_TARGET + 1.);
            let tabs = if bottom_bar.is_some() {
                insets.bottom + px(54.)
            } else {
                px(0.)
            };
            let space = gpui::size(
                viewport.width - side.left - side.right,
                viewport.height - header - tabs - padding - body_bottom,
            );
            cabinet.update(cx, |cabinet, cx| {
                cabinet.sync_turn_status(status, cx);
                cabinet.set_room(space, cx);
            });
        }
        div()
            .flex()
            .flex_col()
            .size_full()
            .min_h_0()
            .bg(rgb(palette.bg))
            .text_color(rgb(palette.fg))
            // A tap that no field or button claims focuses the screen itself.
            .track_focus(&self.root_focus)
            .child(self.keyboard_drag_dismissal(cx))
            .child(header_bar)
            .when_some(activity_strip, |root, strip| root.child(strip))
            .child(
                column()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .pt(body_top)
                    .pr(insets.right + body_padding + px(gutter))
                    .pb(body_bottom)
                    .pl(insets.left + body_padding + px(gutter))
                    .when_some(tap_notice, |root, notice| {
                        root.child(arcade::banner_dismiss(
                            palette,
                            Tone::Warning,
                            "ALERT",
                            notice,
                            "dismiss-tap-notice",
                            cx.listener(|app, _, _, cx| {
                                #[cfg(any(
                                    target_os = "ios",
                                    all(target_os = "android", feature = "android-fcm")
                                ))]
                                app.tap.clear_notice();
                                #[cfg(not(any(
                                    target_os = "ios",
                                    all(target_os = "android", feature = "android-fcm")
                                )))]
                                let _ = app;
                                cx.notify();
                            }),
                            cx,
                        ))
                        .when(tap_retry, |root| {
                            root.child(button("retry-tapped-alert", "Try again").w_full().on_click(
                                cx.listener(|app, _, _window, cx| {
                                    arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                                    #[cfg(any(
                                        target_os = "ios",
                                        all(target_os = "android", feature = "android-fcm")
                                    ))]
                                    app.follow_tap_again(_window, cx);
                                    #[cfg(not(any(
                                        target_os = "ios",
                                        all(target_os = "android", feature = "android-fcm")
                                    )))]
                                    let _ = app;
                                    cx.notify();
                                }),
                            ))
                        })
                    })
                    .when_some(self.open_note.as_ref(), |root, note| {
                        root.child(
                            arcade::banner(
                                palette,
                                Tone::Warning,
                                "OPEN SESSION",
                                note.clone(),
                                cx,
                            )
                            .child(
                                div().flex().items_center().pr(px(8.)).child(
                                    button("dismiss-open-session-note", "Dismiss")
                                        .ghost()
                                        .on_click(cx.listener(|app, _, _, cx| {
                                            arcade::haptics::trigger(
                                                arcade::haptics::Haptic::Light,
                                            );
                                            app.open_note = None;
                                            cx.notify();
                                        })),
                                ),
                            ),
                        )
                    })
                    .when_some(
                        self.session_actions.feedback().map(str::to_owned),
                        |root, feedback| {
                            root.child(
                                arcade::banner(palette, Tone::Accent, "SESSION", feedback, cx)
                                    .child(
                                        div().flex().items_center().pr(px(8.)).child(
                                            button("dismiss-session-feedback", "Dismiss")
                                                .ghost()
                                                .on_click(cx.listener(|app, _, _, cx| {
                                                    arcade::haptics::trigger(
                                                        arcade::haptics::Haptic::Light,
                                                    );
                                                    app.session_actions.clear_feedback();
                                                    cx.notify();
                                                })),
                                        ),
                                    ),
                            )
                        },
                    )
                    .children(self.child_connection(&cx.entity(), window, cx))
                    .children(protocol_card)
                    .when_some(
                        self.error.as_ref().filter(|e| {
                            self.client.is_none()
                                || !self.protocol_card_screen()
                                || crate::protocol_update::Mismatch::parse(e).is_none()
                        }),
                        |root, error| {
                            root.child(arcade::error_banner_dismiss(
                                palette,
                                ("global-error", "Error"),
                                error,
                                (&error_location, None),
                                self.client.is_some() && !self.busy,
                                (
                                    "dismiss-global-error",
                                    Box::new(
                                        |app: &mut Self, _: &mut Window, _: &mut Context<Self>| {
                                            app.error = None;
                                        },
                                    ),
                                ),
                                cx,
                            ))
                        },
                    )
                    .when_some(self.notice.as_ref(), |root, notice| {
                        let remote_action = self.remote_plan_action.clone();
                        root.child(
                            arcade::banner(palette, Tone::Success, "STATUS", notice.clone(), cx)
                                .child(
                                    div()
                                        .flex()
                                        .flex_wrap()
                                        .items_center()
                                        .gap(px(6.))
                                        .pr(px(8.))
                                        .when_some(remote_action, |btns, action| {
                                            btns.child(
                                                button(
                                                    "act-remote-plan-notice",
                                                    action.button_label.clone(),
                                                )
                                                .min_h(px(arcade::TOUCH_TARGET))
                                                .on_click(cx.listener(
                                                    move |app, _, window, cx| {
                                                        arcade::haptics::trigger(
                                                            arcade::haptics::Haptic::Light,
                                                        );
                                                        app.remote_plan_action = None;
                                                        app.notice = None;
                                                        if let Some(pairing) =
                                                            action.target_pairing.clone()
                                                        {
                                                            app.open_paired_host(
                                                                pairing,
                                                                fleet::Destination::HostHome,
                                                                window,
                                                                cx,
                                                            );
                                                        } else {
                                                            app.hosts_back = app.screen;
                                                            app.navigate(Screen::Hosts, window, cx);
                                                        }
                                                    },
                                                )),
                                            )
                                        })
                                        .child(
                                            button("dismiss-global-notice", "Dismiss")
                                                .ghost()
                                                .min_h(px(arcade::TOUCH_TARGET))
                                                .on_click(cx.listener(|app, _, _, cx| {
                                                    arcade::haptics::trigger(
                                                        arcade::haptics::Haptic::Light,
                                                    );
                                                    app.remote_plan_action = None;
                                                    app.notice = None;
                                                    cx.notify();
                                                })),
                                        ),
                                ),
                        )
                    })
                    .when_some(alert_offer, |root, offer| root.child(offer))
                    .when_some(
                        self.stashed_cabinet
                            .filter(|stash| {
                                stash.remind
                                    && self.cabinet.is_none()
                                    && self.ask().is_none()
                                    && (self.screen == Screen::Conversation
                                        || self.home_badge() == 0)
                            })
                            .map(|stash| stash.game),
                        |root, saved| {
                            root.child(
                                arcade::banner(
                                    palette,
                                    Tone::Accent,
                                    "PAUSED GAME",
                                    format!("{} · Score {}", saved.kind().title(), saved.score()),
                                    cx,
                                )
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(4.))
                                        .pr(px(8.))
                                        .child(button("resume-stashed-cabinet", "Resume").on_click(
                                            cx.listener(|app, _, window, cx| {
                                                arcade::haptics::trigger(
                                                    arcade::haptics::Haptic::Light,
                                                );
                                                app.open_pocket_cabinet(None, window, cx);
                                            }),
                                        ))
                                        .child(
                                            button("dismiss-stashed-cabinet", "Dismiss")
                                                .ghost()
                                                .on_click(cx.listener(|app, _, _, cx| {
                                                    arcade::haptics::trigger(
                                                        arcade::haptics::Haptic::Light,
                                                    );
                                                    app.stashed_cabinet = None;
                                                    cx.notify();
                                                })),
                                        ),
                                ),
                            )
                        },
                    )
                    .child(body)
                    .when_some(self.hook_approval_overlay(cx), |root, sheet| {
                        root.child(
                            div()
                                .id("hook-approval-overlay")
                                .absolute()
                                .inset_0()
                                .occlude()
                                .bg(rgb(palette.bg))
                                .flex()
                                .flex_col()
                                .min_h_0()
                                .pt(padding)
                                .pr(side.right)
                                .pb(body_bottom)
                                .pl(side.left)
                                .child(scroll("hook-approval-scroll").child(sheet)),
                        )
                    })
                    .when_some(self.cabinet.clone(), |root, cabinet| {
                        root.child(
                            div()
                                .id("pocket-cabinet-overlay")
                                .absolute()
                                .inset_0()
                                .occlude()
                                .bg(rgb(palette.bg))
                                .flex()
                                .flex_col()
                                .min_h_0()
                                .pt(padding)
                                .pr(side.right)
                                .pb(body_bottom)
                                .pl(side.left)
                                .child(scroll("pocket-cabinet-scroll").child(cabinet)),
                        )
                    }),
            )
            .when_some(bottom_bar, |root, bar| root.child(bar))
            .when_some(done_bar, |root, bar| root.child(bar))
    }
}

impl Mobile {
    /// The agent's state for the Pocket Cabinet: the open conversation's turn, or on any other
    /// screen how many requests the HOME badge counts.
    fn arcade_turn_status(&mut self, activity: Option<(Scene, u64)>) -> TurnStatus {
        if self.screen != Screen::Conversation {
            return match self.home_badge() {
                0 => TurnStatus::Idle,
                waiting => TurnStatus::Waiting(waiting),
            };
        }
        let mut watch = std::mem::take(&mut self.arcade_watch);
        let (Some(id), Some(store)) = (self.owner(), self.store()) else {
            return TurnStatus::Idle;
        };
        let transcript = store.transcript(id);
        let scene = activity.map(|(scene, _)| scene);
        let status = watch.observe(TurnView {
            thread: id,
            waiting: self.ask().is_some() || scene == Some(Scene::Waiting),
            active: transcript.and_then(Transcript::active_turn),
            label: scene
                .filter(|scene| scene.one_shot().is_none())
                .unwrap_or(Scene::Thinking)
                .label(),
            result: store.last_result(id),
            error: transcript.is_some_and(|transcript| transcript.error().is_some()),
        });
        self.arcade_watch = watch;
        status
    }

    /// Open the cabinet on `kind`, or on whichever run was left when no game was asked for.
    fn open_pocket_cabinet(
        &mut self,
        kind: Option<CartridgeGame>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.cabinet.is_some() {
            self.leave_pocket_cabinet(cx);
            return;
        }
        let live = self
            .owner()
            .and_then(|id| scene::live_for_thread(self.store()?, id));
        let status = self.arcade_turn_status(live);
        let in_chat = self.screen == Screen::Conversation;
        let game = Stash::open(&mut self.stashed_cabinet, kind, &mut self.cabinet_seed);
        Self::dismiss_keyboard(window, cx);
        let cabinet = cx.new(|_| PocketCabinet::new(game, status, in_chat));
        self.cabinet_sub = Some(cx.subscribe(&cabinet, |app, _, left: &Left, cx| {
            app.put_cabinet_away(left);
            cx.notify();
        }));
        self.cabinet = Some(cabinet);
        cx.notify();
    }

    /// Take the cabinet down, if it is open, and keep the run.
    fn leave_pocket_cabinet(&mut self, cx: &mut Context<Self>) {
        if let Some(cabinet) = &self.cabinet {
            let left = cabinet.read(cx).left();
            self.put_cabinet_away(&left);
            cx.notify();
        }
    }

    fn put_cabinet_away(&mut self, left: &Left) {
        Stash::leave(&mut self.stashed_cabinet, left.game, left.interrupted);
        self.cabinet = None;
        self.cabinet_sub = None;
    }

    fn tap_home_marquee(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        arcade::haptics::trigger(arcade::haptics::Haptic::Light);
        let unlocked = self.marquee_egg.tap(std::time::Instant::now());
        if self.screen == Screen::Projects
            && self.has_host_tab()
            && self.marquee_egg.reveals_scene()
            && !self.overview.prefs.scene()
        {
            self.overview.more_open = false;
            self.toggle_home_scene(cx);
        }
        self.marquee_shimmer_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(950))
                .await;
            let _ = this.update(cx, |app, cx| {
                if app
                    .marquee_egg
                    .clear_shimmer_if_done(std::time::Instant::now())
                {
                    cx.notify();
                }
            });
        }));
        if unlocked {
            arcade::haptics::trigger(arcade::haptics::Haptic::Success);
            self.open_pocket_cabinet(None, window, cx);
        } else {
            cx.notify();
        }
    }

    /// A text field other than the screen itself holds focus.
    fn field_focused(&self, window: &Window, cx: &App) -> bool {
        window
            .focused(cx)
            .is_some_and(|focused| focused != self.root_focus)
    }

    /// Put the keyboard away and keep what was typed: blur the GPUI field,
    /// hide the GPUI keyboard if nothing refocuses in this turn, and on iOS
    /// end editing in the native composer.
    pub(crate) fn dismiss_keyboard(window: &mut Window, cx: &mut App) {
        window.blur(cx);
        #[cfg(target_os = "ios")]
        ios_keyboard::end_editing();
        hide_keyboard_on_blur(window, cx);
    }

    /// Listens to every scroll before the scrolled element does, so a vertical
    /// finger pan hides the keyboard even when a nested list consumes it.
    fn keyboard_drag_dismissal(&self, cx: &App) -> impl IntoElement + use<> {
        let terminal_well = self
            .shown_terminal()
            .map(|terminal| terminal.read(cx).well());
        #[cfg(target_os = "android")]
        let keyboard_px = self.keyboard_px;
        gpui::canvas(
            |_, _, _| {},
            move |_, _, window, _| {
                let terminal_well = terminal_well.clone();
                window.on_mouse_event(move |event: &gpui::ScrollEvent, phase, window, cx| {
                    if phase != gpui::DispatchPhase::Capture {
                        return;
                    }
                    // Reading back in a terminal is part of typing into it.
                    let in_terminal = terminal_well
                        .as_ref()
                        .is_some_and(|well| well.get().contains(&event.position));
                    #[cfg(target_os = "android")]
                    let keyboard_visible = keyboard_px > 0;
                    // Read now: the native composer's keyboard changes without a render.
                    #[cfg(target_os = "ios")]
                    let keyboard_visible = gpui_mobile::keyboard_height() > 0.0;
                    let delta = event.delta.pixel_delta(px(16.));
                    if crate::keyboard_dismiss::scroll_dismisses(
                        keyboard_visible && !in_terminal,
                        event.source == gpui::ScrollSource::Touch,
                        matches!(
                            event.touch_phase,
                            gpui::TouchPhase::Started | gpui::TouchPhase::Moved
                        ),
                        f32::from(delta.x),
                        f32::from(delta.y),
                    ) {
                        Self::dismiss_keyboard(window, cx);
                    }
                });
            },
        )
        .absolute()
        .size_0()
    }

    /// The height left for content while the keyboard is up. The iPhone's GPUI
    /// view ends at the keyboard; Android's window goes on behind it.
    fn height_above_keyboard(&self, window: &Window) -> gpui::Pixels {
        let height = window.viewport_size().height;
        #[cfg(target_os = "android")]
        let height = height - px(self.keyboard_px as f32 / window.scale_factor());
        height
    }

    fn terminal_inline_dismiss(&self, window: &Window, cx: &App) -> bool {
        if self.screen == Screen::Terminal {
            return self
                .host_terminal
                .as_ref()
                .is_some_and(|terminal| terminal.read(cx).is_terminal_focused(window));
        }
        self.inline_terminal_focused(window, cx)
    }

    #[cfg(target_os = "android")]
    fn android_composer_inline_dismiss(&self, window: &Window, cx: &App) -> bool {
        self.screen == Screen::Conversation
            && self.cabinet.is_none()
            && self.keyboard_px > 0
            && !self
                .native_transcript_entry
                .as_ref()
                .is_some_and(native_transcript::Entry::is_open)
            && self.composer.read(cx).focus_handle(cx).is_focused(window)
    }

    /// Whether a GPUI form field holds the keyboard and needs a Done button.
    /// Conversation and terminal inputs integrate keyboard dismissal inline.
    fn keyboard_done_offered(&self, window: &Window, cx: &App) -> bool {
        // The TalkBack conversation panel is a system dialog with its own
        // field and keyboard; nothing behind it may compete for focus.
        #[cfg(target_os = "android")]
        let visible = self.keyboard_px > 0
            && !self
                .native_transcript_entry
                .as_ref()
                .is_some_and(native_transcript::Entry::is_open);
        #[cfg(target_os = "ios")]
        let visible = gpui_mobile::keyboard_height() > 0.0;
        #[cfg(target_os = "android")]
        let composer_inline_dismiss = self.android_composer_inline_dismiss(window, cx);
        #[cfg(not(target_os = "android"))]
        let composer_inline_dismiss = false;
        crate::keyboard_dismiss::done_bar(
            self.field_focused(window, cx),
            visible,
            composer_inline_dismiss || self.terminal_inline_dismiss(window, cx),
        )
    }

    fn keyboard_done_button(cx: &mut Context<Self>) -> Button {
        button("keyboard-done", "Done")
            .accessibility_label("Hide keyboard")
            .on_click(cx.listener(|_, _, window, cx| {
                Self::dismiss_keyboard(window, cx);
                cx.notify();
            }))
    }

    /// The Done bar directly above the keyboard, inside `edges`.
    fn keyboard_done_bar(edges: gpui::Edges<gpui::Pixels>, cx: &mut Context<Self>) -> gpui::Div {
        let palette = Palette::get(cx);
        div()
            .flex()
            .flex_wrap()
            .flex_shrink_0()
            .justify_end()
            .items_center()
            .gap_2()
            .pl(edges.left)
            .pr(edges.right)
            .pt(px(4.))
            .pb(edges.bottom + px(4.))
            .bg(rgb(palette.nav))
            .border_t_1()
            .border_color(rgb(palette.line))
            .child(Self::keyboard_done_button(cx))
    }

    #[cfg(all(target_os = "ios", target_abi = "sim"))]
    fn settings_test_button(button: Button, cx: &Context<Self>) -> impl IntoElement {
        use gpui::{PlatformInput, TouchEvent, TouchId, TouchPhase};

        let view = cx.weak_entity();
        // Use the hitbox from the frame that just laid out the button. The
        // embedded window size and insets vary with the simulator model.
        div()
            .child(button)
            .on_children_prepainted(move |children, window, _| {
                let Some(bounds) = children.first().copied() else {
                    return;
                };
                if !window.is_window_active()
                    || bounds.size.width <= px(0.)
                    || bounds.size.height <= px(0.)
                {
                    return;
                }
                let position = bounds.center();
                let view = view.clone();
                window.on_next_frame(move |window, cx| {
                    let Some(view) = view.upgrade() else {
                        return;
                    };
                    if view.read(cx).screen != Screen::Projects {
                        return;
                    }
                    eprintln!("OX Mobile Settings test tapped rendered button at {position:?}");
                    for phase in [TouchPhase::Started, TouchPhase::Ended] {
                        window.dispatch_event(
                            PlatformInput::Touch(TouchEvent {
                                id: TouchId(1),
                                position,
                                phase,
                                ..TouchEvent::default()
                            }),
                            cx,
                        );
                    }
                    if view.read(cx).screen == Screen::Settings {
                        window.refresh();
                        window.on_next_frame(|_, _| {
                            eprintln!("OX Mobile Settings opened and drew after a tap");
                        });
                    }
                });
            })
    }

    fn has_host_tab(&self) -> bool {
        self.client.is_some() || self.overview.fixture
    }

    /// Thumb-zone OX Arcade bottom navigation bar on top-level paired screens.
    fn bottom_nav_bar(
        &self,
        palette: Palette,
        insets: gpui::Edges<gpui::Pixels>,
        cx: &mut Context<Self>,
    ) -> Option<gpui::Div> {
        let gallery_projects = self.screen == Screen::ArcadeGallery
            && self.gallery_scene == Some(arcade::gallery::GalleryScene::Projects);
        if !gallery_projects
            && (!self.has_host_tab()
                || !matches!(
                    self.screen,
                    Screen::Projects | Screen::Catalog | Screen::Hosts | Screen::Settings
                ))
        {
            return None;
        }
        let approvals = if gallery_projects {
            2
        } else {
            self.home_badge()
        };
        let locked = self.navigation_locked;
        let mono = cx.theme().mono_font_family.clone();
        let active_tab_bg = arcade::pressed_tab_bg(palette);
        let tab = |id: &'static str,
                   icon: TabIcon,
                   label: &'static str,
                   active: bool,
                   badge: Option<usize>|
         -> gpui::Stateful<gpui::Div> {
            let fg = if active {
                palette.accent
            } else {
                palette.muted
            };
            div()
                .id(id)
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .min_h(px(54.))
                .items_center()
                .justify_center()
                .gap(px(4.))
                .px(px(6.))
                .pt(px(6.))
                .pb(px(6.))
                .border_t(px(2.))
                .border_color(if active {
                    rgb(palette.accent)
                } else {
                    rgb(palette.nav)
                })
                .active(move |style| style.bg(rgb(active_tab_bg)))
                .child(
                    // The badge is taller than the icon. It may overlap the
                    // padding, but it must not move this tab's label or
                    // make the whole bar taller.
                    div()
                        .flex()
                        .h(px(14.))
                        .items_center()
                        .justify_center()
                        .gap(px(4.))
                        .child(arcade::tab_icon(palette, icon, active))
                        .when_some(badge.filter(|count| *count > 0), |row, count| {
                            row.child(
                                div()
                                    .flex_shrink_0()
                                    .px(px(5.))
                                    .line_height(gpui::relative(1.2))
                                    .rounded(px(4.))
                                    .bg(rgb(arcade::mix(palette.panel, palette.warning, 22)))
                                    .border_1()
                                    .border_color(rgb(palette.warning))
                                    .font_family(mono.clone())
                                    .text_xs()
                                    .font_weight(gpui::FontWeight::BOLD)
                                    .text_color(rgb(palette.warning))
                                    .child(count.to_string()),
                            )
                        }),
                )
                .child(
                    div()
                        .max_w_full()
                        .min_w_0()
                        .truncate()
                        .font_family(mono.clone())
                        .text_xs()
                        .font_weight(gpui::FontWeight::BOLD)
                        .text_color(rgb(fg))
                        .child(label),
                )
        };
        Some(
            div()
                .flex()
                .flex_row()
                .flex_shrink_0()
                .bg(rgb(palette.nav))
                .border_t_1()
                .border_color(rgb(palette.line))
                .pl(insets.left)
                .pr(insets.right)
                .pb(insets.bottom)
                .child(
                    tab(
                        "tab-projects",
                        TabIcon::Home,
                        "HOME",
                        matches!(self.screen, Screen::Projects | Screen::Catalog)
                            || gallery_projects,
                        Some(approvals),
                    )
                    .on_click(cx.listener(move |app, _, window, cx| {
                        if app.screen == Screen::Projects {
                            app.retap_tab(window, cx);
                        } else if !locked && app.screen != Screen::ArcadeGallery {
                            arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                            app.interrupt_tap();
                            app.navigate(Screen::Projects, window, cx);
                        }
                    })),
                )
                .child(
                    tab(
                        "tab-hosts",
                        TabIcon::Hosts,
                        "HOSTS",
                        self.screen == Screen::Hosts,
                        None,
                    )
                    .on_click(cx.listener(move |app, _, window, cx| {
                        if app.screen == Screen::Hosts {
                            app.retap_tab(window, cx);
                        } else if !locked && app.screen != Screen::ArcadeGallery {
                            arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                            app.interrupt_tap();
                            app.open_hosts(window, cx);
                        }
                    })),
                )
                .child(
                    tab(
                        "tab-settings",
                        TabIcon::Settings,
                        "SETTINGS",
                        self.screen == Screen::Settings,
                        None,
                    )
                    .on_click(cx.listener(move |app, _, window, cx| {
                        if app.screen == Screen::Settings {
                            app.retap_tab(window, cx);
                        } else if !locked && app.screen != Screen::ArcadeGallery {
                            arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                            app.interrupt_tap();
                            app.reset_settings_scroll();
                            app.navigate(Screen::Settings, window, cx);
                        }
                    })),
                ),
        )
    }
    #[cfg(target_os = "ios")]
    fn handle_edge_back(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.go_back(window, cx) {
            arcade::haptics::trigger(arcade::haptics::Haptic::Light);
        }
    }

    /// The tab in front was tapped again: return to the top, and from there
    /// read Home's hosts again.
    fn retap_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        arcade::haptics::trigger(arcade::haptics::Haptic::Light);
        if self.screen == Screen::Settings {
            self.reset_settings_scroll();
        } else if self.screen != Screen::Projects {
            self.tab_scroll.set_offset(gpui::Point::default());
        } else if !self.home_at_top() {
            self.reveal_home_header();
        } else if !self.busy {
            self.refresh_all_hosts(window, cx);
        }
        cx.notify();
    }

    /// The room between the system bars, and what the keyboard takes of it.
    fn room(&self, window: &Window) -> Room {
        #[cfg(target_os = "android")]
        {
            android_room(window, self.keyboard_px)
        }
        #[cfg(target_os = "ios")]
        {
            let size = window.viewport_size();
            Room::iphone(
                f32::from(size.width),
                f32::from(size.height),
                gpui_mobile::keyboard_height(),
            )
        }
    }

    /// Android asked to go back, by gesture or by key.
    #[cfg(target_os = "android")]
    fn system_back(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // The keyboard closes before anything behind it moves.
        if self.keyboard_px > 0 && self.field_focused(window, cx) {
            Self::dismiss_keyboard(window, cx);
            cx.notify();
            return;
        }
        if self.go_back(window, cx) {
            log::info!("OX Mobile went back inside the app");
        }
    }

    /// Where Back leads from this screen. Android's Back also returns Home from
    /// the Settings tab before it leaves the app; no other platform draws or
    /// swipes Back on that root.
    fn back_destination(&self, cx: &App) -> Option<Screen> {
        self.screen_back(cx).or_else(|| {
            (cfg!(target_os = "android") && self.screen == Screen::Settings)
                .then_some(Screen::Projects)
        })
    }

    fn back_step(&self, cx: &App) -> Option<back::Step> {
        let conversation = self.screen == Screen::Conversation;
        let secret_request = matches!(self.screen, Screen::Conversation | Screen::Sessions)
            && self
                .visible_approval()
                .filter(|ask| ask.secret_prompt().is_some())
                .is_some_and(|ask| !self.is_dismissed_secret_ask(ask));
        let layers = back::Layers {
            fleet: self.board_is(ox_desk_core::fleet::Panel::Fleet),
            evidence: self.board_is(ox_desk_core::fleet::Panel::Evidence),
            review_sheet: self.showing_review_sheet(),
            cabinet: self.cabinet.is_some(),
            planner_sheet: conversation && self.planner_sheet.is_some(),
            portable_task_sheet: conversation && self.portable_task_sheet.is_some(),
            secret_request,
            session_actions: conversation && self.session_actions.thread().is_some(),
            access_picker: conversation && self.access_picker.belongs_to(self.owner()),
            file_preview: conversation && self.file_preview.is_open(),
            conversation_tools: conversation && self.conversation_tools_open,
            composer: conversation
                && self
                    .store()
                    .is_some_and(|s| s.composer_layer_open(self.owner())),
            home_actions: self.screen == Screen::Projects && self.overview.more_open,
            hook_approval: self.projects_ui.pending_hooks.is_some(),
            project_settings: self.screen == Screen::Project && self.projects_ui.show_settings,
            checkpoint: self.screen == Screen::TurnReview
                && self.turn_review.as_ref().is_some_and(|s| {
                    s.checkpoint.is_some()
                        && (s.inspecting || s.scope == turn_review::ReviewScope::Turn)
                }),
            review_note: self.screen == Screen::TurnReview
                && self
                    .turn_review
                    .as_ref()
                    .is_some_and(|st| st.picking_line()),
            form: match self.screen {
                Screen::Providers => self
                    .providers
                    .as_ref()
                    .is_some_and(|providers| providers.read(cx).has_form()),
                Screen::ProjectMemory => self.project_memory.has_form(),
                _ => false,
            },
            terminal: self
                .shown_terminal()
                .is_some_and(|terminal| terminal.read(cx).has_layer()),
        };
        // The configuration editor hides Back until it is saved or cancelled.
        let editing =
            self.screen == Screen::AdvancedConfiguration && self.screen_back(cx).is_none();
        back::next(
            layers,
            editing || self.back_destination(cx).is_some(),
            editing || self.navigation_locked,
        )
    }

    /// Back, from the header button, the iOS edge swipe or Android's system
    /// Back. Returns whether anything changed.
    fn go_back(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        use back::Step;

        let Some(step) = self.back_step(cx) else {
            return false;
        };
        match step {
            Step::Held => return false,
            Step::Fleet | Step::Evidence | Step::ReviewSheet => self.close_review_sheet(cx),
            // The same as the cabinet's Close: an unfinished run is kept.
            Step::Cabinet => self.leave_pocket_cabinet(cx),
            Step::PlannerSheet => self.close_mobile_planner(cx),
            Step::PortableTaskSheet => self.dismiss_mobile_portable_task_layer(window, cx),
            Step::SecretRequest => self.close_secret_request_sheet(window, cx),
            Step::SessionActions => self.session_actions.close(),
            Step::AccessPicker => self.access_picker.close(),
            Step::FilePreview => self.close_file_preview(cx),
            Step::ConversationTools => self.conversation_tools_open = false,
            Step::Composer => {
                let owner = self.owner().map(str::to_owned);
                if let Some(store) = self.store_mut() {
                    store.dismiss_composer_layer(owner.as_deref());
                }
                self.flush_drafts();
                self.refresh_conversation(window, cx);
            }
            Step::HomeActions => self.overview.more_open = false,
            Step::HookApproval => {
                self.projects_ui.pending_hooks = None;
                self.projects_ui.hook_details_expanded = false;
            }
            // Back steps out of Project Settings first, the way its Done
            // button does, so one Back never skips the project.
            Step::ProjectSettings => self.projects_ui.show_settings = false,
            Step::Checkpoint => {
                if let Some(s) = &mut self.turn_review {
                    if s.inspecting {
                        s.set_scope(turn_review::ReviewScope::Turn);
                    } else {
                        s.select_checkpoint(None);
                    }
                }
            }
            Step::ReviewNote => {
                self.discard_active_review_note(window, cx);
                window.blur(cx);
            }
            Step::Form => {
                if self.screen == Screen::ProjectMemory {
                    self.project_memory.close_form();
                    window.blur(cx);
                } else if let Some(providers) = self.providers.clone() {
                    providers.update(cx, |providers, cx| providers.close_form(window, cx));
                }
            }
            Step::Terminal => {
                if let Some(terminal) = self.shown_terminal() {
                    terminal.update(cx, |terminal, cx| terminal.close_layer(window, cx));
                }
            }
            Step::Screen => {
                let Some(back) = self.back_destination(cx) else {
                    return false;
                };
                self.interrupt_tap();
                if self.screen == Screen::TurnReview {
                    self.stash_active_review_note(cx);
                    self.clear_review_note_field(window, cx);
                }
                match self.screen {
                    Screen::Routines => self.routines_back(window, cx),
                    Screen::Pair => self.leave_pair(window, cx),
                    // The same list and form, read again to show the key just saved.
                    Screen::ProviderKeys if back == Screen::Providers => {
                        self.open_providers(window, cx)
                    }
                    _ => self.navigate(back, window, cx),
                }
            }
        }
        cx.notify();
        true
    }

    fn screen_back(&self, cx: &App) -> Option<Screen> {
        match self.screen {
            Screen::Usage
            | Screen::SessionDetails
            | Screen::Model
            | Screen::FindTranscript
            | Screen::TurnReview
            | Screen::WorkerLaunch
            | Screen::Handoff
            | Screen::MoveDestinations
            | Screen::LinkedWorkers => Some(Screen::Conversation),
            Screen::ProjectMemory => Some(self.project_memory.back_screen()),
            Screen::ProviderKeys => Some(self.provider_keys_back),
            Screen::Pair => self.pair_back,
            Screen::Appearance => Some(self.appearance_back),
            Screen::TextSize => Some(self.text_size_back),
            Screen::EnterKey => Some(self.enter_key_back),
            Screen::AllHosts => Some(Screen::Settings),
            Screen::Projects => None,
            Screen::Routines => Some(self.routines.destination()),
            // Without an open host the list came from removing one, so there
            // is no project screen to go back to; every row still opens.
            // Settings opens the host list, so it gets its own screen back.
            // Other callers keep the established return to the project list.
            Screen::Hosts => {
                if self.client.is_some() && self.hosts_back == Screen::Settings {
                    Some(Screen::Settings)
                } else {
                    self.client.is_some().then_some(Screen::Projects)
                }
            }
            Screen::Folders => Some(self.folders_back()),
            Screen::Routes => Some(self.routes_back()),
            Screen::Project | Screen::NewProject | Screen::AddToProject | Screen::Sessions => {
                Some(Screen::Projects)
            }
            Screen::Catalog => Some(self.catalog_back),
            Screen::Settings => self.client.is_none().then_some(Screen::Projects),
            Screen::Conversation => Some(self.conversation_back),
            Screen::Terminal => Some(self.host_terminal_back),
            Screen::AdvancedConfiguration => self
                .advanced_configuration
                .as_ref()
                .is_none_or(|view| !view.read(cx).editing())
                .then_some(Screen::Settings),
            Screen::WorkerLinks => Some(self.worker_links_back),
            Screen::StarredModels
            | Screen::Connection
            | Screen::ChatGpt
            | Screen::KeyTransfer
            | Screen::Devices
            | Screen::Updates
            | Screen::HostDetails
            | Screen::AgentsSessions
            | Screen::Running
            | Screen::Claude
            | Screen::Antigravity
            | Screen::Providers
            | Screen::WebSearch
            | Screen::About => Some(Screen::Settings),
            Screen::InputTest => Some(self.before_test),
            Screen::ArcadeGallery => match self.gallery_scene {
                Some(arcade::gallery::GalleryScene::Projects) => None,
                _ => Some(Screen::Projects),
            },
        }
    }

    #[cfg_attr(not(any(debug_assertions, target_os = "ios")), allow(dead_code))]
    fn open_probe(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.interrupt_tap();
        self.before_test = self.screen;
        #[cfg(target_os = "ios")]
        self.probe_text.clear();
        self.probe = Some(cx.new(|cx| Probe::new(window, cx)));
        self.navigate(Screen::InputTest, window, cx);
    }

    fn open_worker_links(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone().filter(|_| !self.busy) else {
            return;
        };
        self.worker_links_back = self.screen;
        self.navigate(Screen::WorkerLinks, window, cx);
        self.worker_links =
            Some(cx.new(|cx| crate::worker_links::WorkerLinks::new(client, window, cx)));
    }

    /// Show the host's API keys. A provider that needs one names its variable,
    /// and the prompt for that key opens as soon as the list is read.
    fn open_provider_keys(
        &mut self,
        wanted: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(client) = self.client.clone() else {
            return;
        };
        self.provider_keys_back = if self.screen == Screen::Providers {
            Screen::Providers
        } else {
            Screen::Settings
        };
        let keys = cx.new(|cx| ProviderKeys::new(client, wanted, window, cx));
        cx.subscribe_in(
            &keys,
            window,
            |app, _, _: &provider_keys::OpenProviders, window, cx| app.open_providers(window, cx),
        )
        .detach();
        self.provider_keys = Some(keys);
        self.navigate(Screen::ProviderKeys, window, cx);
    }

    fn open_web_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            return;
        };
        self.web_search =
            Some(cx.new(|cx| crate::web_search::screen::WebSearch::new(client, window, cx)));
        self.navigate(Screen::WebSearch, window, cx);
    }

    #[cfg(target_os = "android")]
    fn sync_native_pairing_entry(&mut self) {
        let eligible = self.no_saved_pairing
            && self.screen == Screen::Pair
            && self.client.is_none()
            && self.pair_back.is_none()
            && !self.unreadable_storage;
        if eligible && self.native_pairing_entry == 0 {
            self.native_pairing_entry = crate::native_pairing::next_entry();
            crate::native_pairing::set_entry(self.native_pairing_entry);
        } else if !eligible && self.native_pairing_entry != 0 {
            self.native_pairing_entry = 0;
            crate::native_pairing::set_entry(0);
        }
    }

    #[cfg(target_os = "android")]
    fn open_native_pairing(&mut self, ticket: i64, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy
            || self.qr_scanning
            || self.screen != Screen::Pair
            || (ticket != 0 && self.native_pairing_entry != ticket)
        {
            return;
        }
        let epoch = self.pairing_epoch;
        self.busy = true;
        window.blur(cx);
        let prompt = cx.background_spawn(async move { crate::native_pairing::prompt(ticket) });
        self.request = Some(cx.spawn_in(window, async move |this, cx| {
            let result = prompt.await;
            let _ = this.update_in(cx, |app, window, cx| {
                app.busy = false;
                if let Some((address, code)) = result
                    && app.screen == Screen::Pair
                    && app.pairing_epoch == epoch
                    && (ticket == 0 || app.native_pairing_entry == ticket)
                {
                    app.pair_values(address, code, true, window, cx);
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    /// What the strip under the header says while a request holds the screen.
    fn busy_label(&self) -> &'static str {
        if self.navigation_locked {
            "Connecting to the host…"
        } else if self.recovery.is_opening() {
            "Reconnecting to host…"
        } else if self.catalog.pending().is_some() {
            "Opening the conversation…"
        } else {
            "Working…"
        }
    }

    /// The moment before the saved pairing is read. Showing the pair form
    /// here would flash it at everyone who has paired already.
    fn booting_screen(&self, cx: &Context<Self>) -> impl IntoElement {
        let palette = Palette::get(cx);
        column()
            .flex_1()
            .items_center()
            .justify_center()
            .child(arcade::marquee(palette, false, false))
            .child(
                div()
                    .text_sm()
                    .text_color(rgb(palette.muted))
                    .child("Opening OX…"),
            )
    }

    fn pair_screen(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = Palette::get(cx);
        let muted = |text: &'static str| div().text_sm().text_color(rgb(palette.muted)).child(text);
        let hint = |about_form| {
            self.pair_hint
                .filter(|hint| hint.about_form() == about_form)
                .map(|hint| {
                    div()
                        .text_sm()
                        .text_color(rgb(palette.warning))
                        .child(hint.text())
                })
        };
        let hero = arcade::card(palette)
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(12.))
                            .child(arcade::marquee(palette, false, false))
                            .child(self.arcade_runner.clone()),
                    )
                    .when(self.busy, |row| {
                        row.child(arcade::status_pill(
                            palette,
                            Tone::Warning,
                            "CONNECTING",
                            cx,
                        ))
                    }),
            )
            .child(muted(
                "Pair with your host, the computer your agents run on. In OX Desktop there, open Settings → Remote access and choose Pair a device. On a server, run:",
            ))
            .child(arcade::mono_well(palette, cx).child("ox host pair"))
            .child(muted("Then scan the QR code, or paste the invitation link."))
            .child(
                arcade::primary_keycap(
                    button(
                        "pair-scan",
                        if self.qr_scanning {
                            "Opening camera…"
                        } else {
                            "Scan pairing QR code"
                        },
                    ),
                    palette,
                )
                .disabled(self.busy || self.qr_scanning)
                .on_click(cx.listener(|app, _, window, cx| app.open_qr_scanner(window, cx))),
            )
            .child(
                button("pair-paste", "Paste invitation")
                    .disabled(self.busy)
                    .on_click(cx.listener(|app, _, window, cx| {
                        app.paste_pairing_invitation(window, cx);
                    })),
            )
            .children(hint(false));
        let pair = button(
            "pair",
            if self.busy {
                "Connecting…"
            } else {
                "Pair with host"
            },
        )
        .disabled(self.busy)
        .on_click(cx.listener(|app, _, window, cx| app.start_pair(window, cx)));
        let manual = arcade::card(palette)
            .child(keyboard_on_tap(
                Input::new(&self.address).min_h(px(arcade::TOUCH_TARGET)).disabled(self.busy),
                self.address.read(cx).focus_handle(cx),
            ))
            .child(keyboard_on_tap(
                Input::new(&self.code).min_h(px(arcade::TOUCH_TARGET)).disabled(self.busy),
                self.code.read(cx).focus_handle(cx),
            ))
            .child(muted(
                "Paste an invitation link, or enter the host address and its pairing code. Leave the code blank if the host is waiting for a device.",
            ))
            .children(hint(true))
            .child(pair);
        let display = arcade::card(palette)
            .child(self.text_size_button(cx))
            .child(self.appearance_button(cx))
            .child(self.reduce_motion_setting("pair-reduce-motion", cx))
            .child(self.enter_key_button(cx))
            .when(cfg!(debug_assertions), |card| {
                card.child(
                    button("pair-input-test", "Input test")
                        .on_click(cx.listener(|app, _, window, cx| app.open_probe(window, cx))),
                )
            });
        let form = scroll("pair-form")
            .child(hero)
            .when(self.hosts.iter().any(|host| host.legacy), |form| {
                form.child(arcade::banner(
                    palette,
                    Tone::Warning,
                    "PAIR AGAIN",
                    ox_host_web::LEGACY_TAILSCALE_HELP,
                    cx,
                ))
                .child(
                    button("pair-old-hosts", "Paired hosts")
                        .disabled(self.busy)
                        .on_click(cx.listener(|app, _, window, cx| app.open_hosts(window, cx))),
                )
            })
            .when(self.unreadable_storage, |view| {
                view.child(arcade::banner(
                    palette,
                    Tone::Error,
                    "RECOVERY",
                    "The pairing data saved on this phone is unreadable. Reset it to pair again.",
                    cx,
                ))
                .child(
                    button(
                        "reset-pairing",
                        if self.busy { "Resetting…" } else { "Reset pairing data" },
                    )
                    .disabled(self.busy)
                    .on_click(cx.listener(|app, _, window, cx| app.reset_storage(window, cx))),
                )
            })
            .when(self.damaged_pairing.is_some(), |view| {
                view.child(arcade::banner(
                    palette,
                    Tone::Warning,
                    "RECOVERY",
                    "The device key or session saved for this pairing is damaged. Remove that pairing and pair with the host again.",
                    cx,
                ))
                .child(
                    button(
                        "discard-damaged-pairing",
                        if self.busy { "Removing…" } else { "Remove damaged pairing" },
                    )
                    .disabled(self.busy)
                    .on_click(cx.listener(|app, _, window, cx| app.reset_damaged_pairing(window, cx))),
                )
            })
            .child(arcade::section_rule(palette, "MANUAL PAIRING", cx))
            .child(manual)
            .child(arcade::section_rule(palette, "DISPLAY & INPUT", cx))
            .child(display);
        #[cfg(all(target_os = "android", feature = "native-pairing-prototype"))]
        let form = form.child(
            button("native-pairing", "Try Android pairing form")
                .disabled(self.busy)
                .on_click(cx.listener(|app, _, window, cx| app.open_native_pairing(0, window, cx))),
        );
        form
    }

    /// Home on a host that does not store projects.
    fn folder_list_header(
        &self,
        entity: &Entity<Self>,
        window: &Window,
        cx: &App,
    ) -> impl IntoElement {
        let palette = Palette::get(cx);
        let project_count = self.directory.projects.len();
        let projects_heading = if project_count == 0 {
            "PROJECTS".to_owned()
        } else {
            format!("PROJECTS · {project_count}")
        };
        // Browse is specific to folder-only hosts.
        column().pb_2()
            .child(
                div().flex().items_center().gap_2()
                    .when(self.busy, |row| row.child(arcade::status_pill(palette, Tone::Warning, "SYNCING", cx)))
                    .child(button("browse-folders", "Browse")
                        .flex_1()
                        .disabled(self.busy)
                        .on_click(window.listener_for(entity, |app, _, window, cx| {
                            app.open_browse(window, cx)
                        }))),
            )
            .children(self.saved_home_note(entity, window, cx))
            .children(self.needs_you_action(entity, window))
            .children(self.catalog_reconnect_action(entity, window, cx))
            .when(self.browsing_unavailable, |view| {
                view.child(arcade::banner(
                    palette,
                    Tone::Warning,
                    "HOST UPDATE",
                    "This host does not offer folder browsing. Update OX on the host, then try again.",
                    cx,
                ))
            })
            .child(arcade::section_rule(palette, projects_heading, cx))
            .when(!self.busy && self.directory.projects.is_empty(), |view| {
                view.child(
                    arcade::card(palette)
                        .items_center()
                        .py(px(18.))
                        .child(self.pet_ox.clone())
                        .child(arcade::eyebrow(palette, Tone::Accent, "NO PROJECTS YET", cx))
                        .child(
                            div()
                                .text_sm()
                                .text_color(rgb(palette.muted))
                                .child("Tap Browse above to pick a folder on this host."),
                        ),
                )
            })
    }

    fn project_folder_row(
        &self,
        path: &std::path::Path,
        status: catalog::ProjectStatus,
        entity: &Entity<Self>,
        window: &Window,
        cx: &App,
    ) -> impl IntoElement {
        let palette = Palette::get(cx);
        let project = path.to_owned();
        let label = path
            .file_name()
            .unwrap_or(path.as_os_str())
            .to_string_lossy()
            .into_owned();
        let subtitle = compact_project_path(path);
        let border = match status {
            catalog::ProjectStatus::NeedsApproval => palette.warning,
            catalog::ProjectStatus::Live => palette.success,
            catalog::ProjectStatus::Idle => palette.line,
        };
        let badge = match status {
            catalog::ProjectStatus::NeedsApproval => Some((Tone::Warning, "NEEDS YOU")),
            catalog::ProjectStatus::Live => Some((Tone::Success, "LIVE")),
            catalog::ProjectStatus::Idle => None,
        };
        let active_bg = arcade::pressed_card_bg(palette);
        arcade::card(palette)
            .id((
                gpui::ElementId::from("project-folder"),
                SharedString::from(path.to_string_lossy().into_owned()),
            ))
            .min_h(px(58.))
            .py(px(10.))
            .px(px(12.))
            .gap(px(4.))
            .border_color(rgb(border))
            .active(move |style| style.bg(rgb(active_bg)).border_color(rgb(palette.accent)))
            .on_click(window.listener_for(entity, move |app, _, window, cx| {
                arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                app.interrupt_tap();
                app.project = Some(project.clone());
                app.navigate(Screen::Routes, window, cx);
            }))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(rgb(palette.fg))
                            .child(label),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .when_some(badge, |row, (tone, text)| {
                                row.child(arcade::status_pill(palette, tone, text, cx))
                            })
                            .child(
                                div()
                                    .font_family(cx.theme().mono_font_family.clone())
                                    .text_sm()
                                    .text_color(rgb(palette.muted))
                                    .child("›"),
                            ),
                    ),
            )
            .child(
                div()
                    .font_family(cx.theme().mono_font_family.clone())
                    .text_xs()
                    .truncate()
                    .text_color(rgb(palette.muted))
                    .child(subtitle),
            )
    }

    fn text_size_button(&self, cx: &mut Context<Self>) -> Button {
        button(
            "open-text-size",
            format!("Text size · {}", self.text_size.label()),
        )
        .on_click(cx.listener(|app, _, window, cx| app.open_text_size(window, cx)))
    }

    fn open_text_size(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        arcade::haptics::trigger(arcade::haptics::Haptic::Light);
        self.text_size_back = self.screen;
        self.navigate(Screen::TextSize, window, cx);
    }

    fn appearance_button(&self, cx: &mut Context<Self>) -> Button {
        button(
            "open-appearance",
            format!("Appearance · {}", self.appearance.label()),
        )
        .on_click(cx.listener(|app, _, window, cx| app.open_appearance(window, cx)))
    }

    fn open_appearance(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        arcade::haptics::trigger(arcade::haptics::Haptic::Light);
        self.appearance_back = self.screen;
        self.navigate(Screen::Appearance, window, cx);
    }

    /// A switch whose on state means motion is reduced, either by this phone
    /// or by the app's own choice. The phone's setting is authoritative, so
    /// the switch cannot turn motion back on while it is active.
    fn reduce_motion_setting(&self, id: &'static str, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = Palette::get(cx);
        let phone_reduces = self.phone_motion_allowed == Some(false);
        let next = if self.reduce_motion.reduces() {
            ReduceMotion::System
        } else {
            ReduceMotion::Reduced
        };
        div()
            .id((id, 0_u32))
            .flex()
            .flex_col()
            .justify_center()
            .gap(px(2.))
            .min_h(px(arcade::TOUCH_TARGET))
            .when(!phone_reduces, |row| {
                row.on_click(cx.listener(move |app, _, _, cx| app.set_reduce_motion(next, cx)))
            })
            .child(
                Switch::new(id)
                    .label("Reduce motion")
                    .checked(self.reduce_motion.reduces() || phone_reduces)
                    .disabled(phone_reduces)
                    .on_change(cx.listener(move |app, _: &bool, _, cx| {
                        app.set_reduce_motion(next, cx);
                    })),
            )
            .when(phone_reduces, |row| {
                row.child(
                    div()
                        .text_xs()
                        .text_color(rgb(palette.muted))
                        .child("Reduced by this phone's accessibility setting."),
                )
            })
    }

    fn set_confirm_host_removal(
        &mut self,
        choice: preferences::ConfirmHostRemoval,
        cx: &mut Context<Self>,
    ) {
        if self.confirm_host_removal == choice {
            return;
        }
        arcade::haptics::trigger(arcade::haptics::Haptic::Light);
        self.confirm_host_removal = choice;
        if !choice.confirms() {
            self.settings_ui.remove_paired_host.cancel();
        }
        self.error = preferences::save_confirm_host_removal(choice)
            .err()
            .map(|_| "Could not save the confirmation choice for the next launch.".into());
        cx.notify();
    }

    fn set_reduce_motion(&mut self, reduce_motion: ReduceMotion, cx: &mut Context<Self>) {
        if self.reduce_motion == reduce_motion {
            return;
        }
        arcade::haptics::trigger(arcade::haptics::Haptic::Light);
        self.reduce_motion = reduce_motion;
        self.refresh_motion(cx);
        self.error = preferences::save_reduce_motion(reduce_motion)
            .err()
            .map(|_| "Could not save the motion choice for the next launch.".into());
        cx.notify();
    }

    fn motion_allowed(&self) -> bool {
        self.reduce_motion
            .motion_allowed(self.phone_motion_allowed)
            .unwrap_or(false)
    }

    fn refresh_motion(&mut self, cx: &mut Context<Self>) {
        if arcade::refresh_motion(cx, self.motion_allowed()) {
            self.arcade_runner.update(cx, Runner::motion_changed);
            self.lobby_ox.update(cx, Runner::motion_changed);
        }
    }

    fn appearance_screen(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = Palette::get(cx);
        scroll("appearance")
            .child(arcade::section_rule(palette, "OX ARCADE THEME", cx))
            .child(
                div()
                    .text_sm()
                    .text_color(rgb(palette.muted))
                    .child("System follows this phone's light or dark setting."),
            )
            .children(
                Appearance::ALL
                    .into_iter()
                    .enumerate()
                    .map(|(index, appearance)| {
                        let selected = self.appearance == appearance;
                        arcade::tappable_card(("phone-appearance", index), palette, selected)
                            .aria_label(appearance.accessibility_label())
                            .on_click(cx.listener(move |app, _, _, cx| {
                                arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                                app.set_appearance(appearance, cx);
                            }))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .gap_2()
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .truncate()
                                            .font_weight(gpui::FontWeight::SEMIBOLD)
                                            .text_color(rgb(palette.fg))
                                            .child(appearance.label()),
                                    )
                                    .when(selected, |row| {
                                        row.child(arcade::status_pill(
                                            palette,
                                            Tone::Accent,
                                            "CURRENT",
                                            cx,
                                        ))
                                    }),
                            )
                    }),
            )
    }

    fn set_appearance(&mut self, appearance: Appearance, cx: &mut Context<Self>) {
        if self.appearance == appearance {
            return;
        }
        self.appearance = appearance;
        self.apply_appearance(cx);
        self.error = preferences::save_appearance(appearance)
            .err()
            .map(|_| "Could not save appearance for the next launch.".into());
        cx.notify();
    }

    fn resolved_font_px(&self) -> f32 {
        #[cfg(target_os = "ios")]
        {
            self.text_size.base_font_px()
        }
        #[cfg(target_os = "android")]
        {
            self.text_size.android_font_px(
                (self.text_size == TextSize::Default)
                    .then(crate::android_text_scale::font_px)
                    .flatten(),
            )
        }
    }

    /// Repaints the app, the native surfaces and the system bars in the OX
    /// Arcade house palette for the current choice.
    fn apply_appearance(&self, cx: &mut Context<Self>) {
        let dark = self.appearance.resolves_dark(platform_is_dark());
        #[cfg(target_os = "ios")]
        {
            ios_appearance::apply(self.appearance.ios_style_code());
            ios_appearance::apply_text_size(self.text_size);
        }
        arcade::apply_theme(cx, dark, self.resolved_font_px(), self.motion_allowed());
        self.markdown_cache.borrow_mut().clear();
        #[cfg(target_os = "android")]
        set_android_system_chrome(cx, dark);
    }

    /// Applies a new phone appearance only while the System choice is active,
    /// so an explicit Light or Dark choice stays fixed.
    fn sync_platform_appearance(&mut self, cx: &mut Context<Self>) {
        if self.appearance != Appearance::System {
            return;
        }
        if cx.theme().is_dark() == platform_is_dark() {
            return;
        }
        self.apply_appearance(cx);
        cx.notify();
    }

    fn enter_key_label(&self) -> &'static str {
        match self.enter_key {
            EnterKey::NewLine => "New line",
            EnterKey::Send => "Send",
        }
    }

    fn enter_key_button(&self, cx: &mut Context<Self>) -> Button {
        button(
            "open-enter-key",
            format!("Hardware Enter key · {}", self.enter_key_label()),
        )
        .on_click(cx.listener(|app, _, window, cx| app.open_enter_key(window, cx)))
    }

    fn open_enter_key(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        arcade::haptics::trigger(arcade::haptics::Haptic::Light);
        self.enter_key_back = self.screen;
        self.navigate(Screen::EnterKey, window, cx);
    }

    fn enter_key_screen(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = Palette::get(cx);
        scroll("enter-key")
            .child(arcade::section_rule(palette, "HARDWARE KEYBOARD", cx))
            .child(
                div()
                    .text_sm()
                    .text_color(rgb(palette.muted))
                    .child("Choose what Enter does in the conversation composer when a hardware keyboard is connected."),
            )
            .children(EnterKey::ALL.into_iter().enumerate().map(|(index, key)| {
                let selected = self.enter_key == key;
                arcade::tappable_card(("enter-key-choice", index), palette, selected)
                    .on_click(cx.listener(move |app, _, _, cx| {
                        arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                        app.set_enter_key(key, cx);
                    }))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_color(rgb(palette.fg))
                                    .child(key.label()),
                            )
                            .when(selected, |row| {
                                row.child(arcade::status_pill(palette, Tone::Accent, "CURRENT", cx))
                            }),
                    )
            }))
    }

    fn set_enter_key(&mut self, key: EnterKey, cx: &mut Context<Self>) {
        if self.enter_key == key {
            return;
        }
        self.enter_key = key;
        #[cfg(target_os = "android")]
        self.composer.update(cx, |state, cx| {
            state.set_submit_on_enter(key == EnterKey::Send, cx);
        });
        self.error = preferences::save_enter_key(key)
            .err()
            .map(|_| "Could not save the Enter key choice for the next launch.".into());
        cx.notify();
    }

    fn apply_text_size(&self, cx: &mut Context<Self>) {
        #[cfg(target_os = "ios")]
        ios_appearance::apply_text_size(self.text_size);
        let font_px = self.resolved_font_px();
        if cx.theme().font_size != px(font_px) {
            arcade::apply_font_size(cx, font_px);
            self.markdown_cache.borrow_mut().clear();
            cx.notify();
        }
    }

    #[cfg(target_os = "android")]
    fn sync_android_text_size(&self, cx: &mut Context<Self>) {
        if self.text_size == TextSize::Default {
            self.apply_text_size(cx);
        }
    }

    fn text_size_screen(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = Palette::get(cx);
        #[cfg(target_os = "ios")]
        let detail = "Default also follows your iPhone's text size in the message box.";
        #[cfg(target_os = "android")]
        let detail = "System follows Android. Larger and Largest use fixed sizes.";
        scroll("text-size")
            .child(arcade::section_rule(palette, "TEXT SCALE", cx))
            .child(div().text_sm().text_color(rgb(palette.muted)).child(detail))
            .children(TextSize::ALL.into_iter().enumerate().map(|(index, size)| {
                let selected = self.text_size == size;
                arcade::tappable_card(("phone-text-size", index), palette, selected)
                    .aria_label(size.accessibility_label())
                    .on_click(cx.listener(move |app, _, _, cx| {
                        arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                        app.set_text_size(size, cx);
                    }))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_color(rgb(palette.fg))
                                    .child(size.label()),
                            )
                            .when(selected, |row| {
                                row.child(arcade::status_pill(palette, Tone::Accent, "CURRENT", cx))
                            }),
                    )
            }))
    }

    fn set_text_size(&mut self, size: TextSize, cx: &mut Context<Self>) {
        if self.text_size == size {
            return;
        }
        self.text_size = size;
        self.apply_text_size(cx);
        self.error = preferences::save_text_size(size)
            .err()
            .map(|_| "Could not save text size for the next launch.".into());
        cx.notify();
    }

    /// The saved hosts on this phone. Each row shows only the canonical origin
    /// and whether it is the host this app currently holds; the local pairing
    /// reference stays internal and no host is contacted to draw the list.
    fn hosts_screen(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = Palette::get(cx);
        scroll("paired-hosts")
            .track_scroll(&self.tab_scroll)
            .when(self.all_hosts_offered() && !self.reordering(Screen::Hosts), |view| {
                view.child(
                    button("all-hosts-home", "All hosts")
                        .selected(self.all_hosts_selected())
                        .disabled(self.busy)
                        .accessibility_label("Show threads from all hosts on Home")
                        .on_click(cx.listener(|app, _, window, cx| {
                            arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                            app.set_home_scope(crate::all_hosts::ScopeChoice::All, window, cx);
                            app.navigate(Screen::Projects, window, cx);
                        })),
                )
            })
            .when_some(self.fleet_overview(cx), |view, overview| view.child(overview))
            .child(self.host_list_heading("PAIRED HOSTS", Screen::Hosts, cx))
            .when(self.reordering(Screen::Hosts), |view| {
                view.child(self.host_order_editor(cx))
            })
            .when(self.hosts.is_empty() && self.hosts_refresh.is_some(), |view| {
                view.child(arcade::card(palette).child("Loading hosts…"))
            })
            .when(self.hosts.is_empty() && self.hosts_refresh.is_none(), |view| {
                view.child(
                    arcade::card(palette)
                        .items_center()
                        .py(px(18.))
                        .child(self.pet_ox.clone())
                        .child(
                            div()
                                .text_sm()
                                .text_color(rgb(palette.muted))
                                .child("No hosts are saved on this phone yet."),
                        ),
                )
            })
            .children(
                (!self.reordering(Screen::Hosts))
                    .then(|| self.ordered_hosts())
                    .into_iter()
                    .flatten()
                    .enumerate()
                    .map(|(index, host)| {
                let pairing = host.pairing.clone();
                let title = host
                    .name
                    .clone()
                    .unwrap_or_else(|| ox_host_web::short_address(&host.origin));
                if host.legacy {
                    // An old pairing cannot be opened; it can only be removed.
                    return arcade::card(palette)
                        .border_color(rgb(palette.line))
                        .child(
                            div()
                                .truncate()
                                .text_sm()
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .child(title),
                        )
                        .child(
                            div()
                                .text_sm()
                                .text_color(rgb(palette.muted))
                                .child(ox_host_web::LEGACY_TAILSCALE_HELP),
                        )
                        .child(
                            button(("remove-legacy-host", index), "Remove")
                                .disabled(self.busy)
                                .on_click(cx.listener(move |app, _, window, cx| {
                                    app.remove_tailscale_host(pairing.clone(), window, cx);
                                })),
                        );
                }
                let current = self.pairing.as_deref() == Some(host.pairing.as_str());
                let open = current && self.client.is_some();
                arcade::card(palette)
                    .border_color(rgb(if open {
                        palette.success
                    } else if current {
                        palette.accent
                    } else {
                        palette.line
                    }))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .flex_col()
                                    .child(
                                        div()
                                            .truncate()
                                            .text_sm()
                                            .font_weight(gpui::FontWeight::SEMIBOLD)
                                            .child(title),
                                    )
                                    .when(host.name.is_some(), |column| {
                                        column.child(
                                            div()
                                                .truncate()
                                                .font_family(cx.theme().mono_font_family.clone())
                                                .text_xs()
                                                .text_color(rgb(palette.muted))
                                                .child(ox_host_web::short_address(&host.origin)),
                                        )
                                    }),
                            )
                            .when(current, |row| {
                                row.child(arcade::status_pill(
                                    palette,
                                    if open { Tone::Success } else { Tone::Accent },
                                    if open { "ACTIVE" } else { "CURRENT" },
                                    cx,
                                ))
                            }),
                    )
                    .children(self.fleet_host_reading(&host.pairing, cx))
                    .children(self.fleet_host_usage(&host.pairing, index, cx))
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap_2()
                            .children(self.fleet_host_actions(&host.pairing, index, open, cx)),
                    )
            }))
            .children(self.fleet_current_host_actions(cx))
            .when(self.hosts.iter().filter(|host| !host.legacy).count() == 1, |view| {
                view.child(arcade::card(palette).child(
                    "Pair an always-on machine so you can check work and run routines while your laptop sleeps.",
                ))
            })
            .child(
                arcade::primary_keycap(button("add-host", "Pair a host"), palette)
                    .disabled(self.busy)
                    .on_click(cx.listener(|app, _, window, cx| app.add_host(window, cx))),
            )
    }

    fn folders_screen(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = Palette::get(cx);
        let view = scroll("host-folders");
        if self.browsing_unavailable {
            return view.child(arcade::banner(
                palette,
                Tone::Warning,
                "HOST UPDATE",
                "This host does not offer folder browsing. Update OX on the host, then try again.",
                cx,
            ));
        }
        let Some(folders) = self.folders.as_ref() else {
            return view
                .when(self.busy, |view| {
                    view.child(
                        arcade::card(palette).child(
                            div()
                                .text_sm()
                                .text_color(rgb(palette.muted))
                                .child("Loading folders…"),
                        ),
                    )
                })
                .when(!self.busy, |view| {
                    view.child(arcade::banner(
                        palette,
                        Tone::Error,
                        "FOLDERS",
                        "Could not load the host's folders.",
                        cx,
                    ))
                    .child(
                        arcade::primary_keycap(button("retry-folders", "Try again"), palette)
                            .w_full()
                            .on_click(
                                cx.listener(|app, _, window, cx| {
                                    app.browse(None, None, window, cx)
                                }),
                            ),
                    )
                });
        };
        let here = folders.path.clone();
        let busy = self.busy;
        let can_create = self.directory.support.create_folder;
        view.child(
            arcade::card(palette)
                .child(arcade::eyebrow(palette, Tone::Accent, "CURRENT FOLDER", cx))
                .child(arcade::mono_well(palette, cx).child(folders.path.display().to_string()))
                .when_some(folders.parent.clone(), |card, parent| {
                    card.child(
                        button("parent-folder", "Parent folder")
                            .w_full()
                            .disabled(busy)
                            .on_click(cx.listener(move |app, _, window, cx| {
                                app.browse(Some(parent.clone()), None, window, cx);
                            })),
                    )
                })
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap_2()
                        .child(
                            button(
                                "toggle-hidden-folders",
                                if self.show_hidden_folders {
                                    "Hide dotfiles"
                                } else {
                                    "Show dotfiles"
                                },
                            )
                            .disabled(busy)
                            .on_click(cx.listener({
                                let path = here.clone();
                                move |app, _, window, cx| {
                                    arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                                    app.show_hidden_folders = !app.show_hidden_folders;
                                    app.browse(Some(path.clone()), None, window, cx);
                                }
                            })),
                        )
                        .when(can_create, |row| {
                            row.child(
                                button("new-folder-open", "New folder")
                                    .disabled(busy)
                                    .on_click(cx.listener(|app, _, window, cx| {
                                        arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                                        if app.new_folder.is_none() {
                                            let input = cx.new(|cx| {
                                                InputState::new(window, cx)
                                                    .placeholder("Folder name")
                                            });
                                            let focus = input.read(cx).focus_handle(cx);
                                            let sub = cx.subscribe_in(
                                                &input,
                                                window,
                                                |_, _, event, window, cx| {
                                                    keyboard(event, window, cx);
                                                },
                                            );
                                            app.new_folder = Some((input, sub));
                                            window.on_next_frame(move |window, cx| {
                                                focus.focus(window, cx)
                                            });
                                            cx.notify();
                                        }
                                    })),
                            )
                        }),
                )
                .when_some(
                    self.new_folder.as_ref().filter(|_| can_create),
                    |card, (input, _)| {
                        let input = input.clone();
                        let parent = here.clone();
                        let focus = input.read(cx).focus_handle(cx);
                        card.child(keyboard_on_tap(
                            Input::new(&input)
                                .min_h(px(arcade::TOUCH_TARGET))
                                .disabled(busy),
                            focus,
                        ))
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .gap_2()
                                .child(
                                    button("create-folder-confirm", "Create folder")
                                        .flex_1()
                                        .disabled(busy)
                                        .on_click(cx.listener(move |app, _, window, cx| {
                                            let name = input.read(cx).value().to_string();
                                            app.create_remote_folder(
                                                parent.clone(),
                                                name,
                                                window,
                                                cx,
                                            );
                                        })),
                                )
                                .child(
                                    button("create-folder-cancel", "Cancel")
                                        .disabled(busy)
                                        .on_click(cx.listener(|app, _, _, cx| {
                                            if app.new_folder.take().is_some() {
                                                gpui_mobile::hide_keyboard();
                                            }
                                            cx.notify();
                                        })),
                                ),
                        )
                    },
                )
                .child(self.folder_actions(here, cx)),
        )
        .child(arcade::section_rule(palette, "SUBFOLDERS", cx))
        .when(busy, |view| {
            view.child(
                arcade::card(palette).child(
                    div()
                        .text_sm()
                        .text_color(rgb(palette.muted))
                        .child("Loading folders…"),
                ),
            )
        })
        .when(!busy && folders.folders.is_empty(), |view| {
            view.child(
                arcade::card(palette).child(
                    div()
                        .text_sm()
                        .text_color(rgb(palette.muted))
                        .child("This folder has no subfolders."),
                ),
            )
        })
        .children(folders.folders.iter().enumerate().map(|(index, name)| {
            let path = folders.path.join(name);
            let label = name.clone();
            arcade::tappable_card(("folder", index), palette, false)
                .justify_center()
                .on_click(cx.listener(move |app, _, window, cx| {
                    if !busy {
                        arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                        app.browse(Some(path.clone()), None, window, cx);
                    }
                }))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .min_w_0()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(rgb(palette.fg))
                                .child(label),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .font_family(cx.theme().mono_font_family.clone())
                                .text_sm()
                                .text_color(rgb(palette.muted))
                                .child("›"),
                        ),
                )
        }))
        .when(folders.more, |view| {
            let path = folders.path.clone();
            let after = folders.folders.last().cloned().unwrap_or_default();
            view.child(
                button("more-folders", "More folders")
                    .w_full()
                    .disabled(busy)
                    .on_click(cx.listener(move |app, _, window, cx| {
                        app.browse(Some(path.clone()), Some(after.clone()), window, cx);
                    })),
            )
        })
    }

    fn routes_screen(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = Palette::get(cx);
        let pick = self.route_pick;
        let stores_default = self.directory.support.new_thread_route;
        let default = self
            .directory
            .new_thread_route
            .as_ref()
            .filter(|_| stores_default);
        let preferred = self.route_picker_preferred();
        // Rows marked CURRENT: the folder's open route, or the draft's route.
        let current_selected: Vec<Route> = match pick {
            RoutePick::Folder => self
                .scope
                .as_ref()
                .filter(|scope| self.project.as_ref() == Some(&scope.project))
                .map(|scope| scope.route.clone())
                .into_iter()
                .collect(),
            RoutePick::Draft => self.scope.iter().map(|scope| scope.route.clone()).collect(),
            // The default carries its own DEFAULT mark (`route_default_mark`).
            RoutePick::NewThread | RoutePick::Default => Vec::new(),
        };
        let on_pick: route_selector::RouteCallback = match pick {
            RoutePick::Folder => Rc::new(|app, route, window, cx| {
                app.interrupt_tap();
                if let Some(project) = app.project.clone() {
                    let scope = Scope { project, route };
                    if app.scope.as_ref() == Some(&scope)
                        && app
                            .store()
                            .is_some_and(|store| !matches!(store.state(), Connection::Closed(_)))
                    {
                        app.navigate(Screen::Sessions, window, cx);
                    } else {
                        app.connect_scope(scope, window, cx);
                    }
                }
            }),
            RoutePick::NewThread | RoutePick::Draft => Rc::new(|app, route, window, cx| {
                if app.projects_ui.make_default {
                    app.set_new_thread_default(Some(route.clone()), window, cx);
                }
                app.open_new_thread_on(route, window, cx);
            }),
            RoutePick::Default => Rc::new(|app, route, window, cx| {
                app.set_new_thread_default(Some(route), window, cx);
            }),
        };
        let mut view = scroll("routes");
        if pick != RoutePick::Default
            && let Some(project) = self.project.as_ref()
        {
            view = view.child(self.route_project_card(project, cx));
        }
        if pick != RoutePick::Folder
            && let Some(route) = default
                .filter(|route| !crate::new_thread_route::offered(route, &self.directory.routes))
        {
            view = view.child(arcade::banner(
                palette,
                Tone::Warning,
                "DEFAULT UNAVAILABLE",
                format!(
                    "The default for new threads, {}, is not offered by this host now. Choose a route below, or make another one the default.",
                    crate::new_thread_route::title(route)
                ),
                cx,
            ));
        }
        if pick == RoutePick::Draft {
            view = view.child(
                div()
                    .text_sm()
                    .text_color(rgb(palette.muted))
                    .child("Before the first message, the draft moves to the route you choose, in the same folder."),
            );
        }
        if stores_default && matches!(pick, RoutePick::NewThread | RoutePick::Draft) {
            let on = self.projects_ui.make_default;
            view = view.child(
                arcade::selectable_card(palette, on)
                    .id("route-make-default")
                    .min_h(px(arcade::TOUCH_TARGET))
                    .on_click(cx.listener(|app, _, _, cx| {
                        app.projects_ui.make_default = !app.projects_ui.make_default;
                        cx.notify();
                    }))
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .child(
                                div()
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_color(rgb(palette.fg))
                                    .child("Use as default for new threads"),
                            )
                            .when(on, |row| {
                                row.child(arcade::status_pill(palette, Tone::Accent, "ON", cx))
                            }),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(palette.muted))
                            .child("The route you choose below also becomes the host's default, marked DEFAULT."),
                    ),
            );
        }
        if pick == RoutePick::Default {
            let none = default.is_none();
            view = view
                .child(arcade::section_rule(palette, "DEFAULT FOR NEW THREADS", cx))
                .child(
                    div()
                        .text_sm()
                        .text_color(rgb(palette.muted))
                        .child("Shared by every phone and desktop paired with this host. You can still choose another route for any thread."),
                )
                .child(
                    arcade::selectable_card(palette, none)
                        .id("new-thread-no-default")
                        .min_h(px(arcade::TOUCH_TARGET))
                        .on_click(cx.listener(move |app, _, window, cx| {
                            if !app.busy && app.directory.new_thread_route.is_some() {
                                app.set_new_thread_default(None, window, cx);
                            }
                        }))
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .justify_between()
                                .gap_2()
                                .child(
                                    div()
                                        .font_weight(gpui::FontWeight::SEMIBOLD)
                                        .text_color(rgb(palette.fg))
                                        .child("No default (ask / last used)"),
                                )
                                .when(none, |row| {
                                    row.child(arcade::status_pill(palette, Tone::Accent, "DEFAULT", cx))
                                }),
                        ),
                );
        }
        view.child(self.route_selector(
            "routes",
            &self.directory.routes,
            preferred.as_ref(),
            &current_selected,
            route_selector::ActionMode::Open,
            self.busy,
            "Configure a runtime on the host, then refresh projects.",
            on_pick,
            cx,
        ))
    }

    /// The route the picker opens on for what it is choosing.
    fn route_picker_preferred(&self) -> Option<Route> {
        let last = || {
            self.last_route
                .clone()
                .or_else(|| self.scope.as_ref().map(|scope| scope.route.clone()))
        };
        match self.route_pick {
            RoutePick::Folder => last(),
            RoutePick::Draft => self.scope.as_ref().map(|scope| scope.route.clone()),
            RoutePick::NewThread => match self.new_thread_route() {
                crate::new_thread_route::Start::Open(route, _) => Some(route),
                crate::new_thread_route::Start::Ask { .. } => last(),
            },
            RoutePick::Default => self.directory.new_thread_route.clone().or_else(last),
        }
    }

    /// Where the Routes screen's Back control goes: the screen it was opened
    /// from, falling back to the picker kind's historical destination.
    fn routes_back(&self) -> Screen {
        routes_back(self.route_back, self.route_pick)
    }

    /// Whether the route selector marks `route` as the host's default for new
    /// threads: only on the Routes screen while it picks for a new thread, a
    /// draft or the default itself.
    pub(super) fn route_default_mark(&self, route: &Route) -> bool {
        self.screen == Screen::Routes
            && self.route_pick != RoutePick::Folder
            && self.directory.support.new_thread_route
            && self.directory.new_thread_route.as_ref() == Some(route)
    }

    fn route_project_card(&self, project: &std::path::Path, cx: &mut Context<Self>) -> gpui::Div {
        let palette = Palette::get(cx);
        let name = project
            .file_name()
            .unwrap_or(project.as_os_str())
            .to_string_lossy()
            .into_owned();
        let defined = self.defined_owner(project);
        let name = defined.map_or(name, |p| p.name.clone());
        let settings = defined.map(|p| p.id.clone());
        arcade::card(palette)
            .child(arcade::eyebrow(palette, Tone::Accent, "PROJECT", cx))
            .child(
                div()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(rgb(palette.fg))
                    .truncate()
                    .child(name),
            )
            .child(
                div()
                    .font_family(cx.theme().mono_font_family.clone())
                    .text_xs()
                    .truncate()
                    .text_color(rgb(palette.muted))
                    .child(project.display().to_string()),
            )
            .when_some(settings, |card, id| {
                card.child(
                    button("project-settings", "Project settings")
                        .w_full()
                        .disabled(self.busy)
                        .on_click(cx.listener(move |app, _, window, cx| {
                            app.open_project_screen(id.clone(), window, cx);
                        })),
                )
            })
    }

    /// Settings' "New threads" entry: the host's default harness and provider.
    /// Hidden on a host that does not store one.
    fn new_threads_setting(&self, cx: &mut Context<Self>) -> Option<gpui::Stateful<gpui::Div>> {
        let summary = crate::new_thread_route::default_summary(
            self.directory.support.new_thread_route,
            self.directory.new_thread_route.as_ref(),
            &self.directory.routes,
        )?;
        let enabled = !self.busy;
        let row = Self::settings_disclosure(
            "new-threads-default",
            "New threads",
            summary,
            None,
            enabled,
            Palette::get(cx),
            cx,
        );
        Some(if enabled {
            row.on_click(cx.listener(|app, _, window, cx| {
                arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                app.route_pick = RoutePick::Default;
                app.navigate(Screen::Routes, window, cx);
            }))
        } else {
            row
        })
    }

    /// The header's harness and provider control where main's Model button is
    /// not shown. On a draft (no message yet) it opens the route picker, which
    /// moves the draft and its text to the chosen route in the same folder. In a
    /// started conversation without model choices it opens the same Routes
    /// screen as the Model screen's "Switch harness or route". When the Model
    /// button is shown, that button is the one way to change route.
    fn route_control(&self, model_button: bool, cx: &mut Context<Self>) -> Option<Button> {
        if model_button {
            return None;
        }
        let scope = self.scope.as_ref()?;
        let draft = self.owner().is_none();
        if !draft && self.store().is_none() {
            return None;
        }
        let label = route_picker::conversation_model_label(&scope.route, None);
        let title = crate::new_thread_route::title(&scope.route);
        Some(
            button("conversation-route", label)
                .max_w_full()
                .disabled(self.busy)
                .accessibility_label(if draft {
                    format!(
                        "Harness and provider: {title}. Choose another before the first message"
                    )
                } else {
                    format!("Harness and provider: {title}. Switch harness or route")
                })
                .on_click(cx.listener(move |app, _, window, cx| {
                    window.blur(cx);
                    app.interrupt_tap();
                    let Some(project) = app.scope.as_ref().map(|s| s.project.clone()) else {
                        return;
                    };
                    app.project = Some(project);
                    if app.owner().is_none() {
                        app.route_pick = RoutePick::Draft;
                    }
                    app.navigate(Screen::Routes, window, cx);
                })),
        )
    }

    fn toggle_sessions_branch(&mut self, key: (Scope, String), currently_expanded: bool) {
        self.sessions_fold.toggle(key, currently_expanded);
        self.sessions_signature = None;
    }

    fn sessions_screen(&mut self, cx: &Context<Self>) -> impl IntoElement {
        let signature = self.store().map(|store| {
            let waiting = store.asks().iter().filter_map(|ask| ask.thread.clone());
            let live = store.threads().iter().filter_map(|thread| {
                (store
                    .transcript(&thread.id)
                    .is_some_and(|t| t.active_turn().is_some())
                    || thread
                        .status
                        .as_ref()
                        .is_some_and(|status| status.kind == "active"))
                .then(|| thread.id.clone())
            });
            session_tree::store_tree_signature(store.catalog_revision(), waiting, live)
        });
        if signature != self.sessions_signature {
            if let (Some(store), Some(scope)) = (self.store(), self.scope.clone()) {
                let mut inputs = store
                    .threads()
                    .iter()
                    .map(|thread| {
                        let origin = store.origin(&thread.id);
                        let (role, parent) =
                            self.projects_ui.thread_lineage(&scope, thread, origin);
                        let waiting = store
                            .asks()
                            .iter()
                            .any(|ask| ask.thread.as_deref() == Some(thread.id.as_str()));
                        let running = !waiting
                            && (store
                                .transcript(&thread.id)
                                .is_some_and(|t| t.active_turn().is_some())
                                || thread
                                    .status
                                    .as_ref()
                                    .is_some_and(|status| status.kind == "active"));
                        TreeInput {
                            key: (scope.clone(), thread.id.clone()),
                            item: thread.clone(),
                            title: thread.title().to_owned(),
                            role,
                            parent,
                            updated_at: thread.updated_at,
                            running,
                            waiting,
                            matched: true,
                        }
                    })
                    .collect();
                session_tree::attach_saved_ancestors(
                    &mut inputs,
                    self.projects_ui.history(),
                    |candidate, view| {
                        candidate == &scope
                            && !store.archived_threads().contains(&view.id)
                            && !self.catalog.archived_id(candidate, &view.id)
                    },
                    |scope, view| {
                        if !view.capabilities.iter().any(|cap| cap == "open") {
                            return None;
                        }
                        let thread = ox_desk_core::store::replica::row(view)?;
                        if thread.id != view.id || thread.cwd != scope.project {
                            return None;
                        }
                        let (role, origin) = session_tree::classify_session(view);
                        Some(TreeInput {
                            key: (scope.clone(), thread.id.clone()),
                            title: thread.title().to_owned(),
                            updated_at: view.updated_at,
                            parent: session_tree::parent_lookup(
                                scope,
                                origin.as_ref(),
                                session_tree::session_parent_id(view),
                            ),
                            item: thread,
                            role,
                            running: false,
                            waiting: false,
                            matched: false,
                        })
                    },
                );
                let (mut rows, counts) = session_tree::build_tree(
                    inputs,
                    catalog_rows::Sort::Recent,
                    false,
                    &self.sessions_fold,
                );
                if let Some(first) = counts.first_unattached
                    && !self.sessions_other_workers_open
                {
                    rows.truncate(first);
                }
                let mut keys: Vec<_> = rows.iter().map(|node| Some(node.item.id.clone())).collect();
                if let Some(first) = counts.first_unattached {
                    keys.insert(first, None);
                }
                self.sessions_rows = rows;
                self.sessions_counts = counts;
                self.sessions_list.replace(keys);
            } else {
                self.sessions_rows.clear();
                self.sessions_counts = TreeCounts::default();
                self.sessions_list.replace(Vec::new());
            }
            self.sessions_signature = signature;
        }
        let view = cx.weak_entity();
        mobile_list(self.sessions_list.list.clone(), move |index, window, cx| {
            let Some(entity) = view.upgrade() else {
                return div().into_any_element();
            };
            let app = entity.read(cx);
            if index == 0 {
                return app.sessions_header(&entity, window, cx).into_any_element();
            }
            let Some(store) = app.store() else {
                return div().into_any_element();
            };
            let mut row_index = index - 1;
            if let Some(first) = app.sessions_counts.first_unattached {
                if row_index == first {
                    let action = if app.sessions_other_workers_open {
                        "Hide"
                    } else {
                        "Show"
                    };
                    return button(
                        "sessions-other-workers",
                        format!(
                            "{action} {}",
                            session_tree::other_workers_label(
                                app.sessions_counts.unattached,
                                app.sessions_counts.unattached_waiting
                            )
                        ),
                    )
                    .min_h(px(arcade::TOUCH_TARGET))
                    .w_full()
                    .on_click(window.listener_for(&entity, |app, _, _, cx| {
                        app.sessions_other_workers_open = !app.sessions_other_workers_open;
                        app.sessions_signature = None;
                        cx.notify();
                    }))
                    .into_any_element();
                }
                if row_index > first {
                    row_index -= 1;
                }
            }
            if let Some(node) = app.sessions_rows.get(row_index) {
                #[cfg(all(target_os = "ios", target_abi = "sim"))]
                scroll_test::record_row(index);
                app.session_row(index, store, node, &entity, window, cx)
                    .into_any_element()
            } else if store.has_more() {
                button("more-conversations", "Load more conversations")
                    .on_click(window.listener_for(&entity, |app, _, window, cx| {
                        app.action(Action::MoreThreads, window, cx);
                    }))
                    .into_any_element()
            } else {
                div().into_any_element()
            }
        })
    }

    fn sessions_header(
        &self,
        entity: &Entity<Self>,
        window: &Window,
        cx: &App,
    ) -> impl IntoElement {
        let palette = Palette::get(cx);
        let store = self.store();
        let terminal_project = self.terminal_project().cloned();
        let terminal_pairing = self
            .client
            .as_ref()
            .map(|client| client.local_pairing_id().to_owned());
        let route_cartridge = self
            .scope
            .as_ref()
            .map(|scope| arcade::cartridge_for_route(&scope.route))
            .unwrap_or(ox_desk_core::cartridge::Cartridge::Codex);
        column()
            .pb_2()
            .when_some(self.scope.as_ref(), |view, scope| {
                let project_name = scope
                    .project
                    .file_name()
                    .unwrap_or(scope.project.as_os_str())
                    .to_string_lossy()
                    .into_owned();
                let (route_title, route_subtitle) = route_picker::compact_route_parts(&scope.route);
                let switch_project = scope.project.clone();
                view.child(
                    arcade::card(palette)
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(8.))
                                .min_w_0()
                                .child(arcade::cartridge(palette, route_cartridge, true))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .font_weight(gpui::FontWeight::SEMIBOLD)
                                        .text_color(rgb(palette.fg))
                                        .child(project_name),
                                ),
                        )
                        .child(
                            div()
                                .pl(px(22.))
                                .min_w_0()
                                .truncate()
                                .text_xs()
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(rgb(palette.accent))
                                .child(format!("{route_title} · {route_subtitle}")),
                        )
                        .child(
                            div()
                                .pl(px(22.))
                                .font_family(cx.theme().mono_font_family.clone())
                                .text_xs()
                                .truncate()
                                .text_color(rgb(palette.muted))
                                .child(scope.project.display().to_string()),
                        )
                        .child(
                            button("sessions-switch-route", "Switch harness or route")
                                .w_full()
                                .disabled(self.busy)
                                .on_click(window.listener_for(
                                    entity,
                                    move |app, _, window, cx| {
                                        app.interrupt_tap();
                                        app.project = Some(switch_project.clone());
                                        app.navigate(Screen::Routes, window, cx);
                                    },
                                )),
                        ),
                )
            })
            .when(!self.recovery.in_progress(), |view| {
                view.child(self.connection(entity, window, cx))
            })
            .child(
                self.primary_action(button("new-conversation", "New conversation"), palette)
                    .w_full()
                    .disabled(self.recovery.refused())
                    .on_click(window.listener_for(entity, |app, _, window, cx| {
                        app.interrupt_tap();
                        app.begin_new_draft();
                        app.navigate(Screen::Conversation, window, cx);
                        app.refresh_conversation(window, cx);
                    })),
            )
            .child(
                button("project-terminal", "Project terminal")
                    .w_full()
                    .disabled(self.busy || terminal_project.is_none() || terminal_pairing.is_none())
                    .accessibility_label("Open the terminal for this project")
                    .on_click(window.listener_for(entity, move |app, _, window, cx| {
                        if app.screen == Screen::Sessions
                            && app.terminal_project() == terminal_project.as_ref()
                            && app.client.as_ref().is_some_and(|client| {
                                terminal_pairing.as_deref() == Some(client.local_pairing_id())
                            })
                        {
                            app.open_project_terminal(window, cx);
                        }
                    })),
            )
            .child(arcade::section_rule(
                palette,
                if self.sessions_counts.workers > 0 {
                    let lead_noun = if self.sessions_counts.leads == 1 {
                        "LEAD"
                    } else {
                        "LEADS"
                    };
                    let worker_noun = if self.sessions_counts.workers == 1 {
                        "WORKER"
                    } else {
                        "WORKERS"
                    };
                    format!(
                        "CONVERSATIONS · {} {lead_noun} · {} {worker_noun}",
                        self.sessions_counts.leads, self.sessions_counts.workers
                    )
                } else {
                    "CONVERSATIONS".into()
                },
                cx,
            ))
            .when(
                store.is_some_and(|store| store.threads().is_empty()),
                |view| {
                    view.child(
                        arcade::card(palette)
                            .items_center()
                            .py(px(20.))
                            .child(self.pet_ox.clone())
                            .child(arcade::eyebrow(
                                palette,
                                Tone::Accent,
                                "READY · PRESS START",
                                cx,
                            ))
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(rgb(palette.muted))
                                    .child("No conversations on this route yet."),
                            ),
                    )
                },
            )
    }

    fn session_row(
        &self,
        index: usize,
        store: &Store,
        node: &TreeRow<ThreadRow>,
        entity: &Entity<Self>,
        window: &Window,
        cx: &App,
    ) -> impl IntoElement {
        let palette = Palette::get(cx);
        let thread = &node.item;
        let route_cartridge = self
            .scope
            .as_ref()
            .map(|scope| arcade::cartridge_for_route(&scope.route))
            .unwrap_or(ox_desk_core::cartridge::Cartridge::Codex);
        let id = thread.id.clone();
        let key = node.key.clone();
        let open = move |app: &mut Self, window: &mut Window, cx: &mut Context<Self>| {
            arcade::haptics::trigger(arcade::haptics::Haptic::Light);
            if app
                .store()
                .is_some_and(|store| store.catalog_row(&key.1).is_some())
            {
                app.open_thread(key.1.clone(), window, cx);
            } else {
                app.open_catalog_row(key.0.clone(), key.1.clone(), window, cx);
            }
        };
        let own_waiting = store
            .asks()
            .iter()
            .any(|ask| ask.thread.as_deref() == Some(id.as_str()));
        let own_live = store
            .transcript(&id)
            .is_some_and(|t| t.active_turn().is_some())
            || thread
                .status
                .as_ref()
                .is_some_and(|status| status.kind == "active");
        let is_subordinate = node.depth > 0 || node.role.is_subordinate();
        let waiting = own_waiting || (!node.expanded && node.rollup.waiting > 0);
        let live = !waiting && (own_live || (!node.expanded && node.rollup.running > 0));
        let border = if waiting {
            palette.warning
        } else if live {
            palette.success
        } else {
            palette.line
        };

        if is_subordinate {
            let indent = px((node.depth.min(2) as f32) * 16.);
            let has_children = node.rollup.children > 0;
            let toggle_key = node.key.clone();
            let expanded = node.expanded;
            let branch_tone = if node.rollup.waiting > 0 {
                Tone::Warning
            } else if node.rollup.running > 0 {
                Tone::Success
            } else {
                Tone::Muted
            };
            let branch_bg = arcade::mix(palette.bg, palette.panel, 38);
            let branch_label = node.rollup.branch_label(expanded);
            let bottom_pad = if node.is_last_sibling && !expanded {
                px(8.)
            } else {
                px(4.)
            };
            let rail = if waiting {
                palette.warning
            } else if live {
                palette.success
            } else {
                palette.line_strong
            };
            let recessed = arcade::mix(palette.bg, palette.panel, 55);
            let active_bg = arcade::pressed_card_bg(palette);
            let eyebrow_text = match (node.role.eyebrow(), node.parent_label.as_deref()) {
                (Some(role), Some(parent)) => format!("{role} · {parent}"),
                (Some(role), None) => role,
                (None, Some(parent)) => format!("WORKER · {parent}"),
                (None, None) => "WORKER".into(),
            };
            let eyebrow_tone = if waiting {
                Tone::Warning
            } else if live {
                Tone::Success
            } else {
                Tone::Muted
            };
            return column().pb(bottom_pad).pl(indent).child(
                div()
                    .flex()
                    .flex_row()
                    .overflow_hidden()
                    .rounded(px(arcade::CARD_RADIUS))
                    .bg(rgb(recessed))
                    .border_1()
                    .border_color(rgb(border))
                    .child(arcade::stripe(rail))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .id((
                                        gpui::ElementId::from("thread"),
                                        SharedString::from(id.clone()),
                                    ))
                                    .flex()
                                    .flex_col()
                                    .min_h(px(arcade::TOUCH_TARGET))
                                    .justify_center()
                                    .gap(px(4.))
                                    .pl(px(10.))
                                    .pr(px(12.))
                                    .py(px(8.))
                                    .active(move |style| style.bg(rgb(active_bg)))
                                    .on_click(
                                        window.listener_for(entity, move |app, _, window, cx| {
                                            open(app, window, cx)
                                        }),
                                    )
                                    .child(arcade::eyebrow(palette, eyebrow_tone, eyebrow_text, cx))
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap(px(8.))
                                            .min_w_0()
                                            .child(arcade::cartridge(
                                                palette,
                                                ox_desk_core::cartridge::Cartridge::Worker,
                                                waiting || live,
                                            ))
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .min_w_0()
                                                    .truncate()
                                                    .text_sm()
                                                    .font_weight(gpui::FontWeight::MEDIUM)
                                                    .text_color(rgb(palette.fg))
                                                    .child(thread.title().to_owned()),
                                            )
                                            .when(waiting, |row| {
                                                row.child(arcade::status_pill(
                                                    palette,
                                                    Tone::Warning,
                                                    "NEEDS YOU",
                                                    cx,
                                                ))
                                            })
                                            .when(live, |row| {
                                                row.child(arcade::status_pill(
                                                    palette,
                                                    Tone::Success,
                                                    "LIVE",
                                                    cx,
                                                ))
                                            })
                                            .child(
                                                div()
                                                    .flex_shrink_0()
                                                    .font_family(
                                                        cx.theme().mono_font_family.clone(),
                                                    )
                                                    .text_sm()
                                                    .text_color(rgb(palette.muted))
                                                    .child("›"),
                                            ),
                                    )
                                    .when(!thread.preview.is_empty(), |row| {
                                        row.child(
                                            div()
                                                .pl(px(22.))
                                                .min_w_0()
                                                .text_xs()
                                                .truncate()
                                                .text_color(rgb(palette.muted))
                                                .child(thread.preview.clone()),
                                        )
                                    }),
                            )
                            .when(has_children, |col| {
                                col.child(div().h(px(1.)).w_full().bg(rgb(palette.line)))
                                    .child(
                                        div()
                                            .id(("session-branch", index))
                                            .flex()
                                            .items_center()
                                            .min_h(px(arcade::TOUCH_TARGET))
                                            .pl(px(10.))
                                            .pr(px(12.))
                                            .py(px(8.))
                                            .bg(rgb(branch_bg))
                                            .active(move |style| style.bg(rgb(active_bg)))
                                            .on_click(window.listener_for(
                                                entity,
                                                move |app, _, _, cx| {
                                                    arcade::haptics::trigger(
                                                        arcade::haptics::Haptic::Light,
                                                    );
                                                    app.toggle_sessions_branch(
                                                        toggle_key.clone(),
                                                        expanded,
                                                    );
                                                    cx.notify();
                                                },
                                            ))
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .min_w_0()
                                                    .truncate()
                                                    .font_family(
                                                        cx.theme().mono_font_family.clone(),
                                                    )
                                                    .text_xs()
                                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                                    .text_color(rgb(branch_tone.color(palette)))
                                                    .child(branch_label),
                                            ),
                                    )
                            }),
                    ),
            );
        }

        let active_bg = arcade::pressed_card_bg(palette);
        let has_children = node.rollup.children > 0;
        let toggle_key = node.key.clone();
        let expanded = node.expanded;
        let branch_tone = if node.rollup.waiting > 0 {
            Tone::Warning
        } else if node.rollup.running > 0 {
            Tone::Success
        } else {
            Tone::Muted
        };
        let branch_bg = arcade::mix(palette.bg, palette.panel, 45);
        let branch_label = node.rollup.branch_label(expanded);
        column().pb_2().child(
            arcade::card(palette)
                .p(px(0.))
                .gap(px(0.))
                .overflow_hidden()
                .border_color(rgb(border))
                .child(
                    div()
                        .id((
                            gpui::ElementId::from("thread"),
                            SharedString::from(id.clone()),
                        ))
                        .flex()
                        .flex_col()
                        .min_h(px(arcade::TOUCH_TARGET))
                        .justify_center()
                        .gap(px(4.))
                        .px(px(12.))
                        .py(px(10.))
                        .active(move |style| style.bg(rgb(active_bg)))
                        .on_click(
                            window.listener_for(entity, move |app, _, window, cx| {
                                open(app, window, cx)
                            }),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(8.))
                                .min_w_0()
                                .child(arcade::cartridge(palette, route_cartridge, waiting || live))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .font_weight(gpui::FontWeight::SEMIBOLD)
                                        .text_color(rgb(palette.fg))
                                        .child(thread.title().to_owned()),
                                )
                                .when(waiting, |row| {
                                    row.child(arcade::status_pill(
                                        palette,
                                        Tone::Warning,
                                        "NEEDS YOU",
                                        cx,
                                    ))
                                })
                                .when(!waiting && live, |row| {
                                    row.child(arcade::status_pill(
                                        palette,
                                        Tone::Success,
                                        "LIVE",
                                        cx,
                                    ))
                                })
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .font_family(cx.theme().mono_font_family.clone())
                                        .text_sm()
                                        .text_color(rgb(palette.muted))
                                        .child("›"),
                                ),
                        )
                        .when(!thread.preview.is_empty(), |row| {
                            row.child(
                                div()
                                    .pl(px(22.))
                                    .min_w_0()
                                    .text_xs()
                                    .truncate()
                                    .text_color(rgb(palette.muted))
                                    .child(thread.preview.clone()),
                            )
                        }),
                )
                .when(has_children, |card| {
                    card.child(div().h(px(1.)).w_full().bg(rgb(palette.line)))
                        .child(
                            div()
                                .id(("session-branch", index))
                                .flex()
                                .items_center()
                                .min_h(px(arcade::TOUCH_TARGET))
                                .px(px(12.))
                                .py(px(8.))
                                .bg(rgb(branch_bg))
                                .active(move |style| style.bg(rgb(active_bg)))
                                .on_click(window.listener_for(entity, move |app, _, _, cx| {
                                    arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                                    app.toggle_sessions_branch(toggle_key.clone(), expanded);
                                    cx.notify();
                                }))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .font_family(cx.theme().mono_font_family.clone())
                                        .text_xs()
                                        .font_weight(gpui::FontWeight::SEMIBOLD)
                                        .text_color(rgb(branch_tone.color(palette)))
                                        .child(branch_label),
                                ),
                        )
                }),
        )
    }

    fn open_starred_models(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone().filter(|_| !self.busy) else {
            return;
        };
        self.starred_models =
            Some(cx.new(|cx| crate::starred_models::StarredModels::new(client, window, cx)));
        self.navigate(Screen::StarredModels, window, cx);
    }

    fn open_providers(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.screen == Screen::ProviderKeys
            && let Some(providers) = self.providers.clone()
        {
            providers.update(cx, |providers, cx| providers.load(window, cx));
            self.navigate(Screen::Providers, window, cx);
            return;
        }
        let Some(client) = self.client.clone() else {
            return;
        };
        let providers = cx.new(|cx| crate::providers::Providers::new(client, window, cx));
        cx.subscribe_in(
            &providers,
            window,
            |app, _, key: &crate::providers::AddKey, window, cx| {
                app.open_provider_keys(Some(key.0.clone()), window, cx)
            },
        )
        .detach();
        self.providers = Some(providers);
        self.navigate(Screen::Providers, window, cx);
    }

    fn open_advanced_configuration(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone().filter(|_| !self.busy) else {
            return;
        };
        self.advanced_configuration = Some(cx.new(|cx| {
            crate::advanced_configuration::AdvancedConfiguration::new(client, window, cx)
        }));
        self.navigate(Screen::AdvancedConfiguration, window, cx);
    }

    /// One grouped disclosure row on Settings: title, live subtitle, optional
    /// status pill and a right-aligned chevron.
    fn settings_disclosure(
        id: impl Into<gpui::ElementId>,
        title: impl Into<SharedString>,
        subtitle: impl Into<SharedString>,
        pill: Option<(&'static str, Tone)>,
        enabled: bool,
        palette: Palette,
        cx: &App,
    ) -> gpui::Stateful<gpui::Div> {
        let id = id.into();
        let title: SharedString = title.into();
        let subtitle: SharedString = subtitle.into();
        let mut top = div().flex().items_center().gap_2().min_w_0().child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(rgb(palette.fg))
                .child(title),
        );
        if let Some((label, tone)) = pill {
            top = top.child(arcade::status_pill(palette, tone, label, cx));
        }
        top = top.child(
            div()
                .flex_shrink_0()
                .font_family(cx.theme().mono_font_family.clone())
                .text_sm()
                .text_color(rgb(palette.muted))
                .child("›"),
        );
        let row = if enabled {
            arcade::tappable_card(id, palette, false)
        } else {
            arcade::selectable_card(palette, false).id(id)
        };
        row.when(!enabled, |row| row.opacity(0.55))
            .child(top)
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_xs()
                    .text_color(rgb(palette.muted))
                    .child(subtitle),
            )
    }

    fn settings_screen(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = Palette::get(cx);
        let connected = self.client.is_some();
        // Notifications are set up per paired host, so they need one open.
        #[cfg(all(target_os = "android", feature = "android-fcm"))]
        let android_alert_controls =
            connected.then(|| self.android_alerts_controls(cx).into_any_element());
        #[cfg(not(all(target_os = "android", feature = "android-fcm")))]
        let android_alert_controls: Option<AnyElement> = None;
        #[cfg(target_os = "ios")]
        let notification_controls =
            connected.then(|| self.notification_controls(cx).into_any_element());
        #[cfg(not(target_os = "ios"))]
        let notification_controls: Option<AnyElement> = None;
        let terminal_pairing = self
            .client
            .as_ref()
            .map(|client| client.local_pairing_id().to_owned());
        let host_label = self
            .directory
            .host_name
            .as_deref()
            .filter(|name| !name.trim().is_empty())
            .unwrap_or(self.origin.as_str())
            .to_owned();
        let busy = self.busy;
        let running_count = self.running.process_count();
        let facts = &self.settings_ui.facts;
        let reading_facts = self.status.is_some();
        let devices_pending = facts.devices.map_or(0, |(_, pending)| pending);
        let updates_subtitle = settings_ui::updates_summary(
            self.updates
                .status
                .as_ref()
                .map(|status| status.installed.as_str()),
            self.updates.reading(),
            self.updates
                .status
                .as_ref()
                .is_some_and(|status| status.scheduled),
        );
        let update_pill = self
            .updates
            .status
            .as_ref()
            .is_some_and(|status| status.scheduled)
            .then_some(("PENDING", Tone::Warning));
        let providers_subtitle = settings_ui::providers_summary(facts.providers, reading_facts);
        let api_keys_subtitle = settings_ui::api_keys_summary(facts.api_keys, reading_facts);
        let starred_subtitle = settings_ui::starred_summary(self.favorite_models.len());
        let devices_subtitle = settings_ui::devices_summary(facts.devices, reading_facts);
        let devices_pill = (devices_pending > 0).then_some(("PENDING", Tone::Warning));
        let running_pill = running_count
            .filter(|count| *count > 0)
            .map(|_| ("RUNNING", Tone::Success));
        let mut codex_account = self.chatgpt_account();
        let mut claude_account = self.claude_account();
        let mut antigravity_account = self.antigravity_account();
        if !connected {
            for account in [
                &mut codex_account,
                &mut claude_account,
                &mut antigravity_account,
            ] {
                account.unavailable = true;
                account.checking = false;
            }
        }
        let codex_pill = settings_ui::account_status(&codex_account);
        let claude_pill = settings_ui::account_status(&claude_account);
        let antigravity_pill = settings_ui::account_status(&antigravity_account);
        let account_error = self.account_error().map(str::to_owned);

        let switch_host = arcade::tappable_card("settings-switch-host", palette, false)
            .on_click(cx.listener(|app, _, window, cx| {
                arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                app.open_hosts(window, cx);
            }))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .min_w_0()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .gap(px(2.))
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_color(rgb(palette.fg))
                                    .child(if connected {
                                        host_label.clone()
                                    } else {
                                        "No host open".to_owned()
                                    }),
                            )
                            .when(connected && host_label != self.origin, |row| {
                                row.child(
                                    div()
                                        .min_w_0()
                                        .truncate()
                                        .font_family(cx.theme().mono_font_family.clone())
                                        .text_xs()
                                        .text_color(rgb(palette.muted))
                                        .child(self.origin.clone()),
                                )
                            }),
                    )
                    .when(connected, |row| {
                        row.child(arcade::status_pill(palette, Tone::Accent, "HOST", cx))
                    })
                    .child(
                        div()
                            .flex_shrink_0()
                            .font_family(cx.theme().mono_font_family.clone())
                            .text_sm()
                            .text_color(rgb(palette.muted))
                            .child(if connected {
                                "Switch ›"
                            } else {
                                "Choose a host ›"
                            }),
                    ),
            );

        let host_details_row = Self::settings_disclosure(
            "settings-host-details",
            "Host details",
            host_label.clone(),
            None,
            true,
            palette,
            cx,
        )
        .on_click(cx.listener(|app, _, window, cx| {
            arcade::haptics::trigger(arcade::haptics::Haptic::Light);
            app.navigate(Screen::HostDetails, window, cx);
            host_details::refresh(app, window, cx);
        }));
        // The path this phone has to the host now, as the Hosts tab shows it.
        let connection_summary = self
            .client
            .as_ref()
            .and_then(|client| ox_host_web::iroh_link::reach(client.origin()))
            .map_or_else(
                || "Path, round trip and relay".to_owned(),
                |reach| reach.short(),
            );
        let host_connection_row = Self::settings_disclosure(
            "settings-host-connection",
            "Host connection",
            connection_summary,
            None,
            true,
            palette,
            cx,
        )
        .on_click(cx.listener(|app, _, window, cx| {
            arcade::haptics::trigger(arcade::haptics::Haptic::Light);
            app.navigate(Screen::Connection, window, cx);
            host_connection::refresh(app, window, cx);
        }));
        let sessions_row = Self::settings_disclosure(
            "settings-agents-sessions",
            "Agents & sessions",
            self.details.sessions_summary(),
            None,
            true,
            palette,
            cx,
        )
        .on_click(cx.listener(|app, _, window, cx| {
            arcade::haptics::trigger(arcade::haptics::Haptic::Light);
            app.navigate(Screen::AgentsSessions, window, cx);
            host_details::refresh_sessions(app, window, cx);
        }));
        let running_row = Self::settings_disclosure(
            "settings-running",
            "Running processes",
            settings_ui::running_summary(running_count, self.running.reading()),
            running_pill,
            true,
            palette,
            cx,
        )
        .on_click(cx.listener(|app, _, window, cx| {
            arcade::haptics::trigger(arcade::haptics::Haptic::Light);
            app.navigate(Screen::Running, window, cx);
            running::refresh(app, window, cx);
        }));
        let updates_row = Self::settings_disclosure(
            "settings-host-updates",
            "Host updates",
            updates_subtitle,
            update_pill,
            true,
            palette,
            cx,
        )
        .on_click(cx.listener(|app, _, window, cx| {
            arcade::haptics::trigger(arcade::haptics::Haptic::Light);
            app.navigate(Screen::Updates, window, cx);
            updates::refresh(app, window, cx);
        }));
        let paired_devices = Self::settings_disclosure(
            "settings-paired-devices",
            "Paired devices",
            devices_subtitle,
            devices_pill,
            true,
            palette,
            cx,
        )
        .on_click(cx.listener(|app, _, window, cx| {
            arcade::haptics::trigger(arcade::haptics::Haptic::Light);
            app.navigate(Screen::Devices, window, cx);
            devices::refresh(app, window, cx);
        }));
        let worker_links_enabled = !busy && connected;
        let worker_links = Self::settings_disclosure(
            "settings-worker-links",
            "Worker links",
            "Hosts that share work with this one",
            None,
            worker_links_enabled,
            palette,
            cx,
        );
        let worker_links = if worker_links_enabled {
            worker_links.on_click(cx.listener(|app, _, window, cx| {
                arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                app.open_worker_links(window, cx);
            }))
        } else {
            worker_links
        };
        let host_terminal_enabled = !busy && terminal_pairing.is_some();
        let host_terminal = Self::settings_disclosure(
            "settings-host-terminal",
            "Host terminal",
            "Resume or start a terminal on this host",
            None,
            host_terminal_enabled,
            palette,
            cx,
        );
        let host_terminal = if host_terminal_enabled {
            host_terminal.on_click(cx.listener(move |app, _, window, cx| {
                arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                app.open_host_terminal(terminal_pairing.as_deref(), window, cx);
            }))
        } else {
            host_terminal
        };

        let account_row = |id: &'static str,
                           kind: ox_desk_core::cartridge::Cartridge,
                           label: &'static str,
                           pill: (&'static str, Tone),
                           screen: Screen|
         -> gpui::Stateful<gpui::Div> {
            arcade::tappable_card(
                SharedString::from(format!("settings-account-{id}")),
                palette,
                false,
            )
            .on_click(cx.listener(move |app, _, window, cx| {
                arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                app.navigate(screen, window, cx);
                app.refresh_sign_in_status(window, cx);
            }))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .min_w_0()
                    .child(arcade::cartridge(palette, kind, true))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(rgb(palette.fg))
                            .child(label),
                    )
                    .child(arcade::status_pill(palette, pill.1, pill.0, cx))
                    .child(
                        div()
                            .flex_shrink_0()
                            .font_family(cx.theme().mono_font_family.clone())
                            .text_sm()
                            .text_color(rgb(palette.muted))
                            .child("›"),
                    ),
            )
        };
        let chatgpt_row = account_row(
            "chatgpt",
            ox_desk_core::cartridge::Cartridge::Codex,
            "ChatGPT · Codex",
            codex_pill,
            Screen::ChatGpt,
        );
        let claude_row = account_row(
            "claude",
            ox_desk_core::cartridge::Cartridge::Claude,
            "Claude Code",
            claude_pill,
            Screen::Claude,
        );
        let antigravity_row = account_row(
            "antigravity",
            ox_desk_core::cartridge::Cartridge::Antigravity,
            "Antigravity · Google ACP",
            antigravity_pill,
            Screen::Antigravity,
        );

        let providers_enabled = !busy && connected;
        let providers = Self::settings_disclosure(
            "settings-providers",
            "Providers",
            providers_subtitle,
            None,
            providers_enabled,
            palette,
            cx,
        );
        let providers = if providers_enabled {
            providers.on_click(cx.listener(|app, _, window, cx| {
                arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                app.open_providers(window, cx);
            }))
        } else {
            providers
        };
        let starred_enabled = !busy && connected;
        let starred_models = Self::settings_disclosure(
            "settings-starred-models",
            "Starred models",
            starred_subtitle,
            None,
            starred_enabled,
            palette,
            cx,
        );
        let starred_models = if starred_enabled {
            starred_models.on_click(cx.listener(|app, _, window, cx| {
                arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                app.open_starred_models(window, cx);
            }))
        } else {
            starred_models
        };
        let web_search_enabled = !busy && connected;
        let web_search_subtitle = settings_ui::web_search_summary(self.web_search_enabled);
        let web_search_pill =
            (self.web_search_enabled == Some(true)).then_some(("ON", Tone::Success));
        let web_search = Self::settings_disclosure(
            "settings-web-search",
            "Web search",
            web_search_subtitle,
            web_search_pill,
            web_search_enabled,
            palette,
            cx,
        );
        let web_search = if web_search_enabled {
            web_search.on_click(cx.listener(|app, _, window, cx| {
                arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                app.open_web_search(window, cx);
            }))
        } else {
            web_search
        };
        let api_keys_enabled = !busy && connected;
        let api_keys = Self::settings_disclosure(
            "settings-api-keys",
            "API keys",
            api_keys_subtitle,
            None,
            api_keys_enabled,
            palette,
            cx,
        );
        let api_keys = if api_keys_enabled {
            api_keys.on_click(cx.listener(|app, _, window, cx| {
                arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                app.open_provider_keys(None, window, cx);
            }))
        } else {
            api_keys
        };
        let key_transfer = Self::settings_disclosure(
            "settings-key-transfer",
            "Send API keys",
            "Copy keys from this host to another host",
            None,
            connected,
            palette,
            cx,
        );
        let key_transfer = if connected {
            key_transfer.on_click(cx.listener(|app, _, window, cx| {
                arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                app.open_key_transfer(window, cx);
            }))
        } else {
            key_transfer
        };

        let memory_row = Self::settings_disclosure(
            "settings-memory",
            "OX Memory",
            "Global, host, and project notes",
            None,
            connected,
            palette,
            cx,
        );
        let memory_row = if connected {
            memory_row.on_click(cx.listener(|app, _, window, cx| {
                arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                app.open_host_memory(window, cx);
            }))
        } else {
            memory_row
        };

        let advanced_enabled = !busy && connected;
        let advanced = Self::settings_disclosure(
            "settings-advanced",
            "Advanced configuration",
            "Raw host configuration documents",
            None,
            advanced_enabled,
            palette,
            cx,
        );
        let advanced = if advanced_enabled {
            advanced.on_click(cx.listener(|app, _, window, cx| {
                arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                app.open_advanced_configuration(window, cx);
            }))
        } else {
            advanced
        };

        // Device-local: which hosts Home's All hosts scope lists, and how much.
        let all_hosts_row = Self::settings_disclosure(
            "settings-all-hosts",
            "All hosts overview",
            self.all_hosts_summary(),
            None,
            true,
            palette,
            cx,
        )
        .on_click(cx.listener(|app, _, window, cx| {
            arcade::haptics::trigger(arcade::haptics::Haptic::Light);
            app.open_all_hosts_settings(window, cx);
        }));

        let text_size_row = Self::settings_disclosure(
            "open-text-size",
            "Text size",
            self.text_size.label(),
            None,
            true,
            palette,
            cx,
        )
        .on_click(cx.listener(|app, _, window, cx| app.open_text_size(window, cx)));
        let appearance_row = Self::settings_disclosure(
            "open-appearance",
            "Appearance",
            self.appearance.label(),
            None,
            true,
            palette,
            cx,
        )
        .on_click(cx.listener(|app, _, window, cx| app.open_appearance(window, cx)));
        let enter_key_row = Self::settings_disclosure(
            "open-enter-key",
            "Hardware Enter key",
            self.enter_key_label(),
            None,
            true,
            palette,
            cx,
        )
        .on_click(cx.listener(|app, _, window, cx| app.open_enter_key(window, cx)));
        let motion_card =
            arcade::card(palette).child(self.reduce_motion_setting("settings-reduce-motion", cx));
        let worktree_confirm = preferences::load_confirm_worktree_removal();
        let worktree_card = Self::settings_switch(
            "worktree-confirm-setting",
            "Ask before removing a worktree with local files",
            "Turn off to remove the folder and the files git does not track in one tap.",
            worktree_confirm.confirms(),
            false,
            palette,
            cx.listener(move |app, _: &bool, _, cx| {
                let next = if worktree_confirm.confirms() {
                    preferences::ConfirmWorktreeRemoval::Immediate
                } else {
                    preferences::ConfirmWorktreeRemoval::Confirm
                };
                app.error = preferences::save_confirm_worktree_removal(next)
                    .err()
                    .map(|_| "Could not save the worktree removal setting.".into());
                cx.notify();
            }),
        );
        let input_test = cfg!(debug_assertions).then(|| {
            button("settings-input-test", "Input test")
                .w_full()
                .on_click(cx.listener(|app, _, window, cx| app.open_probe(window, cx)))
        });

        let unlock_busy = self.device_protection_request.is_some();
        let unlock_switch = |protection: device_auth::Protection,
                             id: &'static str,
                             label: String,
                             cx: &mut Context<Self>| {
            div()
                .flex()
                .items_center()
                .min_h(px(arcade::TOUCH_TARGET))
                .child(
                    Switch::new(id)
                        .label(label)
                        .checked(protection.required())
                        .disabled(unlock_busy)
                        .on_change(cx.listener(move |app, required: &bool, window, cx| {
                            arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                            app.change_device_protection(protection, *required, window, cx);
                        })),
                )
        };
        let security_controls = arcade::card(palette)
            .child(arcade::eyebrow(palette, Tone::Accent, "DEVICE UNLOCK", cx))
            .child(unlock_switch(
                device_auth::Protection::Terminal,
                "terminal-protection",
                format!("Require {} for terminal", device_auth::METHOD),
                cx,
            ))
            .child(unlock_switch(
                device_auth::Protection::KeyTransfer,
                "key-transfer-protection",
                format!("Require {} to send API keys", device_auth::METHOD),
                cx,
            ))
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(palette.muted))
                    .child("Asks before opening a terminal or copying keys. It does not lock the rest of the app."),
            );

        let about_row = Self::settings_disclosure(
            "settings-about",
            "About OX Mobile",
            about::summary(),
            None,
            true,
            palette,
            cx,
        )
        .on_click(cx.listener(|app, _, window, cx| {
            arcade::haptics::trigger(arcade::haptics::Haptic::Light);
            app.navigate(Screen::About, window, cx);
        }));

        let confirm_removal = self.confirm_host_removal.confirms();
        let next_confirm = if confirm_removal {
            preferences::ConfirmHostRemoval::Immediate
        } else {
            preferences::ConfirmHostRemoval::Confirm
        };
        let confirm_removal_row = arcade::card(palette).child(
            div()
                .id(("confirm-remove-host-row", 0_u32))
                .flex()
                .flex_col()
                .justify_center()
                .gap(px(2.))
                .min_h(px(arcade::TOUCH_TARGET))
                .on_click(cx.listener(move |app, _, _, cx| {
                    app.set_confirm_host_removal(next_confirm, cx);
                }))
                .child(
                    Switch::new("confirm-remove-host")
                        .label("Confirm before removing a paired host")
                        .checked(confirm_removal)
                        .on_change(cx.listener(move |app, _: &bool, _, cx| {
                            app.set_confirm_host_removal(next_confirm, cx);
                        })),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(palette.muted))
                        .child("Turn off to remove a paired host and its drafts in one tap."),
                ),
        );
        let danger_card = if confirm_removal && self.settings_ui.remove_paired_host.is_armed() {
            arcade::card(palette)
                .border_color(rgb(palette.error))
                .child(arcade::banner(
                    palette,
                    Tone::Error,
                    "REVOKES PAIRING",
                    "Removing this host revokes its pairing on this phone and clears local drafts for it. Sessions stay on the host.",
                    cx,
                ))
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap_2()
                        .child(
                            button("forget-pairing-cancel", "Cancel")
                                .flex_1()
                                .disabled(busy)
                                .on_click(cx.listener(|app, _, _, cx| {
                                    app.settings_ui.remove_paired_host.cancel();
                                    cx.notify();
                                })),
                        )
                        .child(
                            button("forget-pairing-confirm", "Confirm remove")
                                .danger()
                                .flex_1()
                                .disabled(busy)
                                .on_click(cx.listener(|app, _, window, cx| {
                                    if !app.settings_ui.remove_paired_host.take() {
                                        return;
                                    }
                                    arcade::haptics::trigger(arcade::haptics::Haptic::Warning);
                                    app.forget(window, cx);
                                })),
                        ),
                )
        } else {
            arcade::card(palette)
                .border_color(rgb(palette.error))
                .child(
                    button("forget-pairing", "Remove paired host")
                        .w_full()
                        .danger()
                        .disabled(busy)
                        .on_click(cx.listener(|app, _, window, cx| {
                            arcade::haptics::trigger(arcade::haptics::Haptic::Warning);
                            if app.confirm_host_removal.confirms() {
                                app.settings_ui.remove_paired_host.arm();
                                cx.notify();
                            } else {
                                app.forget(window, cx);
                            }
                        })),
                )
        };

        // Keep each section a flat child of the scroll container so iOS stays
        // well within the main-thread stack budget while scrolling. Rows are
        // direct children, never nested inside a second card.
        let mut view = scroll("host-settings")
            .track_scroll(&self.settings_scroll)
            .child(switch_host);
        if connected {
            view = view
                .child(arcade::section_rule(palette, "HOST & FLEET", cx))
                .child(host_details_row)
                .child(host_connection_row)
                .child(sessions_row)
                .child(running_row)
                .child(updates_row)
                .child(paired_devices)
                .child(worker_links)
                .child(host_terminal)
                .child(self.outside_preview_setting(cx))
                .child(self.worktree_hooks_setting(cx))
                .child(host_details::service::settings_card(self, cx))
                .child(arcade::section_rule(palette, "ACCOUNTS & MODELS", cx))
                .child(chatgpt_row)
                .child(claude_row)
                .child(antigravity_row)
                .child(
                    button("refresh-sign-ins", "Refresh")
                        .w_full()
                        .accessibility_label("Refresh the host's saved agent accounts")
                        .on_click(cx.listener(|app, _, window, cx| {
                            arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                            app.refresh_sign_in_status(window, cx)
                        })),
                )
                .when_some(account_error, |view, error| {
                    view.child(arcade::banner_dismiss(
                        palette,
                        Tone::Error,
                        "ACCOUNT",
                        error,
                        "dismiss-account-error",
                        cx.listener(|app, _, _, cx| {
                            app.clear_account_error();
                            cx.notify();
                        }),
                        cx,
                    ))
                })
                .child(providers)
                .child(starred_models)
                .child(web_search)
                .child(api_keys)
                .child(key_transfer)
                .child(host_details::cache_compaction_settings_card(self, cx));
        }
        view = view.child(arcade::section_rule(palette, "WORKSPACE", cx));
        // The same group holds settings the host owns and settings only this
        // phone has, so each part says where it applies.
        if connected {
            view = view
                .child(arcade::eyebrow(
                    palette,
                    Tone::Muted,
                    // An address instead of a name would wrap over three lines.
                    if host_label == self.origin {
                        "ON THIS HOST".to_owned()
                    } else {
                        format!("ON {}", host_label.to_uppercase())
                    },
                    cx,
                ))
                .children(self.new_threads_setting(cx))
                .child(memory_row)
                .children(self.host_push_service_controls(cx))
                .child(arcade::eyebrow(palette, Tone::Muted, "ON THIS PHONE", cx));
        }
        view = view
            .children(android_alert_controls)
            .children(notification_controls)
            .child(all_hosts_row)
            .child(Self::settings_switch(
                "settings-mission-control",
                "Mission Control on Home",
                "Show decision-first Needs you, Ready for review, and Working cards on Home.",
                self.mission_control_enabled(),
                false,
                palette,
                cx.listener(|app, enabled: &bool, _, cx| {
                    arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                    app.set_mission_control_enabled(*enabled, cx);
                }),
            ))
            .child(text_size_row)
            .child(appearance_row)
            .child(motion_card)
            .child(enter_key_row)
            .child(Self::settings_switch(
                "queue-default",
                "Queue next during a turn",
                if self.queue_next {
                    "Queue next · Tap Steer to send immediately."
                } else {
                    "Steer now · Tap Queue to wait for completion."
                },
                self.queue_next,
                false,
                palette,
                cx.listener(|app, _: &bool, _, cx| {
                    match preferences::save_queue_next(!app.queue_next) {
                        Ok(()) => app.queue_next = !app.queue_next,
                        Err(e) => app.error = Some(e.to_string()),
                    }
                    cx.notify();
                }),
            ))
            .child(Self::settings_switch(
                "shared-checkout-rewind",
                "Allow rewind in shared checkouts",
                "Restoring files can overwrite changes from other active sessions.",
                self.allow_shared_checkout_rewind,
                false,
                palette,
                cx.listener(|app, _: &bool, _, cx| {
                    let next = !app.allow_shared_checkout_rewind;
                    match preferences::save_shared_restore(next) {
                        Ok(()) => app.allow_shared_checkout_rewind = next,
                        Err(e) => app.error = Some(e.to_string()),
                    }
                    cx.notify();
                }),
            ))
            .child(self.terminal_settings(palette, cx))
            .child(worktree_card)
            .child(security_controls)
            .children(input_test)
            .child(arcade::section_rule(palette, "ADVANCED", cx));
        if connected {
            view = view.child(advanced);
        }
        view.child(confirm_removal_row)
            .when(connected, |view| view.child(danger_card))
            .child(about_row)
    }

    /// Go to the top the next time Settings draws. Back from one of its rows
    /// does not call this, so the row that was tapped is still in view.
    fn reset_settings_scroll(&self) {
        self.settings_scroll.set_offset(gpui::point(px(0.), px(0.)));
    }

    #[cfg(all(
        feature = "paired-terminal-smoke",
        any(
            all(target_os = "ios", target_abi = "sim"),
            all(target_os = "android", debug_assertions)
        )
    ))]
    fn scroll_settings_by(&self, distance: f32, cx: &mut Context<Self>) {
        let mut offset = self.settings_scroll.offset();
        offset.y -= px(distance);
        self.settings_scroll.set_offset(offset);
        cx.notify();
    }

    /// Read what the Settings rows summarize, without touching the screens
    /// behind them: no busy state, no error and no polling.
    fn refresh_settings_rows(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.refresh_sign_in_status(window, cx);
        host_details::refresh_sessions_summary(self, window, cx);
        updates::read_quietly(self, window, cx);
        running::read_quietly(self, window, cx);
    }

    /// One on/off setting: the switch and what it does.
    fn settings_switch(
        id: &'static str,
        title: &'static str,
        caption: &'static str,
        checked: bool,
        disabled: bool,
        palette: Palette,
        on_change: impl Fn(&bool, &mut Window, &mut App) + 'static,
    ) -> gpui::Div {
        arcade::card(palette)
            .child(
                div()
                    .flex()
                    .items_center()
                    .min_h(px(arcade::TOUCH_TARGET))
                    .child(
                        Switch::new(id)
                            .label(title)
                            .checked(checked)
                            .disabled(disabled)
                            .on_change(on_change),
                    ),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(palette.muted))
                    .child(caption),
            )
    }

    fn pr_watch_card(
        &self,
        owner: Option<&str>,
        store: Option<&Store>,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> Option<gpui::Div> {
        let thread = owner?.to_owned();
        let pr = store?.pr_watch(&thread)?;
        let tone = if pr.checks_failed > 0 || pr.has_conflict() {
            Tone::Error
        } else if !pr.watching || pr.review_decision.as_deref() == Some("CHANGES_REQUESTED") {
            Tone::Warning
        } else if pr.checks_total > 0 && pr.checks_passed == pr.checks_total {
            Tone::Success
        } else {
            Tone::Accent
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
        let terminal_state = matches!(pr.state.as_str(), "MERGED" | "CLOSED");
        let mut actions = div().flex().flex_wrap().gap_2().child(
            button("mobile-pr-investigate", "Investigate")
                .min_h(px(arcade::TOUCH_TARGET))
                .on_click(cx.listener(move |app, _, window, cx| {
                    arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                    app.action(Action::InvestigatePr(inv_thread.clone()), window, cx);
                })),
        );
        if pr.watching {
            actions = actions.child(
                button("mobile-pr-stop-watching", "Stop watching")
                    .min_h(px(arcade::TOUCH_TARGET))
                    .on_click(cx.listener(move |app, _, window, cx| {
                        arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                        app.action(
                            Action::StopWatchingPr(stop_thread.clone(), None),
                            window,
                            cx,
                        );
                    })),
            );
        } else if !terminal_state {
            actions = actions.child(
                button("mobile-pr-resume-watching", "Resume watching")
                    .min_h(px(arcade::TOUCH_TARGET))
                    .on_click(cx.listener(move |app, _, window, cx| {
                        arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                        app.action(
                            Action::WatchPr(resume_thread.clone(), resume_spec.clone()),
                            window,
                            cx,
                        );
                    })),
            );
        }
        Some(
            arcade::card(palette)
                .flex_shrink_0()
                .border_color(rgb(tone.color(palette)))
                .child(arcade::eyebrow(palette, tone, pr.status_badge(), cx))
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_sm()
                        .font_family(cx.theme().mono_font_family.clone())
                        .text_color(rgb(palette.fg))
                        .child(summary),
                )
                .child(actions),
        )
    }

    fn quota_resume_card(
        &self,
        owner: Option<&str>,
        store: Option<&Store>,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> Option<gpui::Div> {
        let thread = owner?.to_owned();
        let qr = store?.quota_resume(&thread)?;
        let now_unix = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs() as i64);
        let armed = qr.state == ox_desk_core::quota_resume::QuotaResumeState::Armed;
        let tone = if armed { Tone::Accent } else { Tone::Warning };
        let resets_at = qr.resets_at;
        let arm_thread = thread.clone();
        let cancel_thread = thread;
        let mut actions = div().flex().flex_wrap().gap_2();
        if armed {
            actions = actions.child(
                button("mobile-cancel-quota-resume", "Cancel auto-resume")
                    .min_h(px(arcade::TOUCH_TARGET))
                    .on_click(cx.listener(move |app, _, window, cx| {
                        arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                        app.action(Action::CancelQuotaResume(cancel_thread.clone()), window, cx);
                    })),
            );
        } else {
            let dismiss_thread = cancel_thread;
            actions = actions
                .child(
                    button("mobile-arm-quota-resume", "Resume when limit resets")
                        .min_h(px(arcade::TOUCH_TARGET))
                        .on_click(cx.listener(move |app, _, window, cx| {
                            arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                            app.action(
                                Action::ArmQuotaResume(arm_thread.clone(), Some(resets_at)),
                                window,
                                cx,
                            );
                        })),
                )
                .child(
                    button("mobile-dismiss-quota-resume", "Dismiss")
                        .min_h(px(arcade::TOUCH_TARGET))
                        .on_click(cx.listener(move |app, _, window, cx| {
                            arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                            app.action(
                                Action::CancelQuotaResume(dismiss_thread.clone()),
                                window,
                                cx,
                            );
                        })),
                );
        }
        Some(
            arcade::card(palette)
                .flex_shrink_0()
                .border_color(rgb(tone.color(palette)))
                .child(arcade::eyebrow(
                    palette,
                    tone,
                    if armed {
                        "AUTO-RESUME ARMED"
                    } else {
                        "SUBSCRIPTION LIMIT"
                    },
                    cx,
                ))
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_sm()
                        .text_color(rgb(palette.fg))
                        .child(qr.banner_text(now_unix)),
                )
                .child(actions),
        )
    }

    fn cache_compaction_card(
        &self,
        owner: Option<&str>,
        store: Option<&Store>,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> Option<gpui::Div> {
        if !host_details::suggest_cache_ttl_compaction(self) {
            return None;
        }
        let thread = owner?.to_owned();
        let cc = store?.cache_compaction(&thread)?;
        let now_unix = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs() as i64);
        let dismissed_at = self.dismissed_cache_compaction.get(&thread).copied();
        if !cc.should_surface(now_unix, dismissed_at) {
            return None;
        }
        let last_active_at = cc.last_active_at;
        let compact_thread = thread.clone();
        let dismiss_thread = thread;
        Some(
            arcade::card(palette)
                .flex_shrink_0()
                .child(arcade::eyebrow(palette, Tone::Muted, "PROMPT CACHE", cx))
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_xs()
                        .text_color(rgb(palette.muted))
                        .child(cc.chip_label(now_unix)),
                )
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap_2()
                        .child(
                            button(
                                "mobile-compact-before-cache-expires",
                                "Compact before cache expires",
                            )
                            .min_h(px(arcade::TOUCH_TARGET))
                            .on_click(cx.listener(
                                move |app, _, window, cx| {
                                    arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                                    app.dismissed_cache_compaction
                                        .insert(compact_thread.clone(), last_active_at);
                                    app.action(
                                        Action::CompactThread(compact_thread.clone()),
                                        window,
                                        cx,
                                    );
                                },
                            )),
                        )
                        .child(
                            button("mobile-dismiss-cache-compaction", "Dismiss")
                                .min_h(px(arcade::TOUCH_TARGET))
                                .on_click(cx.listener(move |app, _, _, cx| {
                                    arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                                    app.dismissed_cache_compaction
                                        .insert(dismiss_thread.clone(), last_active_at);
                                    cx.notify();
                                })),
                        ),
                ),
        )
    }

    fn change_device_protection(
        &mut self,
        protection: device_auth::Protection,
        required: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.device_protection_request.is_some() || required == protection.required() {
            return;
        }
        self.error = None;
        let authentication = device_auth::authenticate(protection.change_reason());
        self.device_protection_request = Some(cx.spawn_in(window, async move |this, cx| {
            use device_auth::Outcome;

            let result = authentication.await;
            let _ = this.update_in(cx, |app, _, cx| {
                app.device_protection_request = None;
                if matches!(result, Outcome::Allowed) {
                    if protection.set(required).is_err() {
                        app.error = Some("Could not save device protection on this phone.".into());
                    }
                } else {
                    app.error = result.error().map(str::to_owned);
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn handoff_screen(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = Palette::get(cx);
        let view = scroll("handoff");
        let Some(form) = self.handoff.as_ref() else {
            return view.child(arcade::banner(
                palette,
                Tone::Muted,
                "CONTINUE IN…",
                "Open Continue in… from a conversation.",
                cx,
            ));
        };
        let source = form.binding.scope.route.clone();
        let current = form
            .binding
            .is_current(self.scope.as_ref(), self.owner(), &self.origin);
        let routes: Vec<Route> =
            handoff::supported_routes(form.target_host.routes(&self.directory.routes))
                .cloned()
                .collect();
        let title = self
            .store()
            .and_then(|store| {
                store
                    .threads()
                    .iter()
                    .find(|thread| thread.id == form.binding.thread)
            })
            .map(|thread| thread.title().to_owned())
            .unwrap_or_else(|| "this conversation".to_owned());
        let provider_notice = form
            .route
            .as_ref()
            .and_then(|target| ox_desk_core::handoff::provider_notice(&source, target));
        let request = self.handoff_request.read(cx).value().trim().to_owned();
        let in_flight = form.request_id.is_some() || form.remote_phase.in_flight();
        let locked = in_flight || form.done;
        let can_start = current
            && (form.target_host.remote().is_some()
                || self
                    .store()
                    .is_some_and(|store| store.state() == &Connection::Ready))
            && !locked
            && form.route.is_some()
            && !routes.is_empty()
            && !request.is_empty();

        let selected: Vec<Route> = form.route.clone().into_iter().collect();
        let on_pick: route_selector::RouteCallback = Rc::new(|app, route, _, cx| {
            if let Some(form) = app.handoff.as_mut() {
                if form.request_id.is_some() || form.remote_phase.in_flight() || form.done {
                    return;
                }
                if form.route.as_ref() != Some(&route) {
                    if let ox_desk_core::modes::ModeRequest::Level(level) = form.mode {
                        let supported = level.for_runtime(route.runtime);
                        if supported != level {
                            form.mode = ox_desk_core::modes::ModeRequest::Level(supported);
                        }
                    }
                    form.route = Some(route);
                    form.status = None;
                    form.error = None;
                }
            }
            cx.notify();
        });
        let current_host_label = self
            .directory
            .host_name
            .as_deref()
            .filter(|name| !name.trim().is_empty())
            .map(|name| format!("This host ({name})"))
            .unwrap_or_else(|| "This host".to_owned());
        let show_host_picker = form.discovering_hosts || !form.remote_destinations.is_empty();
        let host_picker =
            show_host_picker.then(|| {
                let mut choices = div().flex().flex_wrap().gap_2().child(
                    button("handoff-host-current", current_host_label)
                        .selected(form.target_host.remote().is_none())
                        .disabled(locked)
                        .on_click(cx.listener(|app, _, window, cx| {
                            let local_routes = app.directory.routes.clone();
                            let next = if let Some(form) = app.handoff.as_mut()
                                && form.request_id.is_none()
                                && !form.remote_phase.in_flight()
                                && !form.done
                                && form.target_host.remote().is_some()
                            {
                                arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                                form.target_host = handoff::TargetHost::Current;
                                let next =
                                    handoff::default_route(&form.binding.scope, &local_routes);
                                form.route = next.clone();
                                form.error = None;
                                form.status = None;
                                Some(next)
                            } else {
                                None
                            };
                            if let Some(next) = next {
                                app.route_picker.seed(next.as_ref(), window, cx);
                                cx.notify();
                            }
                        })),
                );
                for (index, dest) in form.remote_destinations.iter().cloned().enumerate() {
                    let folder = dest
                        .project
                        .file_name()
                        .and_then(|name| name.to_str())
                        .unwrap_or("checkout");
                    let label = format!("{} · {folder}", dest.host_name);
                    let is_selected = form.target_host.matches_destination(&dest);
                    choices = choices.child(
                        button(("handoff-host-remote", index), label)
                            .selected(is_selected)
                            .disabled(locked)
                            .on_click(cx.listener(move |app, _, window, cx| {
                                let next = if let Some(form) = app.handoff.as_mut()
                                    && form.request_id.is_none()
                                    && !form.remote_phase.in_flight()
                                    && !form.done
                                    && !form.target_host.matches_destination(&dest)
                                {
                                    arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                                    let next =
                                        handoff::default_route(&form.binding.scope, &dest.routes);
                                    form.target_host = handoff::TargetHost::Remote(dest.clone());
                                    form.route = next.clone();
                                    form.error = None;
                                    form.status = None;
                                    Some(next)
                                } else {
                                    None
                                };
                                if let Some(next) = next {
                                    app.route_picker.seed(next.as_ref(), window, cx);
                                    cx.notify();
                                }
                            })),
                    );
                }
                let mut card = arcade::card(palette).child(choices);
                if form.discovering_hosts {
                    card = card.child(
                        div()
                            .text_xs()
                            .text_color(rgb(palette.muted))
                            .child("Checking paired hosts for matching checkouts…"),
                    );
                } else if let Some(dest) = form.target_host.remote() {
                    card = card.child(div().text_xs().text_color(rgb(palette.muted)).child(
                        format!(
                            "Starts on {} in {} and switches this phone there.",
                            dest.host_name,
                            dest.project.display()
                        ),
                    ));
                }
                card
            });
        let target_runtime = form
            .route
            .as_ref()
            .map_or(source.runtime, |route| route.runtime);
        let source_is_yolo = self.store().is_some_and(|store| {
            store.applied_ceiling(Some(&form.binding.thread))
                == Some(ox_desk_core::modes::Level::Yolo)
                || store
                    .displayed_access(Some(&form.binding.thread))
                    .is_some_and(ox_desk_core::runtime::Access::bypasses_permissions)
        });
        let mut permission_choices = vec![ox_desk_core::modes::ModeRequest::Inherit];
        for level in ox_desk_core::modes::Level::ALL {
            if level == level.for_runtime(target_runtime) {
                permission_choices.push(ox_desk_core::modes::ModeRequest::Level(level));
            }
        }
        let handoff_in_yolo = form.mode
            == ox_desk_core::modes::ModeRequest::Level(ox_desk_core::modes::Level::Yolo)
            || (form.mode == ox_desk_core::modes::ModeRequest::Inherit && source_is_yolo);
        let (source_title, source_sub) = route_picker::compact_route_parts(&source);
        let source_cartridge = arcade::cartridge_for_route(&source);

        let mut view = view
            .child(
                arcade::card(palette)
                    .child(arcade::eyebrow(palette, Tone::Accent, "CONTINUE FROM", cx))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .min_w_0()
                            .child(arcade::cartridge(palette, source_cartridge, true))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_color(rgb(palette.fg))
                                    .child(title),
                            ),
                    )
                    .child(
                        div()
                            .pl(px(22.))
                            .min_w_0()
                            .truncate()
                            .font_family(cx.theme().mono_font_family.clone())
                            .text_xs()
                            .text_color(rgb(palette.muted))
                            .child(format!("{source_title} · {source_sub}")),
                    ),
            )
            .when_some(host_picker, |view, picker| {
                view.child(arcade::section_rule(palette, "DESTINATION HOST", cx))
                    .child(picker)
            })
            .child(self.route_selector(
                "handoff",
                &routes,
                form.route.as_ref(),
                &selected,
                route_selector::ActionMode::SelectSingle,
                locked,
                "No runtime or model route is configured on this host. Configure one on the host, then refresh projects.",
                on_pick,
                cx,
            ))
            .child(arcade::section_rule(palette, "PERMISSIONS", cx))
            .child(
                arcade::card(palette)
                    .child(div().flex().flex_wrap().gap_2().children(
                        permission_choices.into_iter().enumerate().map(|(index, mode)| {
                            let label = match mode {
                                ox_desk_core::modes::ModeRequest::Inherit => "Default",
                                ox_desk_core::modes::ModeRequest::Level(level) => {
                                    level.label(target_runtime)
                                }
                            };
                            button(("handoff-permission", index), label)
                                .selected(form.mode == mode)
                                .disabled(locked)
                                .on_click(cx.listener(move |app, _, _, cx| {
                                    if let Some(form) = app.handoff.as_mut()
                                        && form.request_id.is_none()
                                        && !form.remote_phase.in_flight()
                                        && !form.done
                                    {
                                        arcade::haptics::trigger(
                                            if mode
                                                == ox_desk_core::modes::ModeRequest::Level(
                                                    ox_desk_core::modes::Level::Yolo,
                                                )
                                            {
                                                arcade::haptics::Haptic::Warning
                                            } else {
                                                arcade::haptics::Haptic::Light
                                            },
                                        );
                                        form.mode = mode;
                                        form.error = None;
                                        cx.notify();
                                    }
                                }))
                        }),
                    ))
                    .when(handoff_in_yolo, |card| {
                        card.child(arcade::banner(
                            palette,
                            Tone::Warning,
                            "YOLO",
                            "The continued session will run without permission prompts.",
                            cx,
                        ))
                    }),
            )
            .when_some(provider_notice, |view, notice| {
                view.child(arcade::banner(
                    palette,
                    Tone::Warning,
                    "PROVIDER CHANGE",
                    notice,
                    cx,
                ))
            })
            .child(arcade::section_rule(palette, "REQUEST", cx))
            .child(arcade::card(palette).child(keyboard_on_tap(
                Textarea::new(&self.handoff_request).disabled(locked),
                self.handoff_request.read(cx).focus_handle(cx),
            )));
        if !current && !form.done {
            view = view.child(arcade::banner(
                palette,
                Tone::Warning,
                "CONVERSATION CHANGED",
                "This form belongs to a conversation that is no longer selected. Open Continue in… again.",
                cx,
            ));
        }
        if let Some(error) = &form.error {
            view = view.child(arcade::error_banner_dismiss(
                palette,
                ("handoff-error", "Handoff error"),
                error,
                (
                    "Mobile → Continue in",
                    self.scope.as_ref().map(|scope| scope.project.clone()),
                ),
                !self.busy,
                (
                    "dismiss-handoff-error",
                    Box::new(|app: &mut Self, _: &mut Window, _: &mut Context<Self>| {
                        if let Some(form) = app.handoff.as_mut() {
                            form.error = None;
                        }
                    }),
                ),
                cx,
            ));
        }
        if in_flight {
            let waiting_message = form
                .target_host
                .remote()
                .and_then(|dest| form.remote_phase.status_label(&dest.host_name))
                .unwrap_or_else(|| "Waiting for the host to answer…".to_owned());
            view = view.child(arcade::banner(
                palette,
                Tone::Accent,
                "STARTING",
                waiting_message,
                cx,
            ));
        }
        if let Some(status) = form.status.clone() {
            view = view.child(arcade::banner_dismiss(
                palette,
                Tone::Success,
                "HANDOFF",
                status,
                "dismiss-handoff-status",
                cx.listener(|app, _, _, cx| {
                    if let Some(form) = app.handoff.as_mut() {
                        form.status = None;
                    }
                    cx.notify();
                }),
                cx,
            ));
        }
        view.child(
            arcade::primary_keycap(
                button(
                    "start-handoff",
                    if in_flight {
                        "Starting…"
                    } else {
                        "Start handoff"
                    },
                ),
                palette,
            )
            .w_full()
            .disabled(!can_start)
            .on_click(cx.listener(|app, _, window, cx| app.start_handoff(window, cx))),
        )
        .when_some(form.started.clone(), |view, (scope, session)| {
            view.child(
                button("handoff-open", "Open new session")
                    .w_full()
                    .disabled(self.busy || self.catalog.pending().is_some())
                    .on_click(cx.listener(move |app, _, window, cx| {
                        arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                        if let Some(form) = app.handoff.as_mut() {
                            form.started = None;
                        }
                        app.open_catalog_row(scope.clone(), session.clone(), window, cx);
                    })),
            )
        })
        .when(form.done, |view| {
            view.child(
                button("handoff-back", "Back to conversation")
                    .w_full()
                    .on_click(cx.listener(|app, _, window, cx| {
                        // Seen and declined: the next handoff starts a new form.
                        if let Some(form) = app.handoff.as_mut() {
                            form.started = None;
                        }
                        app.navigate(Screen::Conversation, window, cx)
                    })),
            )
        })
    }

    fn open_key_transfer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.navigate(Screen::KeyTransfer, window, cx);
        self.key_transfer.reset();
        self.refresh_key_destinations(window, cx);
    }

    fn pair_key_destination(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone().filter(|_| !self.key_transfer.blocked()) else {
            return;
        };
        let request = Self::read_clipboard(cx)
            .ok_or("Copy an invitation link from the destination host first.")
            .and_then(key_transfer::PairDestination::from_clipboard);
        let request = match request {
            Ok(request) => request,
            Err(error) => {
                self.key_transfer.pair_error = Some(error.into());
                cx.notify();
                return;
            }
        };

        self.key_transfer.reset();
        self.key_transfer.pairing_destination = true;
        let generation = self.key_transfer.generation;
        let epoch = self.pairing_epoch;
        let task = cx.background_spawn(async move {
            let request = serde_json::to_value(request).map_err(io::Error::other)?;
            client::runtime()?.block_on(client.settings(request))
        });
        self.key_transfer.request = Some(cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |app, window, cx| {
                if app.pairing_epoch != epoch
                    || app.key_transfer.generation != generation
                    || app.screen != Screen::KeyTransfer
                {
                    return;
                }
                app.key_transfer.pairing_destination = false;
                match result {
                    Ok(_) => app.refresh_key_destinations(window, cx),
                    Err(error) => app.key_transfer.pair_error = Some(error.to_string()),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    /// Ask this exact paired client for its destination list. The list is
    /// metadata only; the host filters out this host itself.
    fn refresh_key_destinations(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone().filter(|_| !self.key_transfer.blocked()) else {
            return;
        };
        // A fresh list invalidates the destination chosen from the old one and
        // every choice made against its review.
        self.key_transfer.generation = self.key_transfer.generation.wrapping_add(1);
        self.key_transfer.destinations = None;
        self.key_transfer.selected = None;
        self.key_transfer.review = None;
        self.key_transfer.review_error = None;
        self.key_transfer.chosen.clear();
        self.key_transfer.review_epoch = 0;
        self.key_transfer.receipt = None;
        self.key_transfer.send_error = None;
        self.key_transfer.stale = false;
        self.key_transfer.busy = true;
        self.key_transfer.destinations_error = None;
        self.key_transfer.pair_error = None;
        let epoch = self.pairing_epoch;
        let origin = self.origin.clone();
        let generation = self.key_transfer.generation;
        let task =
            cx.background_spawn(
                async move { client::runtime()?.block_on(fetch_destinations(client)) },
            );
        self.key_transfer.request = Some(cx.spawn_in(window, async move |view, cx| {
            let result = task.await;
            let _ = view.update_in(cx, |app, _, cx| {
                // The host, the pairing or the screen changed while the
                // request was out: this answer describes something else.
                if app.pairing_epoch != epoch
                    || app.origin != origin
                    || app.key_transfer.generation != generation
                {
                    return;
                }
                app.key_transfer.busy = false;
                match result {
                    Ok(hosts) => {
                        app.key_transfer.destinations = Some(hosts);
                        app.key_transfer.destinations_error = None;
                    }
                    Err(error) => app.key_transfer.destinations_error = Some(error.to_string()),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    /// Read the metadata-only review for one destination chosen from the
    /// current list. Nothing is selected for sending and nothing is sent.
    fn select_key_destination(
        &mut self,
        destination: key_transfer::Destination,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.key_transfer.blocked() {
            return;
        }
        let Some(client) = self.client.clone() else {
            return;
        };
        self.key_transfer.generation = self.key_transfer.generation.wrapping_add(1);
        let selected_id = destination.id.clone();
        self.key_transfer.selected = Some(destination);
        self.key_transfer.review = None;
        self.key_transfer.review_error = None;
        self.key_transfer.chosen.clear();
        self.key_transfer.review_epoch = 0;
        self.key_transfer.receipt = None;
        self.key_transfer.send_error = None;
        self.key_transfer.stale = false;
        self.key_transfer.busy = true;
        let epoch = self.pairing_epoch;
        let origin = self.origin.clone();
        let generation = self.key_transfer.generation;
        let host = selected_id.clone();
        let task =
            cx.background_spawn(
                async move { client::runtime()?.block_on(fetch_review(client, host)) },
            );
        self.key_transfer.request = Some(cx.spawn_in(window, async move |view, cx| {
            let result = task.await;
            let _ = view.update_in(cx, |app, _, cx| {
                if app.pairing_epoch != epoch
                    || app.origin != origin
                    || app.key_transfer.generation != generation
                    || app.key_transfer.selected.as_ref().map(|d| d.id.as_str())
                        != Some(selected_id.as_str())
                {
                    return;
                }
                app.key_transfer.busy = false;
                match result {
                    Ok(review) => {
                        // The choices belong to this exact review; a fresh
                        // review starts from the host's own pre-selection.
                        app.key_transfer.chosen = review.default_selection();
                        app.key_transfer.review = Some(review);
                        app.key_transfer.review_error = None;
                        app.key_transfer.review_epoch = epoch;
                        app.key_transfer.receipt = None;
                        app.key_transfer.send_error = None;
                        app.key_transfer.stale = false;
                    }
                    Err(error) => {
                        app.key_transfer.review = None;
                        app.key_transfer.review_error = Some(error.to_string());
                        app.key_transfer.chosen.clear();
                        app.key_transfer.review_epoch = 0;
                    }
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn refresh_key_review(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(destination) = self.key_transfer.selected.clone() else {
            return;
        };
        self.select_key_destination(destination, window, cx);
    }

    /// Toggle one reviewed row. Only an available row of the review on screen
    /// can enter the selection, and nothing changes while a send is out or the
    /// review is stale.
    fn set_key_transfer_choice(
        &mut self,
        selection: key_transfer::Selection,
        chosen: bool,
        cx: &mut Context<Self>,
    ) {
        if self.key_transfer.blocked() || self.key_transfer.stale {
            return;
        }
        let Some(review) = self.key_transfer.review.as_ref() else {
            return;
        };
        if !review.allows(&selection) {
            return;
        }
        if chosen {
            self.key_transfer.chosen.insert(selection);
        } else {
            self.key_transfer.chosen.remove(&selection);
        }
        cx.notify();
    }

    /// Send the selected names and scopes through the existing signed
    /// `send_key_transfer` request, using the destination id, pairing and both
    /// revisions from the review on screen. No key value, document, or URL
    /// other than the reviewed key scope is part of the request.
    fn send_selected_keys(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.screen != Screen::KeyTransfer
            || self.key_transfer.blocked()
            || self.key_transfer.stale
        {
            return;
        }
        let Some(review) = self.key_transfer.review.clone() else {
            return;
        };
        let Some(destination) = self.key_transfer.selected.clone() else {
            return;
        };
        let Some(client) = self.client.clone() else {
            return;
        };
        // Recheck the exact source client and the reviewed destination now,
        // before anything leaves the phone.
        if self.pairing_epoch != self.key_transfer.review_epoch || destination.id != review.host.id
        {
            self.key_transfer.stale = true;
            self.key_transfer.send_error =
                Some("This review is out of date. Refresh it before sending.".into());
            cx.notify();
            return;
        }
        let (request, requested) =
            match review.send_request(&destination.id, &self.key_transfer.chosen) {
                Ok(plan) => plan,
                Err(error) => {
                    // A stale choice makes the whole review unusable, so the
                    // screen cannot keep offering a send it will not build.
                    if error == key_transfer::SendError::Stale {
                        self.key_transfer.stale = true;
                    }
                    self.key_transfer.send_error = Some(error.message().into());
                    cx.notify();
                    return;
                }
            };
        self.key_transfer.send_error = None;
        self.key_transfer.receipt = None;
        let destination_id = destination.id;
        if device_auth::Protection::KeyTransfer.required() {
            let epoch = self.pairing_epoch;
            let generation = self.key_transfer.generation;
            let authentication = device_auth::authenticate(device_auth::Reason::SendSelectedKeys);
            self.key_transfer.authenticating = true;
            self.key_transfer.request = Some(cx.spawn_in(window, async move |view, cx| {
                use device_auth::Outcome;

                let result = authentication.await;
                let _ = view.update_in(cx, |app, window, cx| {
                    if !app.key_transfer_matches(epoch, generation, &destination_id) {
                        return;
                    }
                    app.key_transfer.authenticating = false;
                    if matches!(result, Outcome::Allowed) {
                        app.submit_reviewed_key_transfer(
                            client,
                            request,
                            requested,
                            destination_id,
                            window,
                            cx,
                        );
                    } else {
                        app.key_transfer.send_error = result.error().map(str::to_owned);
                        cx.notify();
                    }
                });
            }));
            cx.notify();
            return;
        }
        self.submit_reviewed_key_transfer(client, request, requested, destination_id, window, cx);
    }

    fn key_transfer_matches(&self, epoch: u64, generation: u64, destination: &str) -> bool {
        self.screen == Screen::KeyTransfer
            && self.pairing_epoch == epoch
            && self.key_transfer.generation == generation
            && self
                .key_transfer
                .selected
                .as_ref()
                .is_some_and(|current| current.id == destination)
    }

    fn submit_reviewed_key_transfer(
        &mut self,
        client: PairedClient,
        request: key_transfer::Request,
        requested: usize,
        destination_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.key_transfer.sending = true;
        let epoch = self.pairing_epoch;
        let generation = self.key_transfer.generation;
        let task = cx.background_spawn(async move {
            client::runtime()?.block_on(send_review(client, request))
        });
        self.key_transfer.request = Some(cx.spawn_in(window, async move |view, cx| {
            let result = task.await;
            let _ = view.update_in(cx, |app, _, cx| {
                // A reply about another pairing, screen or destination is
                // dropped. The send itself is never replayed.
                if !app.key_transfer_matches(epoch, generation, &destination_id) {
                    return;
                }
                app.key_transfer.sending = false;
                // Whether the host confirmed the send or the phone lost the
                // answer, these revisions cannot authorize another send. A
                // fresh review is required; nothing retries automatically.
                app.key_transfer.stale = true;
                app.key_transfer.chosen.clear();
                match result {
                    Ok(receipt) => app.key_transfer.receipt = Some((receipt, requested)),
                    Err(error) => app.key_transfer.send_error = Some(error.to_string()),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn key_transfer_screen(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = Palette::get(cx);
        let busy = self.key_transfer.busy;
        let sending = self.key_transfer.sending;
        let stale = self.key_transfer.stale;
        let blocked = self.key_transfer.blocked();
        let mut view = scroll("key-transfer").child(
            arcade::card(palette)
                .child(
                    div()
                        .text_sm()
                        .text_color(rgb(palette.muted))
                        .child("Choose the host to send keys to, then pick the keys."),
                )
                .child(
                    button(
                        "pair-key-destination",
                        if self.key_transfer.pairing_destination {
                            "Pairing destination…"
                        } else {
                            "Pair from clipboard"
                        },
                    )
                    .w_full()
                    .disabled(blocked)
                    .on_click(cx.listener(|app, _, window, cx| {
                        arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                        app.pair_key_destination(window, cx);
                    })),
                )
                .child(
                    button(
                        "refresh-key-destinations",
                        if busy && self.key_transfer.selected.is_none() {
                            "Refreshing…"
                        } else {
                            "Refresh destinations"
                        },
                    )
                    .w_full()
                    .disabled(blocked)
                    .on_click(cx.listener(|app, _, window, cx| {
                        arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                        app.refresh_key_destinations(window, cx);
                    })),
                ),
        );

        if let Some(error) = &self.key_transfer.pair_error {
            view = view.child(arcade::banner_dismiss(
                palette,
                Tone::Error,
                "DESTINATION PAIRING",
                error.clone(),
                "dismiss-key-transfer-pair-error",
                cx.listener(|app, _, _, cx| {
                    app.key_transfer.pair_error = None;
                    cx.notify();
                }),
                cx,
            ));
        }

        match (
            &self.key_transfer.destinations,
            &self.key_transfer.destinations_error,
        ) {
            (Some(hosts), _) if hosts.is_empty() => {
                view = view.child(arcade::banner(
                    palette,
                    Tone::Muted,
                    "NO DESTINATIONS",
                    "Copy a link from ox host pair on the destination, then pair from the clipboard.",
                    cx,
                ));
            }
            (Some(hosts), error) => {
                view = view.child(key_transfer_section("Destinations", cx));
                for (index, destination) in hosts.iter().enumerate() {
                    let selected = self
                        .key_transfer
                        .selected
                        .as_ref()
                        .is_some_and(|current| current.id == destination.id);
                    let destination = destination.clone();
                    let label = destination.label();
                    let mut card =
                        arcade::tappable_card(("key-destination", index), palette, selected).child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap_2()
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .font_weight(gpui::FontWeight::SEMIBOLD)
                                        .text_color(rgb(if blocked {
                                            palette.muted
                                        } else {
                                            palette.fg
                                        }))
                                        .child(label),
                                )
                                .when(selected, |row| {
                                    row.child(arcade::status_pill(
                                        palette,
                                        Tone::Accent,
                                        "SELECTED",
                                        cx,
                                    ))
                                })
                                .when(!selected, |row| {
                                    row.child(
                                        div()
                                            .flex_shrink_0()
                                            .font_family(cx.theme().mono_font_family.clone())
                                            .text_sm()
                                            .text_color(rgb(palette.muted))
                                            .child("›"),
                                    )
                                }),
                        );
                    if !blocked {
                        card = card.on_click(cx.listener(move |app, _, window, cx| {
                            arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                            app.select_key_destination(destination.clone(), window, cx);
                        }));
                    }
                    view = view.child(card);
                }
                if let Some(error) = error {
                    view = view.child(arcade::banner_dismiss(
                        palette,
                        Tone::Error,
                        "DESTINATION ERROR",
                        error.clone(),
                        "dismiss-key-transfer-dest-error",
                        cx.listener(|app, _, _, cx| {
                            app.key_transfer.destinations_error = None;
                            cx.notify();
                        }),
                        cx,
                    ));
                }
            }
            (None, Some(error)) => {
                view = view
                    .child(arcade::banner_dismiss(
                        palette,
                        Tone::Error,
                        "DESTINATIONS UNAVAILABLE",
                        error.clone(),
                        "dismiss-key-transfer-dest-unavailable",
                        cx.listener(|app, _, _, cx| {
                            app.key_transfer.destinations_error = None;
                            cx.notify();
                        }),
                        cx,
                    ))
                    .child(
                        arcade::primary_keycap(
                            button("retry-key-destinations", "Try again"),
                            palette,
                        )
                        .w_full()
                        .disabled(blocked)
                        .on_click(cx.listener(|app, _, window, cx| {
                            arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                            app.refresh_key_destinations(window, cx);
                        })),
                    );
            }
            (None, None) if busy => {
                view = view.child(arcade::banner(
                    palette,
                    Tone::Accent,
                    "LOADING",
                    "Reading destinations…",
                    cx,
                ));
            }
            (None, None) => {}
        }

        if let Some(selected) = &self.key_transfer.selected {
            view = view
                .child(arcade::section_rule(palette, "SELECTED DESTINATION", cx))
                .child(
                    arcade::card(palette).child(
                        div()
                            .min_w_0()
                            .truncate()
                            .font_family(cx.theme().mono_font_family.clone())
                            .text_sm()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(rgb(palette.fg))
                            .child(selected.label()),
                    ),
                );
            if let Some(error) = &self.key_transfer.review_error {
                view = view.child(arcade::banner_dismiss(
                    palette,
                    Tone::Error,
                    "REVIEW ERROR",
                    error.clone(),
                    "dismiss-key-transfer-review-error",
                    cx.listener(|app, _, _, cx| {
                        app.key_transfer.review_error = None;
                        cx.notify();
                    }),
                    cx,
                ));
            }
            let mut sendable = false;
            if let Some(review) = &self.key_transfer.review {
                if review.rows.is_empty() {
                    view = view.child(arcade::banner(
                        palette,
                        Tone::Muted,
                        "NO KEYS",
                        "This host has no configured API keys to copy.",
                        cx,
                    ));
                } else {
                    sendable = true;
                    // The same warning the browser settings page shows before
                    // its selection: what the destination can do with a copy.
                    view = view.child(arcade::banner(
                        palette,
                        Tone::Warning,
                        "SECURITY NOTICE",
                        "Anyone with access to the destination’s OX key store can use these keys and incur charges. The originals stay on this host. Revoking the pairing later leaves the copies on the destination.",
                        cx,
                    ));
                    for (index, row) in review.rows.iter().enumerate() {
                        let chosen = self.key_transfer.chosen.contains(&row.selection());
                        view =
                            view.child(key_transfer_row(index, row, chosen, blocked || stale, cx));
                    }
                    view = view.child(
                        div()
                            .font_family(cx.theme().mono_font_family.clone())
                            .text_xs()
                            .text_color(rgb(palette.muted))
                            .child(format!("{} selected", self.key_transfer.chosen.len())),
                    );
                }
            } else if busy && self.key_transfer.review_error.is_none() {
                view = view.child(arcade::banner(
                    palette,
                    Tone::Accent,
                    "LOADING",
                    "Reading the destination review…",
                    cx,
                ));
            }

            if let Some(error) = &self.key_transfer.send_error {
                view = view.child(arcade::banner_dismiss(
                    palette,
                    Tone::Error,
                    "TRANSFER ERROR",
                    error.clone(),
                    "dismiss-key-transfer-send-error",
                    cx.listener(|app, _, _, cx| {
                        app.key_transfer.send_error = None;
                        cx.notify();
                    }),
                    cx,
                ));
            }
            if let Some((receipt, requested)) = &self.key_transfer.receipt {
                let (message, partial) = receipt.summary(*requested);
                view = view.child(arcade::banner_dismiss(
                    palette,
                    if partial {
                        Tone::Warning
                    } else {
                        Tone::Success
                    },
                    if partial {
                        "PARTIAL TRANSFER"
                    } else {
                        "TRANSFER COMPLETE"
                    },
                    message,
                    "dismiss-key-transfer-receipt",
                    cx.listener(|app, _, _, cx| {
                        app.key_transfer.receipt = None;
                        cx.notify();
                    }),
                    cx,
                ));
                if partial {
                    view = view.child(arcade::banner_dismiss(
                        palette,
                        Tone::Error,
                        "CHECK DESTINATION",
                        "The destination confirmed fewer keys than the review sent. Refresh the review before sending again.",
                        "dismiss-key-transfer-partial-warning",
                        cx.listener(|app, _, _, cx| {
                            app.key_transfer.receipt = None;
                            cx.notify();
                        }),
                        cx,
                    ));
                }
                if stale {
                    view = view.child(
                        div()
                            .text_xs()
                            .text_color(rgb(palette.muted))
                            .child("Refresh the review before sending again."),
                    );
                }
            }

            // A stale review never offers a send: a failed send may already
            // have reached the host, so only a fresh review can authorize
            // another write.
            if sendable && !stale {
                view = view.child(
                    arcade::primary_keycap(
                        button(
                            "send-selected-keys",
                            if sending {
                                "Sending…"
                            } else if self.key_transfer.authenticating {
                                "Verifying device…"
                            } else {
                                "Send selected keys"
                            },
                        ),
                        palette,
                    )
                    .w_full()
                    .disabled(blocked || self.key_transfer.chosen.is_empty())
                    .on_click(cx.listener(|app, _, window, cx| {
                        arcade::haptics::trigger(arcade::haptics::Haptic::Medium);
                        app.send_selected_keys(window, cx);
                    })),
                );
            }

            view = view.child(
                button(
                    "refresh-key-review",
                    if busy && self.key_transfer.selected.is_some() {
                        "Refreshing…"
                    } else {
                        "Refresh review"
                    },
                )
                .w_full()
                .disabled(blocked)
                .on_click(cx.listener(|app, _, window, cx| {
                    arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                    app.refresh_key_review(window, cx);
                })),
            );
        }
        view
    }

    fn worker_binding(&self) -> Option<crate::session_usage::Binding> {
        Some(crate::session_usage::Binding::new(
            self.client.as_ref()?.local_pairing_id().to_owned(),
            self.scope.clone()?,
            self.owner()?.to_owned(),
        ))
    }

    fn linked_workers_current(&self) -> bool {
        self.linked_workers_owner
            .as_ref()
            .is_some_and(|binding| self.worker_binding().as_ref() == Some(binding))
    }

    fn local_workers(&self) -> impl Iterator<Item = &ThreadRow> {
        let active = self.store().zip(self.scope.as_ref()).zip(self.owner());
        active
            .filter(|((store, scope), _)| {
                store.state() == &Connection::Ready
                    && store.profile().project == scope.project
                    && store.profile().route == scope.route
            })
            .into_iter()
            .flat_map(move |((store, scope), parent)| {
                store.threads().iter().filter(move |row| {
                    !row.id.is_empty()
                        && row.id != parent
                        && row.cwd == scope.project
                        && store.has_capability(&row.id, "open")
                        && self
                            .projects_ui
                            .thread_lineage(scope, row, store.origin(&row.id))
                            .1
                            .is_some_and(|lookup| {
                                lookup.id() == Some(parent)
                                    && lookup.resolve(scope, [(scope, ())]).is_some()
                            })
                })
            })
    }

    /// Host-local workers for this conversation running in another checkout or
    /// billing route on the same paired host, discovered via the live catalog.
    fn host_workers(&self) -> Vec<catalog::HostChild> {
        let (Some(scope), Some(owner)) = (self.scope.as_ref(), self.owner()) else {
            return Vec::new();
        };
        let local_ids: std::collections::HashSet<&str> =
            self.local_workers().map(|row| row.id.as_str()).collect();
        self.catalog
            .host_children_of(scope, owner, self.projects_ui.history())
            .into_iter()
            .filter(|child| !(child.scope == *scope && local_ids.contains(child.id.as_str())))
            .collect()
    }

    /// The active conversation's linked-worker roster. It comes only from the
    /// signed `linked_workers` host mark of the thread selected in the store,
    /// and entries this build cannot decode are skipped.
    fn linked_workers(&self) -> Vec<LinkedWorkerSummary> {
        let Some(owner) = self.owner() else {
            return Vec::new();
        };
        self.store()
            .filter(|store| store.state() == &Connection::Ready)
            .and_then(|store| store.session_mark(owner, "linked_workers"))
            .map(linked_worker_roster)
            .unwrap_or_default()
    }

    /// Open workers already on this host and show summaries from linked hosts.
    fn linked_workers_screen(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let palette = Palette::get(cx);
        let view = scroll(if self.worker_history {
            "worker-history"
        } else {
            "linked-workers"
        });
        let Some(binding) = self
            .linked_workers_owner
            .as_ref()
            .filter(|_| self.linked_workers_current())
        else {
            return view
                .child(arcade::banner(
                    palette,
                    Tone::Warning,
                    "CONVERSATION CHANGED",
                    "This conversation changed. Open Workers again.",
                    cx,
                ))
                .into_any_element();
        };
        let Some(store) = self
            .store()
            .filter(|store| store.state() == &Connection::Ready)
        else {
            return view
                .child(arcade::banner(
                    palette,
                    Tone::Warning,
                    "OFFLINE",
                    "Reconnect to the host to see workers.",
                    cx,
                ))
                .into_any_element();
        };
        let lead_title = self
            .owner()
            .and_then(|id| store.catalog_row(id))
            .map(|row| row.title().to_owned())
            .unwrap_or_else(|| "Lead conversation".into());
        let mut local: Vec<_> = self
            .local_workers()
            .map(|row| (row, self.local_worker_status(row)))
            .collect();
        let mut host_other = self.host_workers();
        let mut workers = self.linked_workers();
        let total = local.len() + host_other.len() + workers.len();
        if total == 0 {
            return view
                .child(arcade::banner(
                    palette,
                    Tone::Muted,
                    "NO WORKERS",
                    "This conversation has no available workers.",
                    cx,
                ))
                .into_any_element();
        }
        let history = self.worker_history;
        let showing = |status| (status == WorkerStatus::Idle) == history;
        local.retain(|(_, status)| showing(*status));
        host_other.retain(|child| showing(child.status));
        workers.retain(|worker| worker_roster::linked_active(&worker.status) != history);
        let visible = local.len() + host_other.len() + workers.len();
        let (active_count, history_count) = if history {
            (total - visible, visible)
        } else {
            (visible, total - visible)
        };
        if !history {
            local.sort_by(|(a, _), (b, _)| a.id.cmp(&b.id));
            host_other.sort_by_cached_key(|child| {
                (
                    child.id.clone(),
                    child.scope.project.clone(),
                    child.scope.route.label(),
                )
            });
        }
        let tab = |past: bool, label: String, cx: &mut Context<Self>| {
            button(
                if past {
                    "show-worker-history"
                } else {
                    "show-active-workers"
                },
                label,
            )
            .flex_1()
            .min_w(px(130.))
            .selected(history == past)
            .on_click(cx.listener(move |app, _, _, cx| {
                app.worker_history = past;
                cx.notify();
            }))
        };
        let header = column()
            .child(
                div()
                    .text_sm()
                    .truncate()
                    .text_color(rgb(palette.muted))
                    .child(lead_title),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .child(tab(false, format!("Active · {active_count}"), cx))
                    .child(tab(true, format!("History · {history_count}"), cx)),
            );
        let view = view
            .when(visible == 0, |view| {
                view.child(
                    div()
                        .text_sm()
                        .text_color(rgb(palette.muted))
                        .child(if history {
                            "No past workers for this conversation."
                        } else {
                            "No active workers for this conversation."
                        }),
                )
            })
            .when(!local.is_empty() || !host_other.is_empty(), |view| {
                view.child(arcade::section_rule(
                    palette,
                    format!(
                        "{} · {}",
                        self.home_host_name().to_uppercase(),
                        local.len() + host_other.len()
                    ),
                    cx,
                ))
                .children(local.into_iter().map(|(row, status)| {
                    let id = row.id.clone();
                    let open_id = id.clone();
                    let binding = binding.clone();
                    let title = row.title().to_owned();
                    let role = session_tree::classify_thread(row, store.origin(&row.id));
                    let waiting = status == WorkerStatus::NeedsApproval;
                    let live = status == WorkerStatus::Live;
                    let eyebrow = role.eyebrow().unwrap_or_else(|| "WORKER".into());
                    let tone = if waiting {
                        Tone::Warning
                    } else if live {
                        Tone::Success
                    } else {
                        Tone::Muted
                    };
                    arcade::tappable_card(
                        SharedString::from(format!("local-worker-{id}")),
                        palette,
                        false,
                    )
                    .bg(rgb(arcade::mix(palette.bg, palette.panel, 55)))
                    .border_color(rgb(if waiting {
                        palette.warning
                    } else if live {
                        palette.success
                    } else {
                        palette.line
                    }))
                    .justify_center()
                    .on_click(cx.listener(move |app, _, window, cx| {
                        if app.screen == Screen::LinkedWorkers
                            && app.worker_binding().as_ref() == Some(&binding)
                            && app.local_workers().any(|row| row.id == open_id)
                        {
                            arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                            app.open_thread(open_id.clone(), window, cx);
                        }
                    }))
                    .child(arcade::eyebrow(palette, tone, eyebrow, cx))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .min_w_0()
                            .child(arcade::cartridge(
                                palette,
                                ox_desk_core::cartridge::Cartridge::Worker,
                                waiting || live,
                            ))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_sm()
                                    .font_weight(gpui::FontWeight::MEDIUM)
                                    .text_color(rgb(palette.fg))
                                    .child(title),
                            )
                            .when(waiting, |row| {
                                row.child(arcade::status_pill(
                                    palette,
                                    Tone::Warning,
                                    "NEEDS YOU",
                                    cx,
                                ))
                            })
                            .when(live, |row| {
                                row.child(arcade::status_pill(palette, Tone::Success, "LIVE", cx))
                            })
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .font_family(cx.theme().mono_font_family.clone())
                                    .text_sm()
                                    .text_color(rgb(palette.muted))
                                    .child("›"),
                            ),
                    )
                }))
                .children(host_other.into_iter().map(|child| {
                    let scope = child.scope.clone();
                    let id = child.id.clone();
                    let binding = binding.clone();
                    let waiting = child.status == WorkerStatus::NeedsApproval;
                    let live = child.status == WorkerStatus::Live;
                    let eyebrow = child.role.eyebrow().unwrap_or_else(|| "WORKER".into());
                    let tone = if waiting {
                        Tone::Warning
                    } else if live {
                        Tone::Success
                    } else {
                        Tone::Muted
                    };
                    let project = child
                        .scope
                        .project
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_else(|| child.scope.project.display().to_string());
                    let meta = format!("{project} · {}", child.scope.route.label());
                    arcade::tappable_card(
                        SharedString::from(format!("host-worker-{:?}-{}", child.scope, child.id)),
                        palette,
                        false,
                    )
                    .bg(rgb(arcade::mix(palette.bg, palette.panel, 55)))
                    .border_color(rgb(if waiting {
                        palette.warning
                    } else if live {
                        palette.success
                    } else {
                        palette.line
                    }))
                    .justify_center()
                    .on_click(cx.listener(move |app, _, window, cx| {
                        if app.screen == Screen::LinkedWorkers
                            && app.worker_binding().as_ref() == Some(&binding)
                        {
                            arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                            app.open_catalog_row(scope.clone(), id.clone(), window, cx);
                        }
                    }))
                    .child(arcade::eyebrow(palette, tone, eyebrow, cx))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .min_w_0()
                            .child(arcade::cartridge(
                                palette,
                                ox_desk_core::cartridge::Cartridge::Worker,
                                waiting || live,
                            ))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_sm()
                                    .font_weight(gpui::FontWeight::MEDIUM)
                                    .text_color(rgb(palette.fg))
                                    .child(child.title),
                            )
                            .when(waiting, |row| {
                                row.child(arcade::status_pill(
                                    palette,
                                    Tone::Warning,
                                    "NEEDS YOU",
                                    cx,
                                ))
                            })
                            .when(live, |row| {
                                row.child(arcade::status_pill(palette, Tone::Success, "LIVE", cx))
                            })
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .font_family(cx.theme().mono_font_family.clone())
                                    .text_sm()
                                    .text_color(rgb(palette.muted))
                                    .child("›"),
                            ),
                    )
                    .child(
                        div()
                            .pl(px(22.))
                            .min_w_0()
                            .font_family(cx.theme().mono_font_family.clone())
                            .text_xs()
                            .truncate()
                            .text_color(rgb(palette.muted))
                            .child(meta),
                    )
                }))
            })
            .children(
                worker_roster::by_host(&mut workers)
                    .into_iter()
                    .map(|group| {
                        let host = &group[0];
                        let name = if host.name.trim().is_empty() {
                            &host.host
                        } else {
                            &host.name
                        };
                        let mut card = arcade::card(palette).p_0().gap_0().overflow_hidden();
                        for (index, worker) in group.iter().enumerate() {
                            if index != 0 {
                                card =
                                    card.child(div().h(px(1.)).ml(px(12.)).bg(rgb(palette.line)));
                            }
                            card = card.child(self.linked_worker_row(worker, cx));
                        }
                        column()
                            .gap_1()
                            .child(arcade::section_rule(
                                palette,
                                format!("{} · {}", name.to_uppercase(), group.len()),
                                cx,
                            ))
                            .child(card)
                    }),
            );
        column()
            .flex_1()
            .child(header)
            .child(view)
            .into_any_element()
    }

    fn local_worker_status(&self, row: &ThreadRow) -> WorkerStatus {
        let Some(store) = self.store() else {
            return WorkerStatus::Idle;
        };
        if store
            .asks()
            .iter()
            .any(|ask| ask.thread.as_deref() == Some(&row.id))
        {
            WorkerStatus::NeedsApproval
        } else if store
            .transcript(&row.id)
            .is_some_and(|t| t.active_turn().is_some())
            || row
                .status
                .as_ref()
                .is_some_and(|status| status.kind == "active")
        {
            WorkerStatus::Live
        } else {
            WorkerStatus::Idle
        }
    }

    fn worker_counts(&self) -> WorkerCounts {
        let revision = self.catalog.data_revision();
        if let Some((cached_revision, counts)) = self.conversation_worker_count.get()
            && cached_revision == revision
        {
            return counts;
        }
        let counts = WorkerCounts::from_activity(
            self.local_workers()
                .map(|row| self.local_worker_status(row) != WorkerStatus::Idle)
                .chain(
                    self.host_workers()
                        .iter()
                        .map(|child| child.status != WorkerStatus::Idle),
                )
                .chain(
                    self.linked_workers()
                        .iter()
                        .map(|worker| worker_roster::linked_active(&worker.status)),
                ),
        );
        self.conversation_worker_count.set(Some((revision, counts)));
        counts
    }

    fn workers_button(&self, counts: WorkerCounts, cx: &mut Context<Self>) -> Button {
        button("linked-workers", counts.label()).on_click(cx.listener(|app, _, window, cx| {
            let counts = app.worker_counts();
            if let Some(binding) = app.worker_binding()
                && counts.total() > 0
            {
                arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                app.worker_history = counts.active == 0;
                app.linked_workers_owner = Some(binding);
                app.navigate(Screen::LinkedWorkers, window, cx);
            }
        }))
    }

    fn conversation(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(sheet) = self.file_preview_sheet(cx) {
            // On small screens the centered empty-chat sprite can extend past
            // its flex row. Give the open sheet its own visible touch surface.
            return column().flex_1().min_h_0().child(sheet);
        }
        let room = self.room(window);
        let inline_terminal = self.inline_terminal_is_current();
        // A reviewed command stands in for its approval. A shell does not, so
        // a request that arrives while one is open stays answerable.
        let inline_review = inline_terminal && !self.inline_shell_is_current(cx);
        let store = self.store();
        let owner = self.owner();
        let transcript = owner.and_then(|id| store?.transcript(id));
        let workers = self.worker_counts();
        let inline_workers = workers.active > 0
            && window.viewport_size().width
                >= px(380. * (cx.theme().font_size.as_f32() / 16.).max(1.));
        let current_row = owner.and_then(|id| store?.catalog_row(id));
        let current_origin = owner.and_then(|id| store?.origin(id));
        let (current_role, lookup) = self
            .scope
            .as_ref()
            .zip(current_row)
            .map_or((Role::Lead, None), |(scope, row)| {
                self.projects_ui.thread_lineage(scope, row, current_origin)
            });
        let parent_dest = self
            .scope
            .as_ref()
            .zip(lookup.as_ref())
            .and_then(|(scope, lookup)| {
                session_tree::parent_destination_for(
                    scope,
                    lookup,
                    |pid| {
                        store
                            .and_then(|s| s.catalog_row(pid))
                            .map(|t| t.title().to_owned())
                    },
                    |lookup, local_title| {
                        self.catalog.resolve_parent(
                            scope,
                            lookup,
                            local_title,
                            self.projects_ui.history(),
                        )
                    },
                )
            });
        #[cfg(target_os = "android")]
        let running = transcript.is_some_and(|transcript| transcript.active_turn().is_some());
        #[cfg(target_os = "android")]
        let has_input = store.is_some_and(|store| {
            !store.contexts(owner).is_empty()
                || store.editing_prompt(owner).is_some()
                || native_transcript::has_draft_input(
                    store.draft(owner),
                    store.draft_images(owner).len(),
                )
        });
        #[cfg(target_os = "android")]
        let can_send = self.can_submit() && has_input;
        #[cfg(target_os = "android")]
        let suggestions = {
            let input = self.composer.read(cx);
            let range = input.selected_range();
            self.suggestion_rows(&input.value(), range.is_empty().then_some(range.start))
        };
        let weak = cx.weak_entity();
        let live_activity = self.live_activity_control(cx);
        // Only the opened thread's signed detail projection is read, and only the
        // labels it already carries. A missing or malformed entry leaves the rest
        // of the conversation untouched.
        let session_messages = owner.and_then(|id| store?.session_mark(id, "session_messages"));
        let memory_activity = owner.and_then(|id| {
            let labels = ox_desk_core::memory::recent_activity_labels(
                store?.session_mark(id, "memory_activity")?,
                3,
            );
            (!labels.is_empty()).then_some(labels)
        });

        let palette = Palette::get(cx);
        let compact = window.viewport_size().width < px(380.)
            && cx.theme().font_size >= px(TextSize::Largest.base_font_px());
        let has_session_actions = self.session_actions_available();
        let usage_btn = usage::entry(self, compact, cx);
        let model_btn = model_picker::entry(self, cx);
        let session_details_btn = session_details::entry(self, cx);
        let has_tools = has_session_actions
            || usage_btn.is_some()
            || session_details_btn.is_some()
            || live_activity.is_some()
            || memory_activity.is_some()
            || (owner.is_some() && !self.creating)
            || (self.scope.is_some() && owner.is_some())
            || self.can_start_worker();
        let tools_open = self.conversation_tools_open && has_tools;
        let has_transcript = transcript.is_some_and(|transcript| !transcript.is_empty());
        let guardian = transcript.filter(|t| t.is_guardian_review());
        let route_control = self.route_control(model_btn.is_some(), cx);
        let project_label = self.scope.as_ref().map(|scope| {
            let path = std::path::Path::new(&scope.project);
            crate::defined_projects::owner_name(
                self.directory.defined.as_deref().unwrap_or_default(),
                path,
            )
            .map(str::to_owned)
            .unwrap_or_else(|| compact_project_path(path))
        });
        let worker_eyebrow = current_role.eyebrow();
        let back_to_lead_disabled = self.busy || self.catalog.pending().is_some();
        // A square gear key, as tall as the model and permission chips, keeps
        // "<harness> · <model>  [YOLO]  ⚙" on one line on a normal phone.
        let tools_button = has_tools.then(|| {
            Button::new("conversation-tools")
                .h(px(arcade::TOUCH_TARGET))
                .min_h(px(arcade::TOUCH_TARGET))
                .min_w(px(arcade::TOUCH_TARGET))
                .flex_shrink_0()
                .child(arcade::tab_icon(palette, TabIcon::Tools, tools_open))
                .accessibility_label("Tools")
                .ghost()
                .selected(tools_open)
                .on_click(cx.listener(|app, _, window, cx| {
                    app.toggle_conversation_tools(window, cx);
                }))
        });
        #[cfg(all(target_os = "ios", target_abi = "sim"))]
        let tools_button =
            tools_button.map(|b| scroll_test::find::review_control("conversation-tools", b));
        let header_card = column()
            .gap(px(4.))
            .when_some(worker_eyebrow, |card, eyebrow| {
                let caption = self.linked_lead_label(lookup.as_ref()).or_else(|| {
                    parent_dest
                        .as_ref()
                        .and_then(ParentDestination::linked_caption)
                });
                card.child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap_2()
                        .child(arcade::eyebrow(palette, Tone::Accent, eyebrow, cx))
                        .when_some(caption, |row, caption| {
                            row.child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .font_family(cx.theme().mono_font_family.clone())
                                    .text_xs()
                                    .text_color(rgb(palette.muted))
                                    .child(caption),
                            )
                        }),
                )
            })
            .when_some(
                parent_dest
                    .clone()
                    .and_then(|dest| dest.button_label().map(|label| (dest, label))),
                |card, (dest, label)| {
                    card.child(
                        arcade::tappable_card("back-to-lead", palette, true)
                            .py(px(8.))
                            .justify_center()
                            .on_click(cx.listener(move |app, _, window, cx| {
                                if back_to_lead_disabled {
                                    return;
                                }
                                arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                                match &dest {
                                    ParentDestination::SameScope { id, .. } => {
                                        if let Some(scope) = app.scope.clone() {
                                            app.open_catalog_row(scope, id.clone(), window, cx);
                                        }
                                    }
                                    ParentDestination::HostScope { scope, id, .. } => {
                                        app.open_catalog_row(scope.clone(), id.clone(), window, cx);
                                    }
                                    ParentDestination::LinkedHost { .. } => {}
                                }
                            }))
                            .child(
                                div().flex().items_center().gap(px(8.)).min_w_0().child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .text_sm()
                                        .font_weight(gpui::FontWeight::SEMIBOLD)
                                        .text_color(rgb(palette.accent))
                                        .child(label),
                                ),
                            ),
                    )
                },
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .min_w_0()
                    .flex_wrap()
                    .gap(px(4.))
                    .when_some(self.scope.as_ref(), |row, scope| {
                        row.child(arcade::cartridge(
                            palette,
                            if current_role.is_subordinate() {
                                ox_desk_core::cartridge::Cartridge::Worker
                            } else {
                                arcade::cartridge_for_route(&scope.route)
                            },
                            true,
                        ))
                    })
                    .when_some(model_btn.or(route_control), |row, model| {
                        row.child(model.ghost().max_w_full())
                    })
                    .when_some(self.access_picker_button(cx), |row, permissions| {
                        row.child(permissions)
                    })
                    .when_some(self.mobile_planner_button(cx), |row, planner| {
                        row.child(planner)
                    })
                    .when_some(tools_button, |row, tools| row.child(tools))
                    .when(inline_workers, |row| {
                        row.child(self.workers_button(workers, cx).ghost().px_2())
                    }),
            );
        let tools_drawer = tools_open.then(|| {
            // Keep space for the composer while a long tool list scrolls.
            let mut drawer =
                arcade::card(palette)
                    .id("conversation-tools-drawer")
                    .min_h_0()
                    .max_h(relative(0.45))
                    .overflow_y_scroll()
                    .border_color(rgb(palette.line_strong))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .min_w_0()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .child(arcade::section_rule(palette, "SESSION", cx)),
                            )
                            .child(button("conversation-tools-close", "Close").on_click(
                                cx.listener(|app, _, _, cx| {
                                    app.conversation_tools_open = false;
                                    cx.notify();
                                }),
                            )),
                    )
                    .when_some(current_row, |drawer, row| {
                        // The header has room for a few words of the title.
                        drawer.child(
                            div()
                                .w_full()
                                .min_w_0()
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(rgb(palette.fg))
                                .child(conversation_rows::selectable(
                                    "conversation-full-title",
                                    row.title().to_owned(),
                                )),
                        )
                    });
            let edit_rows = self.session_edit_rows(cx);
            let terminal_row = self.session_terminal_row(cx);
            let shell_row = self.conversation_shell_row(cx);
            if let Some(binding) = self.turn_review_binding(None) {
                let entry = button("conversation-changes-plan", "Changes & plan")
                    .w_full()
                    .on_click(cx.listener(move |app, _, window, cx| {
                        app.open_turn_review(&binding, window, cx);
                    }));
                #[cfg(all(target_os = "ios", target_abi = "sim"))]
                let entry = scroll_test::find::review_control("conversation-changes-plan", entry);
                drawer = drawer.child(entry);
            }
            if has_transcript {
                drawer = drawer.child(button("find-transcript", "Find").w_full().on_click(
                    cx.listener(|app, _, window, cx| {
                        arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                        app.conversation_tools_open = false;
                        app.open_find_transcript(window, cx);
                    }),
                ));
            }
            if self.can_open_execution_planner() {
                drawer = drawer.child(button("tools-plan-run", "Plan run…").w_full().on_click(
                    cx.listener(|app, _, window, cx| {
                        arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                        app.open_mobile_planner(window, cx);
                    }),
                ));
            }
            // The drawer already carries Rename, Fork, Archive and the session
            // terminal, so the old "Actions" entry would duplicate them.
            let workers_section = (!inline_workers && workers.total() > 0)
                || terminal_row.is_some()
                || shell_row.is_some()
                || self.can_start_worker()
                || (owner.is_some() && !self.creating);
            let workspace_section =
                (self.scope.is_some() && owner.is_some()) || live_activity.is_some();
            drawer = drawer
                .children(edit_rows)
                .when_some(usage_btn.map(|usage| usage.w_full()), |drawer, usage| {
                    drawer.child(usage)
                })
                .when_some(
                    session_details_btn.map(|details| details.w_full()),
                    |drawer, details| drawer.child(details),
                )
                .when(workspace_section, |drawer| {
                    drawer
                        .child(arcade::section_rule(palette, "WORKSPACE", cx))
                        .when(self.scope.is_some() && owner.is_some(), |drawer| {
                            drawer.child(button("project-memory", "OX Memory").w_full().on_click(
                                cx.listener(|app, _, window, cx| {
                                    app.conversation_tools_open = false;
                                    app.open_project_memory(window, cx)
                                }),
                            ))
                        })
                        .when_some(live_activity, |drawer, control| drawer.child(control))
                })
                .child(self.board_actions(cx))
                .when(workers_section, |drawer| {
                    drawer
                        .child(arcade::section_rule(palette, "WORKERS & TERMINAL", cx))
                        .children(shell_row)
                        .children(terminal_row)
                        .when(!inline_workers && workers.total() > 0, |drawer| {
                            drawer.child(self.workers_button(workers, cx).w_full())
                        })
                        .when(self.can_start_worker(), |drawer| {
                            drawer.child(
                                button("open-worker-launch", "Start worker")
                                    .w_full()
                                    .on_click(cx.listener(|app, _, window, cx| {
                                        app.conversation_tools_open = false;
                                        app.open_worker_form(window, cx);
                                    })),
                            )
                        })
                        .when(owner.is_some() && !self.creating, |drawer| {
                            drawer
                                .when(self.can_review_move_destinations(), |drawer| {
                                    drawer.child(
                                        button("review-move-destinations", "Review destinations")
                                            .w_full()
                                            .on_click(cx.listener(|app, _, window, cx| {
                                                app.conversation_tools_open = false;
                                                app.open_move_destinations(window, cx)
                                            })),
                                    )
                                })
                                .child(button("continue-in", "Continue in…").w_full().on_click(
                                    cx.listener(|app, _, window, cx| {
                                        app.conversation_tools_open = false;
                                        app.open_handoff(window, cx)
                                    }),
                                ))
                                .when(self.can_open_portable_task(), |drawer| {
                                    drawer.child(
                                        button("continue-elsewhere", "Continue elsewhere…")
                                            .w_full()
                                            .on_click(cx.listener(|app, _, window, cx| {
                                                arcade::haptics::trigger(
                                                    arcade::haptics::Haptic::Light,
                                                );
                                                app.open_mobile_portable_task(None, window, cx);
                                            })),
                                    )
                                })
                        })
                })
                .when_some(memory_activity, |drawer, labels| {
                    drawer
                        .child(arcade::section_rule(palette, "RECENT MEMORY", cx))
                        .children(labels.into_iter().map(|label| {
                            div()
                                .text_xs()
                                .text_color(rgb(palette.muted))
                                .child(label.to_owned())
                        }))
                });
            drawer
        });

        // With little height, what is being typed or answered comes first: the
        // controls and the transcript return with the keyboard or the answer.
        let answering = room.short
            && !inline_review
            && self
                .ask()
                .is_some_and(|ask| !self.is_dismissed_secret_ask(ask));
        column()
            .flex_1()
            .min_h_0()
            .when(!room.slim && !answering, |view| {
                view.child(header_card)
                    .children(self.pr_watch_card(owner, store, palette, cx))
                    .children(self.quota_resume_card(owner, store, palette, cx))
                    .children(self.cache_compaction_card(owner, store, palette, cx))
                    .children(self.needs_you_elsewhere(&cx.entity(), window))
            })
            .when_some(self.find_match_bar(cx), |view, bar| view.child(bar))
            .when_some(tools_drawer, |view, drawer| view.child(drawer))
            .when_some(self.mobile_planner_sheet_card(cx), |view, sheet| {
                view.child(sheet)
            })
            .when_some(self.mobile_portable_task_sheet_card(cx), |view, sheet| {
                view.child(sheet)
            })
            .children(
                owner
                    .zip(session_messages)
                    .filter(|_| !room.slim && !answering)
                    .and_then(|(owner, messages)| self.sent_messages(owner, messages, cx)),
            )
            .when(!self.recovery.in_progress(), |view| {
                view.child(self.connection(&cx.entity(), window, cx))
            })
            .when_some(self.move_progress(), |view, move_progress| {
                view.child(
                    arcade::card(palette)
                        .flex_shrink_0()
                        .border_color(rgb(palette.accent))
                        .child(arcade::eyebrow(palette, Tone::Accent, "MOVE PROGRESS", cx))
                        .child(
                            div()
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(rgb(palette.fg))
                                .child(move_progress.title),
                        )
                        .child(
                            div()
                                .text_sm()
                                .text_color(rgb(palette.muted))
                                .child(move_progress.detail),
                        )
                        .when_some(self.move_control_buttons(cx), |card, buttons| {
                            card.child(buttons)
                        })
                        .when_some(
                            self.move_offer.as_ref().and_then(|(source, saved)| {
                                saved.as_ref()?;
                                (self.move_source().as_ref() == Some(source))
                                    .then_some(source.receipt.name.as_str())
                            }),
                            |progress, name| {
                                let generation = self.move_offer_generation;
                                progress.child(
                                    self.primary_action(
                                        button(
                                            "open-moved-conversation",
                                            format!("Open on {name}"),
                                        ),
                                        palette,
                                    )
                                    .disabled(self.busy)
                                    .on_click(cx.listener(
                                        move |app, _, window, cx| {
                                            app.open_moved(generation, window, cx)
                                        },
                                    )),
                                )
                            },
                        ),
                )
            })
            .when_some(self.session_actions_sheet(cx), |view, sheet| {
                view.child(sheet)
            })
            .when_some(self.access_picker_sheet(cx), |view, sheet| {
                view.child(sheet)
            })
            .when_some(
                store
                    .and_then(|store| {
                        owner
                            .and_then(|id| store.transcript(id))
                            .and_then(Transcript::command_notice)
                            .or_else(|| store.notice())
                    })
                    .filter(|notice| Some(*notice) != transcript.and_then(Transcript::error)),
                |view, notice| {
                    view.child(arcade::banner_dismiss(
                        palette,
                        Tone::Accent,
                        "HOST NOTICE",
                        notice.to_owned(),
                        "dismiss-host-notice",
                        cx.listener(|app, _, window, cx| {
                            app.action(Action::DismissNotice, window, cx);
                        }),
                        cx,
                    ))
                },
            )
            .when_some(
                owner.and_then(|id| Some((id.to_owned(), store?.transcript(id)?.error()?))),
                |view, (id, error)| {
                    view.child(arcade::error_banner_dismiss(
                        palette,
                        ("transcript-error", "Transcript error"),
                        error,
                        (
                            "Mobile → Conversation transcript",
                            self.scope.as_ref().map(|scope| scope.project.clone()),
                        ),
                        !self.busy,
                        (
                            "dismiss-transcript-error",
                            Box::new(
                                move |app: &mut Self,
                                      window: &mut Window,
                                      cx: &mut Context<Self>| {
                                    app.action(Action::DismissError(id.clone()), window, cx);
                                },
                            ),
                        ),
                        cx,
                    ))
                },
            )
            .when_some(
                guardian.and_then(Transcript::guardian_history_notice),
                |view, status| {
                    view.child(arcade::banner(
                        palette,
                        Tone::Muted,
                        "GUARDIAN REVIEW",
                        status,
                        cx,
                    ))
                },
            )
            .when(
                !has_transcript && guardian.is_none() && !answering,
                |view| {
                    let stage = conversation_view::empty_stage(
                        owner.is_some(),
                        self.recovery.in_progress()
                            || store.is_some_and(|store| {
                                matches!(store.state(), Connection::Ready | Connection::Connecting)
                            }),
                        transcript.map(|transcript| conversation_view::History {
                            ready: transcript.is_ready() && !transcript.is_loading(),
                            failed: transcript.error().is_some(),
                        }),
                    );
                    let player = if owner.is_none() {
                        self.catalog.next_player()
                    } else {
                        None
                    };
                    let (tone, label) = match (stage, player) {
                        (EmptyStage::Loading, _) => (Tone::Muted, "LOADING HISTORY".to_owned()),
                        (EmptyStage::Unavailable, _) => {
                            (Tone::Muted, "HISTORY UNAVAILABLE".to_owned())
                        }
                        (EmptyStage::Ready, None) => (Tone::Accent, "READY".to_owned()),
                        (EmptyStage::Ready, Some(player)) => {
                            (Tone::Accent, format!("READY · PLAYER {player}"))
                        }
                    };
                    // A loaded page can have no rows to show and still have
                    // earlier history: load it, and show its progress here.
                    let older_fill = owner.and_then(|id| self.older_history_fill(id, cx));
                    let older_marker =
                        owner.and_then(|id| self.older_history_marker(id, palette, cx));
                    view.child(
                        div()
                            .relative()
                            .children(older_fill)
                            .children(older_marker)
                            .flex()
                            .flex_1()
                            .min_h_0()
                            .items_center()
                            .justify_center()
                            .py(px(16.))
                            .child(
                                column()
                                    .max_w_full()
                                    .items_center()
                                    .gap(px(6.))
                                    .child(self.lobby_ox.clone())
                                    .child(arcade::eyebrow(palette, tone, label, cx))
                                    .when_some(project_label, |stage, folder| {
                                        stage.child(
                                            div()
                                                .max_w_full()
                                                .truncate()
                                                .text_sm()
                                                .text_color(rgb(palette.muted))
                                                .child(folder),
                                        )
                                    })
                                    .when(stage == EmptyStage::Ready, |stage| {
                                        stage.child(
                                            div()
                                                .text_xs()
                                                .text_color(rgb(palette.muted))
                                                .child("/ commands   ·   @ files"),
                                        )
                                    }),
                            ),
                    )
                },
            )
            .when(has_transcript && !answering, |view| {
                // Snapshot list layout before GPUI's `List::prepaint` borrows `self.list` mutably
                // to invoke the row callback; borrowing `self.list` inside the callback panics.
                let viewport_h = self.list.viewport_bounds().size.height;
                let layout = MarkdownLayout {
                    following_tail: self.list.is_following_tail(),
                    doc_height: if viewport_h > px(0.) {
                        (viewport_h * 0.8).max(px(140.))
                    } else {
                        (window.viewport_size().height * 0.65).max(px(180.))
                    },
                };
                let older_fill = owner.and_then(|id| self.older_history_fill(id, cx));
                let older_marker = owner.and_then(|id| self.older_history_marker(id, palette, cx));
                let jump = self.jump_to_latest(transcript.map_or(0, Transcript::len), palette, cx);
                // The marker floats over the rows so showing it never moves them.
                view.child(
                    div()
                        .relative()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_h_0()
                        .w_full()
                        .min_w_0()
                        .child(mobile_list(self.list.clone(), move |index, window, cx| {
                            weak.upgrade().map_or_else(
                                || div().into_any_element(),
                                |app| {
                                    app.update(cx, |view, cx| {
                                        view.message_row(index, layout, window, cx)
                                    })
                                },
                            )
                        }))
                        .children(older_fill)
                        .children(older_marker)
                        .children(jump),
                )
            })
            .when_some(
                self.inline_command_terminal(window, cx),
                |view, terminal| view.child(terminal),
            )
            .when_some(self.ask().filter(|_| !inline_review), |view, ask| {
                view.child(self.approval(ask, window, cx))
            })
            .when(!inline_terminal, |view| {
                let tools = store.map(|s| s.tools(owner, true)).unwrap_or_default();
                let alternate = owner.is_some_and(|id| {
                    store.is_some_and(|s| {
                        s.can_queue(id)
                            && s.editing_prompt(owner).is_none()
                            && s.can_steer(id)
                            && !s.sending(owner)
                            && (!s.draft(owner).trim().is_empty()
                                || !s.contexts(owner).is_empty()
                                || !s.draft_images(owner).is_empty())
                            && s.parse_command(owner, s.draft(owner)).is_none()
                    })
                });
                view.when_some(
                    store.and_then(|s| s.outbox_status(owner)),
                    |view, (count, uncertain, queued)| {
                        let offline =
                            store.is_some_and(|s| matches!(s.state(), Connection::Closed(_)));
                        let label = format!(
                            "Outbox {count} - {}",
                            if uncertain {
                                if queued {
                                    store
                                        .and_then(|s| s.queue_rejection(owner))
                                        .unwrap_or("Follow-up delivery uncertain")
                                } else {
                                    "Delivery uncertain"
                                }
                            } else if offline {
                                "Offline"
                            } else {
                                "Pending"
                            }
                        );
                        view.child(
                            div()
                                .flex()
                                .items_center()
                                .flex_wrap()
                                .gap_1()
                                .child(
                                    div()
                                        .text_sm()
                                        .text_color(rgb(if uncertain {
                                            palette.warning
                                        } else {
                                            palette.muted
                                        }))
                                        .id("outbox-status")
                                        .role(gpui::Role::Label)
                                        .aria_label(label.clone())
                                        .child(label),
                                )
                                .when(offline && !uncertain, |row| {
                                    row.child(
                                        button("cancel-outbox", "Cancel retry")
                                            .min_h(px(arcade::TOUCH_TARGET))
                                            .on_click(cx.listener(|app, _, w, cx| {
                                                let id = app.owner().map(str::to_owned);
                                                if let Some(s) = app.store_mut() {
                                                    s.cancel_offline(id.as_deref());
                                                }
                                                app.flush_drafts_sync();
                                                app.refresh_conversation(w, cx);
                                                cx.notify();
                                            })),
                                    )
                                })
                                .when(uncertain && !offline, |row| {
                                    row.child(
                                        button(
                                            "retry-outbox",
                                            if queued { "Retry queue" } else { "Retry send" },
                                        )
                                        .min_h(px(arcade::TOUCH_TARGET))
                                        .on_click(
                                            cx.listener(move |app, _, w, cx| {
                                                if queued
                                                    && !app.owner().is_some_and(|id| {
                                                        app.store().is_some_and(|s| s.can_queue(id))
                                                    })
                                                {
                                                    app.failure(
                                                    io::Error::other(
                                                        "The session cannot queue a follow-up now.",
                                                    ),
                                                    cx,
                                                );
                                                    return;
                                                }
                                                if queued {
                                                    if let Some(action) =
                                                        app.owner().and_then(|id| {
                                                            app.store()?.returned_queue(id)
                                                        })
                                                    {
                                                        app.dispatch_submission(action, w, cx);
                                                    }
                                                } else {
                                                    app.submit_as(false, w, cx);
                                                }
                                            }),
                                        ),
                                    )
                                    .child(
                                        button("dismiss-outbox", "Dismiss")
                                            .min_h(px(arcade::TOUCH_TARGET))
                                            .on_click(cx.listener(|app, _, _, cx| {
                                                let id = app.owner().map(str::to_owned);
                                                if let Some(s) = app.store_mut() {
                                                    s.dismiss_returned(id.as_deref());
                                                }
                                                app.flush_drafts_sync();
                                                cx.notify();
                                            })),
                                    )
                                }),
                        )
                    },
                )
                .when(!tools.is_empty() || alternate, |view| {
                    view.child(
                        column()
                            .id("composer-tools")
                            .max_h(px(144.))
                            .overflow_y_scroll()
                            .children(tools.into_iter().enumerate().map(|(i, r)| {
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .items_center()
                                    .gap_1()
                                    .when_some(r.preview, |line, text| {
                                        line.child(
                                            div()
                                                .w_full()
                                                .min_w_0()
                                                .when(!r.expanded, |line| line.truncate())
                                                .text_sm()
                                                .text_color(rgb(palette.fg))
                                                .child(text),
                                        )
                                    })
                                    .children(r.actions.into_iter().enumerate().map(
                                        |(j, (label, tool))| {
                                            let target = owner.map(str::to_owned);
                                            let danger =
                                                matches!(label.as_str(), "Remove" | "Clear");
                                            let remove = match &tool {
                                                ox_desk_core::mentions::ComposerTool::Remove(
                                                    index,
                                                ) => store
                                                    .and_then(|s| s.contexts(owner).get(*index))
                                                    .map(|c| format!("Remove {}", c.label())),
                                                _ => None,
                                            };
                                            button(
                                                SharedString::from(format!("prompt-tool-{i}-{j}")),
                                                label,
                                            )
                                            .when(danger, |b| b.danger())
                                            .when_some(remove, |b, spoken| {
                                                b.min_w(px(arcade::TOUCH_TARGET))
                                                    .accessibility_label(spoken)
                                            })
                                            .min_h(px(arcade::TOUCH_TARGET))
                                            .on_click(
                                                cx.listener(move |app, _, w, cx| {
                                                    if target.as_deref() != app.owner() {
                                                        return;
                                                    }
                                                    arcade::haptics::trigger(
                                                        arcade::haptics::Haptic::Light,
                                                    );
                                                    if let Some(action) =
                                                        app.store_mut().and_then(|s| {
                                                            s.use_tool(
                                                                target.as_deref(),
                                                                tool.clone(),
                                                            )
                                                        })
                                                    {
                                                        app.action(action, w, cx);
                                                    }
                                                    app.flush_drafts();
                                                    app.refresh_conversation(w, cx);
                                                    cx.notify();
                                                }),
                                            )
                                        },
                                    ))
                            }))
                            .when(alternate, |line| {
                                line.child(
                                    button(
                                        "alternate-send",
                                        if self.queue_next {
                                            "Steer now"
                                        } else {
                                            "Queue next"
                                        },
                                    )
                                    .min_h(px(arcade::TOUCH_TARGET))
                                    .on_click(cx.listener(
                                        |app, _, w, cx| app.submit_as(!app.queue_next, w, cx),
                                    )),
                                )
                            }),
                    )
                })
            })
            .children({
                let controls: Vec<AnyElement> = self
                    .attachment_controls(cx)
                    .map(IntoElement::into_any_element)
                    .into_iter()
                    .collect();
                #[cfg(target_os = "android")]
                let mut controls = controls;
                #[cfg(target_os = "android")]
                if !suggestions.is_empty() && room.suggestions_height() >= arcade::TOUCH_TARGET {
                    controls.push(
                        self.suggestion_list(suggestions, room.suggestions_height(), cx)
                            .into_any_element(),
                    );
                }
                #[cfg(target_os = "android")]
                let composer_inline_dismiss = self.android_composer_inline_dismiss(window, cx);
                #[cfg(target_os = "android")]
                controls.push(
                    column()
                        .flex_shrink_0()
                        .gap(px(8.))
                        .p(px(10.))
                        .when(room.short, |composer| {
                            composer.gap(px(4.)).px(px(6.)).py(px(4.))
                        })
                        .when(room.short && room.wide, |composer| {
                            composer.flex_row().items_end()
                        })
                        .rounded(px(arcade::CARD_RADIUS))
                        .bg(rgb(palette.nav))
                        .border_1()
                        .border_color(rgb(palette.line))
                        .child(
                            div()
                                .min_w_0()
                                .when(room.short && room.wide, |field| field.flex_1())
                                .capture_action(cx.listener(
                                    |app, _: &gpui_component::input::Paste, _, cx| {
                                        // The editor pastes text and ignores an image.
                                        if Self::read_clipboard(cx)
                                            .is_some_and(|text| app.paste_document(&text, cx))
                                            || app.paste_image(cx)
                                        {
                                            cx.stop_propagation();
                                            // Only a paste the editor handles closes its menu.
                                            app.composer
                                                .update(cx, |input, cx| input.close_edit_menu(cx));
                                        }
                                    },
                                ))
                                .child(keyboard_on_tap(
                                    Textarea::new(&self.composer),
                                    self.composer.read(cx).focus_handle(cx),
                                )),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .justify_end()
                                .gap_2()
                                .when(composer_inline_dismiss, |row| {
                                    row.child(
                                        button("keyboard-done", "Done")
                                            .ghost()
                                            .accessibility_label("Hide keyboard")
                                            .on_click(cx.listener(|_, _, window, cx| {
                                                arcade::haptics::trigger(
                                                    arcade::haptics::Haptic::Light,
                                                );
                                                Self::dismiss_keyboard(window, cx);
                                                cx.notify();
                                            })),
                                    )
                                })
                                .when(self.can_attach_from_composer(), |row| {
                                    row.child(
                                        button("attach-image", "+ Attach")
                                            .accessibility_label("Attach a file or image")
                                            .on_click(cx.listener(|app, _, window, cx| {
                                                arcade::haptics::trigger(
                                                    arcade::haptics::Haptic::Light,
                                                );
                                                app.pick_image(
                                                    attachment_picker::Source::Files,
                                                    window,
                                                    cx,
                                                );
                                            })),
                                    )
                                })
                                .when_some(
                                    owner.filter(|_| running).map(str::to_owned),
                                    |row, id| {
                                        row.child(button("stop", "Stop").danger().on_click(
                                            cx.listener(move |app, _, window, cx| {
                                                arcade::haptics::trigger(
                                                    arcade::haptics::Haptic::Medium,
                                                );
                                                app.action(Action::Stop(id.clone()), window, cx);
                                            }),
                                        ))
                                    },
                                )
                                // During a turn, Steer appears once there is something to send.
                                .when(!running || has_input, |row| {
                                    row.child(
                                        self.primary_action(
                                            button(
                                                "send",
                                                if store.is_some_and(|s| {
                                                    s.editing_prompt(owner).is_some()
                                                }) {
                                                    "Save"
                                                } else if store.is_some_and(|s| {
                                                    s.prefers_queue(owner, self.queue_next)
                                                }) {
                                                    "Queue"
                                                } else if running {
                                                    "Steer"
                                                } else {
                                                    "Send"
                                                },
                                            ),
                                            palette,
                                        )
                                        .disabled(!can_send)
                                        .on_click(
                                            cx.listener(|app, _, window, cx| {
                                                app.submit(window, cx)
                                            }),
                                        ),
                                    )
                                }),
                        )
                        .into_any_element(),
                );
                controls.into_iter().filter(move |_| !inline_terminal)
            })
    }

    /// A bounded vertical list directly above the composer: rows are easier to
    /// read at thumb width than wrapped chips, and the height stays bounded while
    /// the list scrolls.
    #[cfg(target_os = "android")]
    fn suggestion_list(
        &self,
        rows: Vec<SuggestionRow>,
        height: f32,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let palette = Palette::get(cx);
        let mono = cx.theme().mono_font_family.clone();
        let mut list = arcade::card(palette)
            .id("composer-suggestions")
            .p(px(6.))
            .gap(px(4.))
            .max_h(px(height))
            .overflow_y_scroll();
        for (index, row) in rows.into_iter().enumerate() {
            let title = row.title().to_owned();
            let label = row.label().to_owned();
            let accessible = row.accessibility_label();
            let chosen = row.clone();
            list = list.child(
                arcade::tappable_card(("composer-suggestion", index), palette, false)
                    .w_full()
                    .py(px(6.))
                    .px(px(10.))
                    .gap(px(2.))
                    .on_click(cx.listener(move |app, _, window, cx| {
                        arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                        app.choose_suggestion(chosen.clone(), window, cx);
                    }))
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .truncate()
                            .font_family(mono.clone())
                            .text_sm()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(rgb(palette.accent))
                            .child(title),
                    )
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .text_color(rgb(palette.muted))
                            .child(if label.is_empty() { accessible } else { label }),
                    ),
            );
        }
        list
    }

    fn toggle_conversation_tools(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        window.blur(cx);
        arcade::haptics::trigger(arcade::haptics::Haptic::Light);
        self.conversation_tools_open = !self.conversation_tools_open;
        if self.conversation_tools_open {
            self.session_actions.close();
            self.access_picker.close();
            self.planner_sheet = None;
            self.portable_task_sheet = None;
            self.file_preview.close();
            self.file_preview_task = None;
        }
        cx.notify();
    }

    /// Messages this thread sent to other sessions, folded to one line so they
    /// never take the transcript's space unasked.
    fn sent_messages(
        &self,
        owner: &str,
        messages: &serde_json::Value,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let palette = Palette::get(cx);
        let messages = ox_desk_core::session_message::recorded(messages);
        let latest = messages.last()?.to_label();
        let open = self.open_sent.contains(owner);
        let label = match messages.len() {
            1 => format!("1 message sent · {latest}"),
            count => format!("{count} messages sent · latest {latest}"),
        };
        let thread = owner.to_owned();
        let header = div()
            .id("sent-session-messages-toggle")
            .role(gpui::Role::Button)
            .aria_label(label.clone())
            .aria_expanded(open)
            .min_h(px(arcade::TOUCH_TARGET))
            .flex()
            .items_center()
            .gap_2()
            .px(px(12.))
            .border_b_1()
            .border_color(rgb(palette.line))
            .active(move |row| row.bg(rgb(palette.panel)))
            .child(arcade::disclosure(palette.muted, open))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_sm()
                    .text_color(rgb(palette.muted))
                    .child(label),
            )
            .on_click(cx.listener(move |app, _, _, cx| {
                arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                if !app.open_sent.remove(&thread) {
                    app.open_sent.insert(thread.clone());
                }
                cx.notify();
            }));
        Some(
            column()
                .gap(px(4.))
                .child(header)
                .when(open, |view| {
                    view.child(
                        column()
                            .id("sent-session-messages")
                            .max_h(px(200.))
                            .overflow_y_scroll()
                            .gap(px(4.))
                            .children(messages.into_iter().enumerate().map(|(index, message)| {
                                conversation_rows::relay_card(
                                    palette,
                                    &format!("sent-{index}"),
                                    message.sent(),
                                    None,
                                    cx,
                                )
                            })),
                    )
                })
                .into_any_element(),
        )
    }

    fn close_secret_request_sheet(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let ask_id = self
            .visible_approval()
            .filter(|ask| ask.secret_prompt().is_some())
            .map(|ask| ask.id.clone());
        if let Some(mut field) = self.secret_field.take() {
            field.clear(window, cx);
        }
        self.dismissed_secret_ask = ask_id;
        window.blur(cx);
    }

    fn submit_secret_request(
        &mut self,
        review: &ReviewedAsk,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self
            .store()
            .is_some_and(|store| store.answering_ask(&review.id))
        {
            return;
        }
        if !self.review_is_current(review, cx) {
            return;
        }
        let Some(mut field) = self.secret_field.take().filter(|f| &f.review == review) else {
            return;
        };
        let mut secret =
            ox_desk_core::asks::SecretString::new(field.input.read(cx).value().as_ref());
        field.clear(window, cx);
        self.dismissed_secret_ask = None;
        window.blur(cx);
        if secret.is_empty() {
            secret.zeroize();
            self.refresh_conversation(window, cx);
            cx.notify();
            return;
        }
        self.error = None;
        if let Some(store) = self.store_mut() {
            if let Err(error) = store.submit_secret(review.id.clone(), secret) {
                self.failure(error, cx);
                return;
            }
            arcade::haptics::trigger(arcade::haptics::Haptic::Success);
        } else {
            secret.zeroize();
        }
        self.refresh_conversation(window, cx);
        cx.notify();
    }

    fn decline_secret_request(
        &mut self,
        review: &ReviewedAsk,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self
            .store()
            .is_some_and(|store| store.answering_ask(&review.id))
        {
            return;
        }
        if !self.review_is_current(review, cx) {
            return;
        }
        if let Some(mut field) = self.secret_field.take() {
            field.clear(window, cx);
        }
        self.dismissed_secret_ask = None;
        window.blur(cx);
        self.error = None;
        if let Some(store) = self.store_mut() {
            if let Err(error) = store.decline_secret(review.id.clone()) {
                self.failure(error, cx);
                return;
            }
            arcade::haptics::trigger(arcade::haptics::Haptic::Warning);
        }
        self.refresh_conversation(window, cx);
        cx.notify();
    }

    fn secret_approval_sheet(
        &self,
        ask: &ox_desk_core::asks::Ask,
        secret: &ox_desk_core::asks::SecretPrompt,
        position: usize,
        total: usize,
        next_thread: Option<String>,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let palette = Palette::get(cx);
        let room = self.room(window);
        let review = self.reviewed_ask(&ask.id);
        let answering = self
            .store()
            .is_some_and(|store| store.answering_ask(&ask.id));
        let eyebrow_text = if total > 1 {
            format!("SECRET REQUEST · {position} OF {total}")
        } else {
            "SECRET REQUEST".to_owned()
        };

        if self.is_dismissed_secret_ask(ask) {
            let decline_review = review.clone();
            let compact = div()
                .id("approval")
                .flex()
                .flex_row()
                .flex_shrink_0()
                .overflow_hidden()
                .rounded(px(arcade::CARD_RADIUS))
                .bg(rgb(palette.panel))
                .border_1()
                .border_color(rgb(palette.line_strong))
                .child(arcade::stripe(palette.warning))
                .child(
                    column()
                        .flex_1()
                        .min_w_0()
                        .pl(px(9.))
                        .pr(px(12.))
                        .py(px(10.))
                        .child(arcade::eyebrow(palette, Tone::Warning, eyebrow_text, cx))
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(rgb(palette.fg))
                                .child(secret.label.clone()),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .gap_2()
                                .child(button("reopen-secret-ask", "Enter secret").on_click(
                                    cx.listener(|app, _, window, cx| {
                                        arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                                        app.dismissed_secret_ask = None;
                                        app.refresh_conversation(window, cx);
                                        cx.notify();
                                    }),
                                ))
                                .child(
                                    button("decline-secret-compact", "Decline")
                                        .disabled(decline_review.is_none() || answering)
                                        .on_click(cx.listener(move |app, _, window, cx| {
                                            if let Some(ref rev) = decline_review {
                                                app.decline_secret_request(rev, window, cx);
                                            }
                                        })),
                                ),
                        ),
                );
            return compact.into_any_element();
        }

        let matched_field = self
            .secret_field
            .as_ref()
            .filter(|f| Some(&f.review) == review.as_ref());
        let revealed = matched_field.is_some_and(|f| f.revealed);
        let ready = matched_field.is_some_and(|f| !f.input.read(cx).value().is_empty());

        let header = div()
            .flex()
            .items_center()
            .justify_between()
            .gap_2()
            .min_w_0()
            .child(div().min_w_0().truncate().child(arcade::eyebrow(
                palette,
                Tone::Warning,
                eyebrow_text,
                cx,
            )))
            .child(
                button("secret-ask-close", "Close")
                    .ghost()
                    .on_click(cx.listener(|app, _, window, cx| {
                        arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                        app.close_secret_request_sheet(window, cx);
                        cx.notify();
                    })),
            );

        let title_row = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .min_w_0()
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(rgb(palette.fg))
                    .child(secret.label.clone()),
            )
            .when_some(secret.env_var.as_ref(), |row, env_var| {
                row.child(arcade::status_pill(
                    palette,
                    Tone::Accent,
                    env_var.clone(),
                    cx,
                ))
            });

        let mut content = column()
            .flex_1()
            .min_w_0()
            .pl(px(9.))
            .pr(px(12.))
            .py(px(12.))
            .child(header)
            .child(title_row)
            .child(
                div()
                    .text_sm()
                    .text_color(rgb(palette.muted))
                    .child(secret.purpose.clone()),
            );

        if let Some(field_state) = matched_field {
            let input_entity = field_state.input.clone();
            let toggle_review = field_state.review.clone();
            content = content.child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .min_w_0()
                    .child(div().flex_1().min_w_0().child(keyboard_on_tap(
                        Input::new(&input_entity).min_h(px(arcade::TOUCH_TARGET)),
                        input_entity.read(cx).focus_handle(cx),
                    )))
                    .child(
                        button(
                            "toggle-secret-visibility",
                            if revealed { "Hide" } else { "Show" },
                        )
                        .disabled(answering)
                        .on_click(cx.listener(
                            move |app, _, window, cx| {
                                if let Some(field) = app
                                    .secret_field
                                    .as_mut()
                                    .filter(|f| f.review == toggle_review)
                                {
                                    arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                                    field.revealed = !field.revealed;
                                    let masked = !field.revealed;
                                    field
                                        .input
                                        .update(cx, |f, cx| f.set_masked(masked, window, cx));
                                    cx.notify();
                                }
                            },
                        )),
                    ),
            );
        }

        content = content.child(
            div()
                .text_xs()
                .text_color(rgb(palette.muted))
                .child(SECRET_PRIVACY_CAPTION),
        );

        let pane = div()
            .flex()
            .flex_row()
            .flex_shrink_0()
            .overflow_hidden()
            .rounded(px(arcade::CARD_RADIUS))
            .bg(rgb(palette.panel))
            .border_1()
            .border_color(rgb(palette.line_strong))
            .child(arcade::stripe(palette.warning))
            .child(content);

        let provide_review = review.clone();
        let decline_review = review.clone();
        let provide_base = button("provide-secret", "Provide securely")
            .w_full()
            .h(px(arcade::PRIMARY_HEIGHT));
        let provide_btn = if ready && !answering && provide_review.is_some() {
            arcade::primary_keycap(provide_base, palette)
        } else {
            arcade::disabled_keycap(provide_base, palette).disabled(true)
        }
        .on_click(cx.listener(move |app, _, window, cx| {
            if let Some(ref rev) = provide_review {
                app.submit_secret_request(rev, window, cx);
            }
        }));

        let decline_btn = button("decline-secret", "Decline")
            .w_full()
            .h(px(arcade::PRIMARY_HEIGHT))
            .disabled(decline_review.is_none() || answering)
            .on_click(cx.listener(move |app, _, window, cx| {
                if let Some(ref rev) = decline_review {
                    app.decline_secret_request(rev, window, cx);
                }
            }));

        let height = window.viewport_size().height.as_f32();
        let detail_cap = px((height * 0.40).clamp(140., 320.));
        let detail = div()
            .id("approval-detail")
            .min_h_0()
            .overflow_y_scroll()
            .child(pane);
        let decision_buttons = if room.short {
            div()
                .flex()
                .flex_row()
                .flex_wrap()
                .gap_2()
                .child(div().flex_1().min_w(px(136.)).child(decline_btn))
                .child(div().flex_1().min_w(px(152.)).child(provide_btn))
                .into_any_element()
        } else {
            column()
                .gap_2()
                .child(provide_btn)
                .child(decline_btn)
                .into_any_element()
        };
        let actions =
            column()
                .id("approval-answers")
                .flex_shrink_0()
                .gap_2()
                .child(decision_buttons)
                .when_some(next_thread, |view, thread| {
                    view.child(button("next-waiting", "Next waiting").w_full().on_click(
                        cx.listener(move |app, _, window, cx| {
                            arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                            app.open_thread(thread.clone(), window, cx);
                        }),
                    ))
                });
        let sheet = column().id("approval").min_h_0().gap_2();
        if room.short {
            sheet
                .flex_1()
                .child(detail.flex_1())
                .child(actions)
                .into_any_element()
        } else {
            sheet
                .flex_shrink_1()
                .max_h(relative(0.60))
                .child(detail.flex_shrink_1().max_h(detail_cap))
                .child(actions)
                .into_any_element()
        }
    }

    fn approval(
        &self,
        ask: &ox_desk_core::asks::Ask,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let palette = Palette::get(cx);
        let room = self.room(window);
        // In landscape the decisions sit beside the detail; in a short, narrow
        // window they share a row under it.
        let beside = room.short && room.wide;
        let in_a_row = room.short && !room.wide;
        let review = self.reviewed_ask(&ask.id);
        let asks = self.store().map(|store| store.asks()).unwrap_or_default();
        let total = asks.len();
        let index = asks.iter().position(|pending| pending.id == ask.id);
        let position = index.map_or(1, |index| index + 1);
        let label = if total > 1 {
            format!("NEEDS YOU · {position} OF {total}")
        } else if !ask.questions.is_empty() {
            "QUESTION".to_owned()
        } else {
            "NEEDS YOU · INSERT COIN".to_owned()
        };
        // Rotate after the current ask and wrap through the ones before it, so
        // three waiting threads cycle A → B → C → A instead of bouncing
        // between the first two forever.
        let next_thread = index.and_then(|index| {
            crate::rotation::next_index(asks.len(), index, |candidate| {
                asks[candidate].thread.as_deref() != ask.thread.as_deref()
            })
            .and_then(|next| asks[next].thread.clone())
        });
        if let Some(secret) = ask.secret_prompt() {
            return self.secret_approval_sheet(
                ask,
                secret,
                position,
                total,
                next_thread,
                window,
                cx,
            );
        }
        let mut content = column()
            .flex_1()
            .min_w_0()
            .pl(px(9.))
            .pr(px(12.))
            .py(px(12.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(arcade::status_pill(palette, Tone::Warning, label, cx)),
            )
            .child(
                div()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(rgb(palette.fg))
                    .child(ask.title().to_owned()),
            )
            .when(!ask.detail.is_empty(), |card| {
                card.child(div().text_sm().text_color(rgb(palette.muted)).child(
                    conversation_rows::selectable(
                        format!("ask-detail-{:?}", ask.id),
                        ask.detail.clone(),
                    ),
                ))
            });
        let (command, changes) = self.approval_subject(ask);
        let changes_shown = changes.is_some();
        if let Some(command) = command {
            let copy_key = code_copy::scoped_key(
                &self.origin,
                ask.thread.as_deref().unwrap_or_default(),
                "",
                &format!("ask-command-{:?}", ask.id),
                None,
                &command,
            );
            let command = SharedString::from(command);
            content = content.child(
                arcade::mono_well(palette, cx)
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .child(arcade::eyebrow(palette, Tone::Muted, "COMMAND", cx))
                            .child(code_copy::copy_pill(
                                "copy-ask-command",
                                palette,
                                palette.nav,
                                copy_key,
                                command.clone(),
                                "command",
                                false,
                                cx,
                            )),
                    )
                    .child(conversation_rows::selectable(
                        format!("ask-command-text-{:?}", ask.id),
                        command,
                    )),
            );
        }
        if let Some(changes) = changes {
            content = content.child(self.approval_changes(ask, changes, cx));
        }
        if in_a_row {
            content = content.children(ask.decisions().iter().filter_map(|decision| {
                let detail = decision.detail.as_ref()?;
                Some(
                    div()
                        .text_xs()
                        .text_color(rgb(palette.muted))
                        .child(format!("{}: {detail}", decision.label)),
                )
            }));
        }
        let primary_allow_index = ask.decisions().iter().position(|d| {
            arcade::haptics::approval_haptic(&d.label) == arcade::haptics::Haptic::Success
        });
        let decisions = column()
            .gap_2()
            .when(in_a_row, |row| row.flex_row().flex_wrap())
            .children(ask.decisions().iter().enumerate().map(|(index, decision)| {
                let review = review.clone();
                let haptic = arcade::haptics::approval_haptic(&decision.label);
                let is_negative = haptic == arcade::haptics::Haptic::Warning;
                let is_primary = primary_allow_index == Some(index);
                let label = match &decision.detail {
                    Some(detail) => format!("{}. {detail}", decision.label),
                    None => decision.label.clone(),
                };
                let base = button(("decision", index), decision.label.clone()).w_full();
                let decision_btn = if is_primary {
                    self.primary_action(base, palette)
                } else if is_negative {
                    base.danger().h(px(arcade::PRIMARY_HEIGHT))
                } else {
                    base.h(px(arcade::PRIMARY_HEIGHT))
                };
                let answering = self
                    .store()
                    .is_some_and(|store| store.answering_ask(&ask.id));
                column()
                    .when(in_a_row, |choice| choice.flex_1().min_w(px(120.)))
                    .when_some(
                        decision.detail.as_ref().filter(|_| !in_a_row),
                        |choice, detail| {
                            choice.child(
                                div()
                                    .text_xs()
                                    .text_color(rgb(palette.muted))
                                    .child(detail.clone()),
                            )
                        },
                    )
                    .child(
                        decision_btn
                            .accessibility_label(format!(
                                "Request {position} of {total}. {}. {label}",
                                ask.title()
                            ))
                            .disabled(review.is_none() || answering)
                            .on_click(cx.listener(move |app, _, window, cx| {
                                if let Some(review) = &review
                                    && !app
                                        .store()
                                        .is_some_and(|store| store.answering_ask(&review.id))
                                    && app.review_is_current(review, cx)
                                {
                                    arcade::haptics::trigger(haptic);
                                    app.action(
                                        Action::AnswerAsk(review.id.clone(), index),
                                        window,
                                        cx,
                                    );
                                }
                            })),
                    )
            }));
        let mut answers_footer = None;
        if let Some((form_review, fields)) = self
            .question_fields
            .as_ref()
            .filter(|(form_review, _)| Some(form_review) == review.as_ref())
        {
            let form_review = form_review.clone();
            // OpenCode takes each answer as a list and lets a question be skipped.
            let structured = self.store().is_some_and(|store| {
                store.profile().route.runtime == ox_desk_core::runtime::Runtime::OpenCode
            });
            let answered = |field: &Entity<InputState>| !field.read(cx).value().trim().is_empty();
            let ready = structured || fields.iter().all(answered);
            let skip = structured && !fields.iter().any(answered);
            content = content.children(ask.questions.iter().zip(fields).enumerate().map(
                |(index, (question, field))| {
                    let choices = question.options.as_deref().unwrap_or_default();
                    column()
                        .when(!question.header.trim().is_empty(), |view| {
                            view.child(
                                div()
                                    .text_xs()
                                    .text_color(rgb(palette.muted))
                                    .child(question.header.clone()),
                            )
                        })
                        .child(
                            div()
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .child(question.question.clone()),
                        )
                        .children(choices.iter().enumerate().map(|(item, choice)| {
                            let field = field.clone();
                            let label = choice.label.clone();
                            let multi = question.multi_select;
                            let selected = choice_selected(&field.read(cx).value(), &label, multi);
                            conversation_rows::option_row(
                                palette,
                                ("question-choice", index * 100 + item),
                                &label,
                                &choice.description,
                                selected,
                                multi,
                            )
                            .on_click(cx.listener(
                                move |_, _, window, cx| {
                                    arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                                    field.update(cx, |input, cx| {
                                        let answer = toggle_choice(&input.value(), &label, multi);
                                        input.set_value(answer, window, cx)
                                    });
                                    cx.notify();
                                },
                            ))
                        }))
                        .when(choices.is_empty() || question.is_other, |row| {
                            row.child(keyboard_on_tap(
                                Input::new(field).min_h(px(arcade::TOUCH_TARGET)),
                                field.read(cx).focus_handle(cx),
                            ))
                        })
                },
            ));
            let questions = ask.questions.clone();
            let answering = self
                .store()
                .is_some_and(|store| store.answering_ask(&ask.id));
            // Pinned below the scrolling detail so the keyboard never hides it.
            answers_footer = Some(
                arcade::primary_keycap(
                    button(
                        "answer-questions",
                        if skip {
                            "Skip questions"
                        } else if fields.len() == 1 {
                            "Send answer"
                        } else {
                            "Send answers"
                        },
                    )
                    .w_full(),
                    palette,
                )
                .disabled(!ready || answering)
                .on_click(cx.listener(move |app, _, window, cx| {
                    if app
                        .store()
                        .is_some_and(|store| store.answering_ask(&form_review.id))
                    {
                        return;
                    }
                    if !app.review_is_current(&form_review, cx) {
                        return;
                    }
                    if let Some((_, fields)) = app
                        .question_fields
                        .as_ref()
                        .filter(|(review, _)| review == &form_review)
                    {
                        let values = fields.iter().map(|field| field.read(cx).value());
                        let action = if structured {
                            Action::AnswerOpenCodeQuestions(
                                form_review.id.clone(),
                                values
                                    .zip(&questions)
                                    .map(|(value, question)| {
                                        ox_desk_core::asks::structured_answer(&value, question)
                                    })
                                    .collect(),
                            )
                        } else {
                            Action::AnswerQuestions(
                                form_review.id.clone(),
                                values.map(|value| value.to_string()).collect(),
                            )
                        };
                        arcade::haptics::trigger(arcade::haptics::Haptic::Success);
                        app.action(action, window, cx);
                    }
                }))
                .into_any_element(),
            );
        }
        let pane = div()
            .flex()
            .flex_row()
            .flex_shrink_0()
            .overflow_hidden()
            .rounded(px(arcade::CARD_RADIUS))
            .bg(rgb(palette.panel))
            .border_1()
            .border_color(rgb(palette.line_strong))
            .child(arcade::stripe(palette.warning))
            .child(content);
        // Shrink the detail first to keep ordinary decisions pinned. If the
        // controls alone exceed the available space, scroll the whole pane.
        let height = window.viewport_size().height.as_f32();
        let detail_cap = px(if changes_shown {
            // A diff needs lines around it to be judged.
            (height * 0.45).clamp(120., 420.)
        } else {
            (height * 0.36).clamp(120., 280.)
        });
        let detail = div()
            .id("approval-detail")
            .flex_shrink_1()
            .min_h(px(arcade::TOUCH_TARGET))
            .overflow_y_scroll()
            .child(pane);
        let sheet = column().id("approval").flex_shrink_1().gap_2();
        let answers =
            column()
                .gap_2()
                .when_some(self.interactive_terminal_button(ask, cx), |view, button| {
                    view.child(button)
                })
                .when_some(answers_footer, |view, answers| view.child(answers))
                .when(!ask.decisions().is_empty(), |view| {
                    view.child(arcade::card(palette).child(decisions))
                })
                .when_some(next_thread, |view, thread| {
                    view.child(button("next-waiting", "Next waiting ›").w_full().on_click(
                        cx.listener(move |app, _, window, cx| {
                            arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                            app.open_thread(thread.clone(), window, cx);
                        }),
                    ))
                });
        if beside {
            sheet
                .flex_1()
                .flex_row()
                .child(detail.flex_1().min_w_0().h_full())
                .child(
                    answers
                        .id("approval-answers")
                        .w(relative(0.4))
                        .h_full()
                        .overflow_y_scroll(),
                )
                .into_any_element()
        } else {
            sheet
                .max_h(relative(if room.short { 1. } else { 0.55 }))
                .overflow_y_scroll()
                .child(detail.when(!room.short, |detail| detail.max_h(detail_cap)))
                .child(answers)
                .into_any_element()
        }
    }

    /// What an approval is about: the exact command, or the changes it applies
    /// as patch text. The item's own command wins over the request's summary.
    fn approval_subject(&self, ask: &ox_desk_core::asks::Ask) -> (Option<String>, Option<String>) {
        let command = ask.command.as_ref().map(|command| command.command.clone());
        let Some(store) = self.store() else {
            return (command, None);
        };
        let preview =
            conversation_view::approval_preview(store.ask_preview(ask), command.as_deref());
        let runs_command = ask
            .thread
            .as_deref()
            .zip(ask.turn.clone())
            .zip(ask.item.clone())
            .and_then(|((thread, turn), item)| {
                store.transcript(thread)?.entry(&ItemKey { turn, item })
            })
            .is_some_and(|entry| matches!(entry.item, Item::CommandExecution { .. }));
        if runs_command {
            (preview.or(command), None)
        } else {
            (command, preview)
        }
    }

    /// The file changes waiting for approval, a page at a time.
    fn approval_changes(
        &self,
        ask: &ox_desk_core::asks::Ask,
        changes: String,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let palette = Palette::get(cx);
        let offset = self
            .ask_page
            .as_ref()
            .filter(|(id, _)| *id == ask.id)
            .map_or(0, |(_, offset)| *offset);
        let page = file_change::page([changes.as_str()], offset, file_change::PAGE_LINES);
        let more = page.more;
        let copy_key = code_copy::scoped_key(
            &self.origin,
            ask.thread.as_deref().unwrap_or_default(),
            "",
            &format!("ask-changes-{:?}", ask.id),
            None,
            &changes,
        );
        // Android refuses a larger copy, so the button takes the page on screen.
        let over = turn_review::FILE_COPY_LIMIT.is_some_and(|limit| changes.len() > limit);
        let copy = if over {
            let text = page.plain().unwrap_or_default();
            let feedback = copy_key.clone();
            code_copy::quiet_copy(
                "copy-ask-changes-page",
                palette,
                &copy_key,
                "Copy page",
                "visible changes",
            )
            .on_click(move |_, _, cx| code_copy::copy_text(feedback.clone(), &text, cx))
        } else {
            code_copy::copy_pill(
                "copy-ask-changes",
                palette,
                palette.panel,
                copy_key,
                changes.into(),
                "changes",
                false,
                cx,
            )
        };
        let steps = [
            (
                "Earlier lines",
                (offset > 0).then_some(offset.saturating_sub(file_change::PAGE_LINES)),
            ),
            (
                "More lines",
                more.then_some(offset.saturating_add(file_change::PAGE_LINES)),
            ),
        ];
        column()
            .w_full()
            .min_w_0()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(arcade::eyebrow(palette, Tone::Muted, "CHANGES", cx))
                    .child(copy),
            )
            .child(Self::patch_block(
                format!("ask-changes-{:?}-{offset}", ask.id).into(),
                page,
                cx,
            ))
            .when(offset > 0 || more, |view| {
                view.child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap_2()
                        .children(steps.into_iter().filter_map(|(label, next)| {
                            let next = next?;
                            let id = ask.id.clone();
                            Some(
                                button(SharedString::from(format!("ask-changes-{next}")), label)
                                    .on_click(cx.listener(move |app, _, _, cx| {
                                        arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                                        app.ask_page = Some((id.clone(), next));
                                        cx.notify();
                                    })),
                            )
                        })),
                )
            })
    }

    fn find_binding(&self) -> Option<crate::session_usage::Binding> {
        Some(crate::session_usage::Binding::new(
            self.client.as_ref()?.local_pairing_id().to_owned(),
            self.scope.clone()?,
            self.owner()?.to_owned(),
        ))
    }

    fn open_find_transcript(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.screen != Screen::Conversation {
            return;
        }
        let Some(binding) = self.find_binding() else {
            return;
        };
        self.interrupt_tap();
        self.find_owner = Some(binding);
        self.navigate(Screen::FindTranscript, window, cx);
        self.find_input.read(cx).focus_handle(cx).focus(window, cx);
    }

    /// The compact, dismissible `MATCH n/m` stepper shown in the conversation
    /// after jumping to a Find result.
    fn find_match_bar(&self, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        let jump = self.find_jump.as_ref()?;
        if self.find_binding().as_ref() != Some(&jump.binding) || jump.matches.is_empty() {
            return None;
        }
        let palette = Palette::get(cx);
        let total = jump.matches.len();
        let label = format!("MATCH {}/{}", jump.at + 1, total);
        let multiple = total > 1;
        Some(
            arcade::card(palette)
                .flex_shrink_0()
                .border_color(rgb(palette.accent))
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .child(arcade::eyebrow(palette, Tone::Accent, label, cx))
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .gap_2()
                                .child(
                                    button("find-match-prev", "↑ Older")
                                        .disabled(!multiple)
                                        .accessibility_label(
                                            "Previous match, older in the transcript",
                                        )
                                        .on_click(cx.listener(|app, _, window, cx| {
                                            app.step_find_match(1, window, cx)
                                        })),
                                )
                                .child(
                                    button("find-match-next", "↓ Newer")
                                        .disabled(!multiple)
                                        .accessibility_label("Next match, newer in the transcript")
                                        .on_click(cx.listener(|app, _, window, cx| {
                                            app.step_find_match(-1, window, cx)
                                        })),
                                )
                                .child(
                                    button("find-match-dismiss", "×")
                                        .accessibility_label("Dismiss match bar")
                                        .on_click(cx.listener(|app, _, _, cx| {
                                            app.find_jump = None;
                                            cx.notify();
                                        })),
                                ),
                        ),
                )
                .into_any_element(),
        )
    }

    /// Move the conversation to the previous or next Find match and highlight it.
    fn step_find_match(&mut self, direction: i32, _window: &mut Window, cx: &mut Context<Self>) {
        use crate::transcript_find::matches;
        let Some(jump) = self.find_jump.as_ref() else {
            return;
        };
        let binding = jump.binding.clone();
        let needle = jump.needle.clone();
        let current = jump.matches.get(jump.at).cloned();
        let (all, next, index) = {
            let Some(transcript) = self
                .store()
                .and_then(|store| store.transcript(binding.thread()))
            else {
                return;
            };
            let all: Vec<ItemKey> = matches(transcript, &needle)
                .map(|found| found.key.clone())
                .collect();
            if all.is_empty() {
                return;
            }
            let at = current
                .and_then(|key| all.iter().position(|item| *item == key))
                .unwrap_or(0);
            let next = crate::transcript_find::step(at, all.len(), direction);
            let index = transcript.row_index(&all[next]);
            (all, next, index)
        };
        self.reveal_tool_match(&all[next]);
        if let Some(jump) = self.find_jump.as_mut() {
            jump.matches = all;
            jump.at = next;
        }
        if let Some(index) = index {
            self.list.scroll_to(gpui::ListOffset {
                item_ix: index,
                offset_in_item: px(0.),
            });
        }
        cx.notify();
    }

    fn find_highlight(&self, key: &ItemKey) -> bool {
        self.find_jump
            .as_ref()
            .is_some_and(|jump| jump.matches.get(jump.at) == Some(key))
    }

    fn find_transcript_screen(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        use crate::transcript_find::{matches, query};

        let palette = Palette::get(cx);
        let view = column().flex_1();
        let Some(binding) = self
            .find_owner
            .as_ref()
            .filter(|binding| self.find_binding().as_ref() == Some(binding))
        else {
            return view.child(arcade::banner(
                palette,
                Tone::Warning,
                "CONVERSATION CHANGED",
                "This conversation changed. Go back and open Find again.",
                cx,
            ));
        };
        let Some(transcript) = self
            .store()
            .and_then(|store| store.transcript(binding.thread()))
        else {
            return view.child(arcade::banner(
                palette,
                Tone::Muted,
                "UNAVAILABLE",
                "The transcript is unavailable.",
                cx,
            ));
        };
        let has_query = !self.find_input.read(cx).value().is_empty();
        let view =
            view.child(
                arcade::card(palette).child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(div().flex_1().min_w_0().child(keyboard_on_tap(
                            Input::new(&self.find_input).min_h(px(arcade::TOUCH_TARGET)),
                            self.find_input.read(cx).focus_handle(cx),
                        )))
                        .when(has_query, |row| {
                            row.child(button("clear-find-transcript", "Clear").on_click(
                                cx.listener(|app, _, window, cx| {
                                    arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                                    app.find_input
                                        .update(cx, |input, cx| input.set_value("", window, cx));
                                    app.find_results = None;
                                    app.find_list.replace(Vec::new());
                                    cx.notify();
                                }),
                            ))
                        }),
                ),
            );
        let older = transcript
            .has_older()
            .then(|| self.older_pages.status(transcript));
        if self.find_results.is_none() {
            let needle = query(self.find_input.read(cx).value().as_ref());
            if needle.is_empty() {
                return view;
            }
            let mut matches = matches(transcript, &needle);
            let rows: Vec<_> = matches
                .by_ref()
                .take(self.find_limit)
                .map(|found| {
                    (
                        found.key.clone(),
                        format!("{} · {}", found.label, found.preview),
                    )
                })
                .collect();
            let more = matches.next().is_some();
            drop(matches);
            self.find_list
                .replace(rows.iter().map(|(key, _)| key.clone()).collect());
            self.find_results = Some((rows, more));
        }
        if let Some((rows, more)) = self.find_results.as_ref() {
            if rows.is_empty() {
                return view
                    .child(arcade::banner(
                        palette,
                        Tone::Muted,
                        "NO MATCHES",
                        if older.is_some() {
                            "No matches in the loaded messages."
                        } else {
                            "No matches in this conversation."
                        },
                        cx,
                    ))
                    .when_some(older, |view, status| {
                        use ox_desk_core::transcript::older::OlderStatus;
                        let loading = status == OlderStatus::Loading;
                        view.child(
                            button(
                                "find-older-messages",
                                match status {
                                    OlderStatus::Idle => "Search older messages",
                                    OlderStatus::Loading => "Loading older messages…",
                                    OlderStatus::Failed => "Older messages did not load. Retry",
                                },
                            )
                            .w_full()
                            .disabled(loading)
                            .on_click(cx.listener(
                                move |app, _, _, cx| {
                                    arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                                    app.load_older(status == OlderStatus::Failed, cx);
                                },
                            )),
                        )
                    });
            }
            let heading = if *more {
                format!("MATCHES · {}+", rows.len())
            } else {
                format!("MATCHES · {}", rows.len())
            };
            let view_handle = cx.weak_entity();
            return view
                .child(arcade::section_rule(palette, heading, cx))
                .child(mobile_list(
                    self.find_list.list.clone(),
                    move |index, window, cx| {
                        let Some(entity) = view_handle.upgrade() else {
                            return div().into_any_element();
                        };
                        entity.read(cx).find_result_row(index, &entity, window, cx)
                    },
                ));
        }
        view
    }

    fn select_find_result(
        &mut self,
        binding: &crate::session_usage::Binding,
        key: &ItemKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.screen != Screen::FindTranscript
            || self.find_binding().as_ref() != Some(binding)
            || self.find_owner.as_ref() != Some(binding)
        {
            return;
        }
        use crate::transcript_find::{matches, query};
        let needle = query(self.find_input.read(cx).value().as_ref());
        let jump = self
            .store()
            .and_then(|store| store.transcript(binding.thread()))
            .and_then(|current| {
                let index = current.row_index(key)?;
                let all: Vec<ItemKey> = matches(current, &needle)
                    .map(|found| found.key.clone())
                    .collect();
                let at = all.iter().position(|item| item == key)?;
                Some((index, all, at))
            });
        let Some((index, all, at)) = jump else { return };
        arcade::haptics::trigger(arcade::haptics::Haptic::Light);
        self.navigate(Screen::Conversation, window, cx);
        self.reveal_tool_match(key);
        self.find_jump = Some(FindJump {
            binding: binding.clone(),
            needle,
            matches: all,
            at,
        });
        self.list.scroll_to(gpui::ListOffset {
            item_ix: index,
            offset_in_item: px(0.),
        });
        cx.notify();
    }

    fn find_result_row(
        &self,
        index: usize,
        entity: &Entity<Self>,
        window: &Window,
        cx: &App,
    ) -> AnyElement {
        let palette = Palette::get(cx);
        let Some((rows, more)) = &self.find_results else {
            return div().into_any_element();
        };
        let Some(index) = index.checked_sub(1) else {
            return div().into_any_element();
        };
        if let Some((key, text)) = rows.get(index) {
            let key = key.clone();
            let binding = self.find_owner.clone();
            let (role, preview) = text.split_once(" · ").unwrap_or(("MATCH", text.as_str()));
            return column()
                .pb_2()
                .child(
                    arcade::tappable_card(
                        SharedString::from(format!("transcript-result-{}-{}", key.turn, key.item)),
                        palette,
                        false,
                    )
                    .child(arcade::eyebrow(
                        palette,
                        Tone::Accent,
                        role.to_uppercase(),
                        cx,
                    ))
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .text_sm()
                            .text_color(rgb(palette.fg))
                            .child(preview.to_owned()),
                    )
                    .on_click(window.listener_for(
                        entity,
                        move |app, _, window, cx| {
                            if let Some(binding) = binding.as_ref() {
                                app.select_find_result(binding, &key, window, cx);
                            }
                        },
                    )),
                )
                .into_any_element();
        }
        if *more {
            return button("more-transcript-results", "Show older matches")
                .w_full()
                .on_click(window.listener_for(entity, |app, _, _, cx| {
                    if app.screen == Screen::FindTranscript {
                        arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                        app.find_limit = app
                            .find_limit
                            .saturating_add(crate::transcript_find::RESULTS_PER_PAGE);
                        app.find_results = None;
                        cx.notify();
                    }
                }))
                .into_any_element();
        }
        div().into_any_element()
    }

    fn message_row(
        &self,
        index: usize,
        layout: MarkdownLayout,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let entity = cx.entity();
        let Some(transcript) = self.owner().and_then(|id| self.store()?.transcript(id)) else {
            return div().into_any_element();
        };
        #[cfg(all(target_os = "ios", target_abi = "sim"))]
        scroll_test::record_row(index);
        let body = match transcript.row(index) {
            Some(Row::Message(key)) => {
                self.transcript_item(index, key, transcript, &entity, layout, window, cx)
            }
            Some(Row::Tools(keys)) if keys.len() == 1 => {
                self.transcript_item(index, &keys[0], transcript, &entity, layout, window, cx)
            }
            Some(Row::Tools(keys)) => {
                self.tool_group(index, keys, transcript, &entity, layout, window, cx)
            }
            None => return div().into_any_element(),
        };
        let Some((turn, summary)) = transcript.turn_change_summary(index) else {
            return body;
        };
        let Some(binding) = self.turn_review_binding(Some(turn)) else {
            return body;
        };
        let palette = Palette::get(cx);
        let chip = button(("turn-change-summary", index), summary.files_label())
            .accessibility_label(summary.accessibility_label())
            .when(summary.added != 0 || summary.removed != 0, |button| {
                button
                    .child(
                        div()
                            .text_color(rgb(palette.success))
                            .child(format!("+{}", summary.added)),
                    )
                    .child(
                        div()
                            .text_color(rgb(palette.error))
                            .child(format!("−{}", summary.removed)),
                    )
            })
            .on_click(window.listener_for(&entity, move |app, _, window, cx| {
                app.open_turn_review(&binding, window, cx);
            }));
        column()
            .child(body)
            .child(
                column()
                    .items_start()
                    .px(px(12.))
                    .gap(px(4.))
                    .child(chip)
                    .when(summary.partial, |footer| {
                        footer.child(div().text_xs().text_color(rgb(palette.muted)).child(
                            if summary.added == 0 && summary.removed == 0 {
                                "Line counts unavailable"
                            } else {
                                "Partial line counts"
                            },
                        ))
                    }),
            )
            .into_any_element()
    }

    fn turn_review_binding(&self, turn: Option<&str>) -> Option<turn_review::Binding> {
        Some(turn_review::Binding {
            scope: self.scope.clone()?,
            thread: self.owner()?.to_owned(),
            origin: self.origin.clone(),
            turn: turn.map(str::to_owned),
        })
    }

    fn open_turn_review(
        &mut self,
        binding: &turn_review::Binding,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.screen == Screen::Conversation
            && binding.is_current(self.scope.as_ref(), self.owner(), &self.origin)
        {
            arcade::haptics::trigger(arcade::haptics::Haptic::Light);
            self.conversation_tools_open = false;
            self.stash_active_review_note(cx);
            self.clear_review_note_field(window, cx);
            self.turn_review = Some(turn_review::State::new(binding.clone()));
            self.navigate(Screen::TurnReview, window, cx);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn transcript_item(
        &self,
        index: usize,
        key: &ItemKey,
        transcript: &Transcript,
        entity: &Entity<Self>,
        layout: MarkdownLayout,
        window: &Window,
        cx: &mut App,
    ) -> AnyElement {
        let Some(entry) = transcript.entry(key) else {
            return div().into_any_element();
        };
        let element = self.message(index, key, entry, transcript, entity, layout, window, cx);
        if self.find_highlight(key) {
            let palette = Palette::get(cx);
            let highlight = div()
                .rounded(px(arcade::CARD_RADIUS))
                .border_1()
                .border_color(rgb(palette.accent))
                .bg(rgb(arcade::mix(palette.panel, palette.accent, 14)))
                .child(element);
            #[cfg(all(target_os = "ios", target_abi = "sim"))]
            let highlight = scroll_test::find::observe_highlight(index, highlight);
            highlight.into_any_element()
        } else {
            element
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn message(
        &self,
        index: usize,
        key: &ItemKey,
        entry: &Entry,
        transcript: &Transcript,
        entity: &Entity<Self>,
        layout: MarkdownLayout,
        window: &Window,
        cx: &mut App,
    ) -> AnyElement {
        let palette = Palette::get(cx);
        let link_cwd = self
            .owner()
            .and_then(|id| self.store()?.catalog_row(id).map(|row| row.cwd.clone()))
            .or_else(|| self.scope.as_ref().map(|scope| scope.project.clone()))
            .unwrap_or_default();
        let link_app = entity.downgrade();
        let ask_side = |text: String| {
            self.has_review_tool(ox_desk_core::host_protocol::SIDE_CHAT_CAPABILITY)
                .then(|| {
                    let app = entity.downgrade();
                    let turn_id = key.turn.clone();
                    conversation_rows::side_button(("side-message", index), palette).on_click(
                        move |_, w, cx| {
                            let _ = app.update(cx, |a, cx| {
                                a.open_question(
                                    ox_desk_core::side_chat::SideChatAnchor::Message {
                                        turn_id: turn_id.clone(),
                                        excerpt: text.clone(),
                                    },
                                    w,
                                    cx,
                                )
                            });
                        },
                    )
                })
        };
        let quote = |role: String, text: String| {
            let entity = entity.downgrade();
            let feedback =
                code_copy::quote_key(&self.origin, self.owner().unwrap_or_default(), key);
            let quoted = code_copy::state(&feedback) == code_copy::CopyState::Copied;
            conversation_rows::quote_button(("quote", index), palette, quoted).on_click(
                move |_, _, cx| {
                    let _ = entity.update(cx, |app, cx| {
                        if app.store().is_none() {
                            return;
                        }
                        app.add_context(
                            ox_desk_core::mentions::ComposerContext::MessageQuote {
                                role: role.clone(),
                                excerpt: text.clone(),
                            },
                            cx,
                        );
                        code_copy::record_feedback(
                            feedback.clone(),
                            code_copy::CopyState::Copied,
                            cx,
                        );
                    });
                },
            )
        };
        let still_arriving =
            index + 1 == transcript.len() && transcript.active_turn() == Some(key.turn.as_str());
        let Item::FileChange { status, changes } = &entry.item else {
            return match &entry.item {
                Item::UserMessage { content, source } => {
                    let text = conversation_view::prompt_text(content);
                    let id = format!("{}-{}", key.turn, key.item);
                    let relay = ox_desk_core::session_message::relay(*source, &text);
                    let (label, text, footer) = if let Some(message) = &relay {
                        (message.from_label(), message.text.clone(), None)
                    } else {
                        let carried = self.owner().and_then(|owner| {
                            ox_desk_core::handoff::fold(
                                self.store()?.origin(owner),
                                transcript,
                                key,
                                &text,
                            )
                        });
                        match carried {
                            Some((context, request)) => {
                                let open = self.open_context.as_ref() == Some(key);
                                let toggle = self
                                    .carried_context(index, key, context, open, entity, window, cx);
                                ("YOU".to_owned(), request.to_owned(), Some(toggle))
                            }
                            None => ("YOU".to_owned(), text, None),
                        }
                    };
                    let actions = conversation_rows::message_actions(
                        quote(label.clone(), text.clone()),
                        ask_side(text.clone()),
                        self.copy_part(
                            key,
                            CopyPart::Message,
                            "Copy",
                            text.len(),
                            entity,
                            window,
                            cx,
                        ),
                    );
                    div()
                        .py(px(6.))
                        .child(if let Some(message) = relay {
                            conversation_rows::relay_card(palette, &id, message, Some(actions), cx)
                        } else {
                            conversation_rows::prompt_card(
                                palette,
                                &id,
                                label,
                                text,
                                Some(actions.into_any_element()),
                                footer,
                                cx,
                            )
                        })
                        .into_any_element()
                }
                Item::AgentMessage { text, is_update } => {
                    let md = self.conversation_markdown(
                        key,
                        entry.revision,
                        text,
                        link_app,
                        link_cwd,
                        layout,
                        cx,
                    );
                    // Progress notes come in runs and text still arriving is
                    // not worth copying, so neither gets a button.
                    let actions =
                        (!is_update && !still_arriving && !text.trim().is_empty()).then(|| {
                            conversation_rows::message_actions(
                                quote("Agent".into(), text.to_string()),
                                ask_side(text.to_string()),
                                self.copy_part(
                                    key,
                                    CopyPart::Message,
                                    "Copy",
                                    text.len(),
                                    entity,
                                    window,
                                    cx,
                                ),
                            )
                        });
                    column()
                        .w_full()
                        .min_w_0()
                        .px(px(12.))
                        .py(px(8.))
                        .gap(px(4.))
                        .child(arcade::eyebrow(
                            palette,
                            Tone::Accent,
                            if *is_update { "PROGRESS" } else { "AGENT" },
                            cx,
                        ))
                        .child(md)
                        .children(actions)
                        .into_any_element()
                }
                Item::Plan { text } => {
                    let md = self.conversation_markdown(
                        key,
                        entry.revision,
                        text,
                        link_app,
                        link_cwd,
                        layout,
                        cx,
                    );
                    let copy = (!still_arriving && !text.trim().is_empty()).then(|| {
                        conversation_rows::copy_footer(self.copy_part(
                            key,
                            CopyPart::Message,
                            "Copy plan",
                            text.len(),
                            entity,
                            window,
                            cx,
                        ))
                    });
                    div()
                        .py(px(6.))
                        .child(
                            arcade::card(palette)
                                .child(arcade::eyebrow(palette, Tone::Success, "PLAN", cx))
                                .child(md)
                                .children(copy),
                        )
                        .into_any_element()
                }
                Item::Reasoning { summary } => {
                    let md = self.conversation_markdown_with(
                        key,
                        entry.revision,
                        || {
                            std::borrow::Cow::Owned(
                                reasoning_parts(summary).collect::<Vec<_>>().join("\n\n"),
                            )
                        },
                        link_app,
                        link_cwd,
                        layout,
                        cx,
                    );
                    column()
                        .w_full()
                        .min_w_0()
                        .px(px(12.))
                        .py(px(6.))
                        .gap(px(4.))
                        .child(arcade::eyebrow(
                            palette,
                            Tone::Muted,
                            "REASONING SUMMARY",
                            cx,
                        ))
                        .child(md)
                        .into_any_element()
                }
                Item::CommandExecution {
                    command,
                    status,
                    aggregated_output,
                    exit_code,
                    ..
                } => {
                    let open = self.open_command.as_ref() == Some(key);
                    let (state, tone) = conversation_view::activity_status(status, *exit_code);
                    let preview = command
                        .lines()
                        .find(|line| !line.trim().is_empty())
                        .map(str::trim)
                        .unwrap_or_default()
                        .to_owned();
                    let toggle_key = key.clone();
                    column()
                        .py(px(3.))
                        .gap(px(4.))
                        .child(
                            div()
                                .id(SharedString::from(format!("command-{}", key.item)))
                                .min_h(px(arcade::TOUCH_TARGET))
                                .flex()
                                .items_center()
                                .px(px(12.))
                                .border_b_1()
                                .border_color(rgb(palette.line))
                                .active(move |row| row.bg(rgb(palette.panel)))
                                .child(
                                    div()
                                        .w_full()
                                        .min_w_0()
                                        .flex()
                                        .items_center()
                                        .gap_2()
                                        .child(arcade::disclosure(palette.muted, open))
                                        .child(arcade::eyebrow(palette, Tone::Muted, "CMD", cx))
                                        .when(!preview.is_empty(), |row| {
                                            row.child(
                                                div()
                                                    .flex_1()
                                                    .min_w_0()
                                                    .truncate()
                                                    .font_family(
                                                        cx.theme().mono_font_family.clone(),
                                                    )
                                                    .text_xs()
                                                    .text_color(rgb(palette.fg))
                                                    .child(preview),
                                            )
                                        })
                                        .when(!state.is_empty(), |row| {
                                            row.child(arcade::eyebrow(palette, tone, state, cx))
                                        }),
                                )
                                .on_click(window.listener_for(entity, move |app, _, _, cx| {
                                    arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                                    app.toggle_command(&toggle_key, cx);
                                })),
                        )
                        .when(open, |row| {
                            let printed = conversation_view::command_output(
                                aggregated_output.as_deref(),
                                &entry.output,
                            );
                            let copy_key = code_copy::scoped_key(
                                &self.origin,
                                self.owner().unwrap_or_default(),
                                &key.turn,
                                &key.item,
                                None,
                                command,
                            );
                            row.child(
                                arcade::mono_well(palette, cx)
                                    .when(!command.is_empty(), |well| {
                                        well.child(
                                            div()
                                                .flex()
                                                .items_center()
                                                .justify_between()
                                                .gap_2()
                                                .child(arcade::eyebrow(
                                                    palette,
                                                    Tone::Muted,
                                                    "COMMAND",
                                                    cx,
                                                ))
                                                .child(code_copy::copy_pill(
                                                    SharedString::from(format!(
                                                        "copy-command-{}",
                                                        key.item
                                                    )),
                                                    palette,
                                                    palette.nav,
                                                    copy_key,
                                                    SharedString::from(command.clone()),
                                                    "command",
                                                    false,
                                                    cx,
                                                )),
                                        )
                                    })
                                    .child(conversation_rows::selectable(
                                        format!("command-text-{}-{}", key.turn, key.item),
                                        command.clone(),
                                    ))
                                    .when(!printed.trim().is_empty(), |well| {
                                        well.children(
                                            self.output_rows(
                                                index, key, printed, entity, window, cx,
                                            ),
                                        )
                                    }),
                            )
                        })
                        .into_any_element()
                }
                Item::AgentOperation { tool, status, .. } | Item::ToolCall { tool, status } => {
                    tool_activity(tool, status, palette, cx).into_any_element()
                }
                Item::McpToolCall {
                    tool,
                    server,
                    status,
                } => tool_activity(&format!("{server}/{tool}"), status, palette, cx)
                    .into_any_element(),
                Item::WebSearch { query } => div()
                    .py(px(4.))
                    .child(
                        arcade::card(palette)
                            .child(arcade::eyebrow(palette, Tone::Accent, "SEARCH", cx))
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(rgb(palette.fg))
                                    .child(query.clone()),
                            ),
                    )
                    .into_any_element(),
                Item::Unknown { kind, status } => {
                    let (state, tone) = conversation_view::activity_status(status, None);
                    div()
                        .py(px(4.))
                        .child(
                            arcade::card(palette)
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .justify_between()
                                        .gap_2()
                                        .child(arcade::eyebrow(
                                            palette,
                                            Tone::Muted,
                                            "ACTIVITY",
                                            cx,
                                        ))
                                        .when(!state.is_empty(), |row| {
                                            row.child(arcade::eyebrow(palette, tone, state, cx))
                                        }),
                                )
                                .child(
                                    div()
                                        .text_sm()
                                        .text_color(rgb(palette.muted))
                                        .child(kind.clone()),
                                ),
                        )
                        .into_any_element()
                }
                Item::FileChange { .. } => unreachable!("handled above"),
            };
        };
        self.file_change_message(index, key, status, changes, transcript, entity, window, cx)
    }

    fn toggle_command(&mut self, key: &ItemKey, cx: &mut Context<Self>) {
        let previous = self.open_command.take();
        let Some(transcript) = self.owner().and_then(|id| self.store()?.transcript(id)) else {
            return;
        };
        let Some(index) = transcript.row_index(key) else {
            return;
        };
        if previous.as_ref() != Some(key) {
            let old_index = previous.and_then(|previous| transcript.row_index(&previous));
            self.hold_place();
            self.open_command = Some(key.clone());
            self.output_steps = 1;
            if let Some(old_index) = old_index
                && old_index != index
            {
                self.list.remeasure_items(old_index..old_index + 1);
            }
        }
        self.list.remeasure_items(index..index + 1);
        cx.notify();
    }

    /// The end of a command's output, with a way back to its start and a copy
    /// of everything the phone has.
    fn output_rows(
        &self,
        index: usize,
        key: &ItemKey,
        printed: &str,
        entity: &Entity<Self>,
        window: &Window,
        cx: &App,
    ) -> Vec<AnyElement> {
        let palette = Palette::get(cx);
        let tail = conversation_view::output_tail(
            printed,
            conversation_view::OUTPUT_STEP.saturating_mul(self.output_steps),
        );
        let mut rows = vec![
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap_2()
                .child(arcade::eyebrow(palette, Tone::Muted, "OUTPUT", cx))
                .child(self.copy_part(
                    key,
                    CopyPart::Output,
                    "Copy",
                    printed.len(),
                    entity,
                    window,
                    cx,
                ))
                .into_any_element(),
        ];
        if tail.hidden_lines > 0 {
            let label = match tail.hidden_lines {
                1 => "Show earlier output · 1 line".to_owned(),
                lines => format!("Show earlier output · {lines} lines"),
            };
            rows.push(
                button("show-earlier-output", label)
                    .ghost()
                    .on_click(window.listener_for(entity, move |app, _, _, cx| {
                        arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                        app.hold_place();
                        app.output_steps += 1;
                        app.list.remeasure_items(index..index + 1);
                        cx.notify();
                    }))
                    .into_any_element(),
            );
        }
        rows.push(
            div()
                .w_full()
                .min_w_0()
                .text_color(rgb(palette.muted))
                .child(conversation_rows::selectable(
                    format!("command-output-{}-{}", key.turn, key.item),
                    tail.text.to_owned(),
                ))
                .into_any_element(),
        );
        rows
    }

    /// The earlier conversation a continued thread carries in its first
    /// message, folded below the person's own request.
    #[allow(clippy::too_many_arguments)]
    fn carried_context(
        &self,
        index: usize,
        key: &ItemKey,
        context: &str,
        open: bool,
        entity: &Entity<Self>,
        window: &Window,
        cx: &App,
    ) -> AnyElement {
        let palette = Palette::get(cx);
        let toggle_key = key.clone();
        let label = "Context from the earlier conversation";
        column()
            .gap(px(4.))
            .child(
                div()
                    .id("carried-context")
                    .role(gpui::Role::Button)
                    .aria_label(label)
                    .aria_expanded(open)
                    .min_h(px(arcade::TOUCH_TARGET))
                    .flex()
                    .items_center()
                    .gap_2()
                    .text_sm()
                    .text_color(rgb(palette.muted))
                    .active(move |row| row.text_color(rgb(palette.fg)))
                    .child(arcade::disclosure(palette.muted, open))
                    .child(div().flex_1().min_w_0().child(label))
                    .on_click(window.listener_for(entity, move |app, _, _, cx| {
                        arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                        if app.open_context.take().is_none() {
                            app.hold_place();
                            app.open_context = Some(toggle_key.clone());
                        }
                        app.list.remeasure_items(index..index + 1);
                        cx.notify();
                    })),
            )
            .when(open, |view| {
                view.child(
                    div()
                        .w_full()
                        .min_w_0()
                        .text_sm()
                        .text_color(rgb(palette.muted))
                        .child(conversation_rows::selectable(
                            format!("carried-context-{}", key.item),
                            context.trim().to_owned(),
                        )),
                )
            })
            .into_any_element()
    }

    /// A file edit already projected into the signed transcript. Opening a row
    /// lays out a bounded page of the exact patch text; it never reads the path,
    /// runs a command, follows a link or copies anything.
    #[allow(clippy::too_many_arguments)]
    fn file_change_message(
        &self,
        index: usize,
        key: &ItemKey,
        status: &str,
        changes: &[FileChange],
        transcript: &Transcript,
        entity: &Entity<Self>,
        window: &Window,
        cx: &App,
    ) -> AnyElement {
        let palette = Palette::get(cx);
        let pending = patch_pending(status);
        let count = match changes.len() {
            0 => "No files".to_owned(),
            1 => "1 file".to_owned(),
            count => format!("{count} files"),
        };
        let (state, tone) = conversation_view::activity_status(status, None);
        let mut card = arcade::card(palette).my(px(4.)).child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap_2()
                .child(arcade::eyebrow(palette, Tone::Accent, "FILES", cx))
                .child(arcade::status_pill(
                    palette,
                    tone,
                    if state.is_empty() {
                        count.clone()
                    } else {
                        format!("{state} · {count}")
                    },
                    cx,
                )),
        );
        if changes.is_empty() {
            card = card.child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(if pending {
                        "No file changes reported yet."
                    } else {
                        "No file changes in this item."
                    }),
            );
            return card.into_any_element();
        }

        // The turn review is already in this transcript. It is only consulted
        // when the item itself carries no patch for a path.
        let turn_patches = if changes
            .iter()
            .all(|change| file_change::has_text(change.diff.as_ref()))
        {
            Vec::new()
        } else {
            transcript
                .reviews
                .get(&key.turn)
                .map(|review| review.file_groups())
                .unwrap_or_default()
        };
        if let Some(binding) = self.turn_review_binding(Some(&key.turn)) {
            card = card.child(
                button(
                    SharedString::from(format!("review-turn-{}", key.item)),
                    "Review this turn",
                )
                .w_full()
                .accessibility_label("Review changed files in this turn")
                .on_click(window.listener_for(
                    entity,
                    move |app, _, window, cx| {
                        app.open_turn_review(&binding, window, cx);
                    },
                )),
            );
        }

        for (file_index, change) in changes.iter().enumerate() {
            let use_turn_patch = !file_change::has_text(change.diff.as_ref());
            let patches: Vec<&FileChange> = if use_turn_patch {
                turn_patches
                    .iter()
                    .filter(|(path, _)| *path == change.path.as_str())
                    .flat_map(|(_, patches)| patches.iter().copied())
                    .filter(|patch| file_change::has_text(patch.diff.as_ref()))
                    .collect()
            } else {
                vec![change]
            };
            let path = if change.path.is_empty() {
                "Patch"
            } else {
                change.path.as_str()
            };
            if patches.is_empty() {
                card = card.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .py_1()
                        .child(div().text_sm().child(path.to_owned()))
                        .child(
                            div()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child(if pending {
                                    "Patch not available yet."
                                } else {
                                    "Diff unavailable in this transcript."
                                }),
                        ),
                );
                continue;
            }

            let patch_key = (key.turn.clone(), key.item.clone(), file_index);
            let shown = self
                .file_patch
                .as_ref()
                .filter(|(key, _)| key == &patch_key)
                .map(|(_, offset)| *offset);
            let open = shown.is_some();
            let toggle_key = patch_key.clone();
            let mut file = column().gap_1().child(
                arcade::tappable_card(
                    SharedString::from(format!("file-patch-{}-{file_index}", key.item)),
                    palette,
                    open,
                )
                .py(px(8.))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .min_w_0()
                        .child(arcade::disclosure(palette.muted, open))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .font_family(cx.theme().mono_font_family.clone())
                                .text_xs()
                                .text_color(rgb(palette.fg))
                                .child(path.to_owned()),
                        ),
                )
                .on_click(window.listener_for(entity, move |app, _, _, cx| {
                    arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                    let previous = app.file_patch.take();
                    if let Some(((turn, item, _), _)) = &previous
                        && let Some(old_index) = app
                            .owner()
                            .and_then(|id| app.store()?.transcript(id))
                            .and_then(|transcript| {
                                transcript.row_index(&ItemKey {
                                    turn: turn.clone(),
                                    item: item.clone(),
                                })
                            })
                        && old_index != index
                    {
                        app.list.remeasure_items(old_index..old_index + 1);
                    }
                    if previous.is_none_or(|(key, _)| key != toggle_key) {
                        app.hold_place();
                        app.file_patch = Some((toggle_key.clone(), 0));
                    }
                    app.list.remeasure_items(index..index + 1);
                    cx.notify();
                })),
            );

            if let Some(shown) = shown {
                if use_turn_patch {
                    file = file.child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child("From this turn's transcript patch."),
                    );
                }
                let page = patch_page(&patches, shown);
                let more = page.more;
                let scroll_id = SharedString::from(format!(
                    "inline-patch-scroll-{}-{file_index}-{shown}",
                    key.item
                ));
                let mut block = Self::patch_block(scroll_id, page, cx);
                let controls = div().flex().gap_2().children(
                    [
                        (
                            "Previous",
                            (shown > 0).then_some(shown.saturating_sub(file_change::PAGE_LINES)),
                        ),
                        (
                            "Next",
                            more.then_some(shown.saturating_add(file_change::PAGE_LINES)),
                        ),
                    ]
                    .into_iter()
                    .filter_map(|(label, offset)| offset.map(|offset| (label, offset)))
                    .map(|(label, offset)| {
                        let key = patch_key.clone();
                        button(
                            SharedString::from(format!(
                                "file-patch-{label}-{}-{file_index}",
                                key.1
                            )),
                            label,
                        )
                        .on_click(window.listener_for(
                            entity,
                            move |app, _, _, cx| {
                                if let Some((current, displayed)) = app.file_patch.as_mut()
                                    && *current == key
                                {
                                    *displayed = offset;
                                    app.list.remeasure_items(index..index + 1);
                                    cx.notify();
                                }
                            },
                        ))
                    }),
                );
                block = block.child(controls);
                file = file.child(block);
            }
            card = card.child(file);
        }
        card.into_any_element()
    }

    /// One bounded page of exact patch text, shared by the inline preview and
    /// the turn review. Only display rows are capped; the text is unchanged.
    pub(crate) fn patch_block(id: SharedString, page: file_change::Page, cx: &App) -> gpui::Div {
        Self::patch_block_for_path("", id, page, cx)
    }

    pub(crate) fn patch_block_for_path(
        path: &str,
        id: SharedString,
        page: file_change::Page,
        cx: &App,
    ) -> gpui::Div {
        let palette = Palette::get(cx);
        let raw_lines: Vec<&str> = page.lines.iter().map(|l| l.text.as_str()).collect();
        let highlights = if path.is_empty() {
            vec![Vec::new(); raw_lines.len()]
        } else {
            syntax::highlight_diff_lines(path, &raw_lines, palette, cx)
        };
        let rows =
            page.lines.into_iter().zip(highlights).map(|(line, spans)| {
                Self::patch_text_row_styled(line, spans, cx).into_any_element()
            });
        Self::patch_rows_block(id, rows, cx)
    }

    fn patch_text_row_styled(
        line: file_change::Line,
        spans: syntax::LineHighlights,
        cx: &App,
    ) -> gpui::Div {
        let palette = Palette::get(cx);
        let (color, background) = match line.kind {
            file_change::Kind::Added => (
                palette.success,
                Some(arcade::mix(palette.nav, palette.success, 14)),
            ),
            file_change::Kind::Removed => (
                palette.error,
                Some(arcade::mix(palette.nav, palette.error, 14)),
            ),
            file_change::Kind::Hunk => (palette.muted, None),
            file_change::Kind::Other => (palette.fg, None),
        };
        let base_color = if spans.is_empty() { color } else { palette.fg };
        let mut styled = gpui::StyledText::new(line.text);
        if !spans.is_empty() {
            styled = styled.with_highlights(spans);
        }
        div()
            .whitespace_nowrap()
            .px(px(4.))
            .text_color(rgb(base_color))
            .when_some(background, |row, background| row.bg(rgb(background)))
            .child(styled)
    }

    fn patch_rows_block(
        id: SharedString,
        rows: impl IntoIterator<Item = AnyElement>,
        cx: &App,
    ) -> gpui::Div {
        let palette = Palette::get(cx);
        let lines = column()
            .gap_1()
            .font_family(cx.theme().mono_font_family.clone())
            .text_sm()
            .children(rows);
        arcade::mono_well(palette, cx)
            .w_full()
            .min_w_0()
            .child(lines.overflow_x_scrollbar().id(id).w_full().min_w_0())
    }

    #[allow(clippy::too_many_arguments)]
    fn review_patch_block(
        &self,
        path: &str,
        id: SharedString,
        page: file_change::Page,
        state: &turn_review::State,
        note_key: Option<&turn_review::ReviewNoteKey>,
        target: Option<&turn_review::CopyTarget>,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let palette = Palette::get(cx);
        let raw_lines: Vec<&str> = page.lines.iter().map(|l| l.text.as_str()).collect();
        let highlights = if path.is_empty() {
            vec![Vec::new(); raw_lines.len()]
        } else {
            syntax::highlight_diff_lines(path, &raw_lines, palette, cx)
        };
        let (Some(target), Some(expected_key)) = (target, note_key) else {
            return Self::patch_block_for_path(path, id, page, cx);
        };
        let picking = state.picking_line() && state.active_note_key() == Some(expected_key);
        let page = std::sync::Arc::new(page);
        let selected_range = picking
            .then(|| {
                state
                    .active_range_on(&page)
                    .map(|r| r.rows)
                    .or_else(|| state.selected_line(&page).map(|line| line.rows.clone()))
            })
            .flatten();
        let rows: Vec<_> = page
            .lines
            .iter()
            .cloned()
            .zip(highlights)
            .enumerate()
            .map(|(index, (line, spans))| {
                if line.kind == file_change::Kind::Hunk && page.hunk_range(index).is_some() {
                    let ask = self
                        .has_review_tool(ox_desk_core::host_protocol::SIDE_CHAT_CAPABILITY)
                        .then(|| {
                            let scope = state.git_diff_request().unwrap_or_else(|| {
                                ox_desk_core::host_protocol::GitDiffScope::Checkpoint {
                                    turn: state.binding.turn.clone().unwrap_or_default(),
                                }
                            });
                            let excerpt = page.lines[index..]
                                .iter()
                                .enumerate()
                                .take_while(|(i, l)| *i == 0 || l.kind != file_change::Kind::Hunk)
                                .map(|(_, l)| l.text.as_str())
                                .collect::<Vec<_>>()
                                .join("\n");
                            let anchor = ox_desk_core::side_chat::SideChatAnchor::hunk(
                                scope,
                                path.to_owned(),
                                excerpt,
                            );
                            button(("ask-hunk", index), "Ask in side chat").on_click(cx.listener(
                                move |app, _, w, cx| app.open_question(anchor.clone(), w, cx),
                            ))
                        });
                    let hunk_target = target.clone();
                    let hunk_key = expected_key.clone();
                    let shown = page.clone();
                    return div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .min_h(px(arcade::TOUCH_TARGET))
                        .px_1()
                        .bg(rgb(palette.nav))
                        .child(Self::patch_text_row_styled(line, spans, cx))
                        .flex_wrap()
                        .children(ask)
                        .child(
                            button(("mobile-hunk-note", index), "+ Note").on_click(cx.listener(
                                move |app, _, window, cx| {
                                    arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                                    if app.current_review_note_key(&hunk_target).as_ref()
                                        == Some(&hunk_key)
                                        && app.current_review_page(&hunk_target).as_ref()
                                            == Some(shown.as_ref())
                                    {
                                        app.bind_review_note_key(&hunk_key, window, cx);
                                        if let Some(st) = app.turn_review.as_mut() {
                                            let _ = st.select_hunk_on_page(&shown, index);
                                            cx.notify();
                                        }
                                    }
                                },
                            )),
                        )
                        .into_any_element();
                }
                if !picking {
                    return Self::patch_text_row_styled(line, spans, cx).into_any_element();
                }
                let is_selected = selected_range
                    .as_ref()
                    .is_some_and(|rows| rows.contains(&index));
                let marker = if is_selected {
                    cx.theme().primary
                } else {
                    gpui::transparent_black()
                };
                let target = target.clone();
                let row_key = expected_key.clone();
                let shown = page.clone();
                Self::patch_text_row_styled(line, spans, cx)
                    .id(("select-patch-line", index))
                    .flex()
                    .items_center()
                    .min_h(px(44.))
                    .pl_1()
                    .border_l_2()
                    .border_color(marker)
                    .on_click(cx.listener(move |app, _, window, cx| {
                        if app.current_review_note_key(&target).as_ref() == Some(&row_key)
                            && app.current_review_page(&target).as_ref() == Some(shown.as_ref())
                        {
                            app.bind_review_note_key(&row_key, window, cx);
                            if let Some(state) = app.turn_review.as_mut() {
                                state.select_row_on_page(&shown, index);
                                cx.notify();
                            }
                        }
                    }))
                    .into_any_element()
            })
            .collect();
        Self::patch_rows_block(id, rows, cx)
    }

    fn review_host_identity(&self) -> String {
        format!(
            "{}|{}",
            self.pairing.as_deref().unwrap_or_default(),
            self.origin
        )
    }

    fn ensure_review_note_field(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.review_note_field.is_none() {
            self.review_note_field = Some(projects_view::Field::new(
                "Add review note…",
                "",
                window,
                cx,
            ));
        }
    }

    fn clear_review_note_field(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.review_note_field_key = None;
        if let Some(field) = &self.review_note_field {
            field.set(String::new(), window, cx);
        }
    }

    fn stash_active_review_note(&mut self, cx: &App) {
        let Some(active_key) = self
            .turn_review
            .as_ref()
            .and_then(|st| st.active_note_key())
            .cloned()
        else {
            return;
        };
        let text = if self.review_note_field_key.as_ref() == Some(&active_key) {
            self.review_note_field
                .as_ref()
                .map(|f| f.text(cx))
                .unwrap_or_default()
        } else {
            self.review_note_drafts
                .get(&active_key)
                .map(|s| s.text.clone())
                .unwrap_or_default()
        };
        let staged = self
            .turn_review
            .as_ref()
            .map(|st| st.staged_ranges().to_vec())
            .unwrap_or_default();
        self.review_note_drafts
            .save(active_key, turn_review::SavedReviewNote { text, staged });
    }

    fn bind_review_note_key(
        &mut self,
        key: &turn_review::ReviewNoteKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.review_note_drafts.prune_superseded(key);
        if self
            .turn_review
            .as_ref()
            .and_then(|st| st.active_note_key())
            != Some(key)
        {
            self.stash_active_review_note(cx);
        }
        self.ensure_review_note_field(window, cx);
        let saved = self.review_note_drafts.get(key).cloned();
        if self.review_note_field_key.as_ref() != Some(key) {
            let initial_text = saved.as_ref().map(|s| s.text.clone()).unwrap_or_default();
            if let Some(field) = &self.review_note_field {
                field.set(initial_text, window, cx);
            }
            self.review_note_field_key = Some(key.clone());
        }
        if let Some(st) = self.turn_review.as_mut()
            && st.active_note_key() != Some(key)
        {
            if let Some(saved) = &saved {
                st.restore_saved_note(key.clone(), saved);
            } else {
                st.bind_note_key(key.clone());
            }
        }
    }

    fn restore_open_file_review_note(
        &mut self,
        path: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(target) = self
            .turn_review
            .as_ref()
            .filter(|st| st.shown(path) == Some(0))
            .zip(self.pairing.as_deref())
            .zip(self.client.as_ref())
            .map(|((st, pairing), client)| {
                st.copy_target(path, 0, pairing, client.local_pairing_id())
            })
        else {
            return;
        };
        let Some(key) = self.current_review_note_key(&target) else {
            return;
        };
        self.review_note_drafts.prune_superseded(&key);
        let Some(saved) = self.review_note_drafts.get(&key).cloned() else {
            return;
        };
        self.ensure_review_note_field(window, cx);
        if let Some(field) = &self.review_note_field {
            field.set(saved.text.clone(), window, cx);
        }
        self.review_note_field_key = Some(key.clone());
        if let Some(st) = self.turn_review.as_mut() {
            st.restore_saved_note(key, &saved);
        }
    }

    fn discard_active_review_note(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(key) = self
            .turn_review
            .as_ref()
            .and_then(|st| st.active_note_key())
            .cloned()
        {
            self.review_note_drafts.remove(&key);
        }
        if let Some(key) = self.review_note_field_key.take() {
            self.review_note_drafts.remove(&key);
        }
        if let Some(st) = self.turn_review.as_mut() {
            st.cancel_line_selection();
        }
        self.clear_review_note_field(window, cx);
    }

    fn current_review_note_key(
        &self,
        target: &turn_review::CopyTarget,
    ) -> Option<turn_review::ReviewNoteKey> {
        let state = self.turn_review.as_ref()?;
        let patches = self.current_review_patches(target)?;
        let (resolved_base, selected_worker) = if state.scope == turn_review::ReviewScope::Turn {
            (None, None)
        } else {
            let expected = state.git_diff_request()?;
            let view = self
                .store()?
                .git_diff_state()
                .filter(|st| st.thread.as_deref() == self.owner() && st.request == expected)
                .and_then(|st| st.view.as_ref())?;
            (
                view.resolved_base.as_deref(),
                view.selected_worker.as_deref(),
            )
        };
        let host_id = self.review_host_identity();
        state.note_key_for(
            &host_id,
            target.path_str(),
            &patches,
            resolved_base,
            selected_worker,
        )
    }

    fn add_mobile_review_note(
        &mut self,
        target: &turn_review::CopyTarget,
        expected_key: &turn_review::ReviewNoteKey,
        path: &str,
        scope_tag: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !target
            .binding
            .is_current(self.scope.as_ref(), self.owner(), &self.origin)
            || self.owner() != Some(expected_key.thread.as_str())
        {
            return;
        }
        let Some(current_key) = self.current_review_note_key(target) else {
            return;
        };
        if &current_key != expected_key {
            self.review_note_drafts.prune_superseded(&current_key);
            cx.notify();
            return;
        }
        let Some(ranges) = ({
            let Some(patches) = self.current_review_patches(target) else {
                return;
            };
            let mut text_patches = patches.clone();
            text_patches.retain(|patch| file_change::has_text(patch.diff.as_ref()));
            let page = patch_page(&text_patches, target.offset);
            self.turn_review
                .as_ref()
                .and_then(|st| st.validated_ranges(expected_key, &patches, &page))
        }) else {
            cx.notify();
            return;
        };
        if ranges.is_empty() {
            return;
        }
        let note_text = if self.review_note_field_key.as_ref() == Some(expected_key) {
            self.review_note_field
                .as_ref()
                .map(|f| f.text(cx))
                .unwrap_or_default()
        } else {
            self.review_note_drafts
                .get(expected_key)
                .map(|s| s.text.clone())
                .unwrap_or_default()
        };
        let owner = expected_key.thread.clone();
        let effective_tag = if self
            .turn_review
            .as_ref()
            .is_some_and(|st| st.scope == turn_review::ReviewScope::Turn)
            && note_text.trim().is_empty()
            && ranges.len() == 1
        {
            None
        } else {
            scope_tag
        };
        let Some(store) = self.store_mut() else {
            return;
        };
        if let Err(notice) = turn_review::try_stage_review_contexts(
            store.contexts_mut(Some(&owner)),
            path,
            effective_tag,
            &ranges,
            &note_text,
        ) {
            self.notice = Some(notice.into());
            cx.notify();
            return;
        }
        self.discard_active_review_note(window, cx);
        self.schedule_draft_save(window, cx);
        arcade::haptics::trigger(arcade::haptics::Haptic::Light);
        self.navigate(Screen::Conversation, window, cx);
    }

    #[allow(clippy::too_many_arguments)]
    fn review_line_controls(
        &self,
        path: &str,
        scope_tag: Option<&str>,
        state: &turn_review::State,
        note_key: &turn_review::ReviewNoteKey,
        patches: &[&FileChange],
        target: &turn_review::CopyTarget,
        page: &file_change::Page,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let palette = Palette::get(cx);
        let toggle = target.clone();
        let toggle_key = note_key.clone();
        let picking_here = state.picking_line() && state.active_note_key() == Some(note_key);
        let selected = picking_here
            .then(|| state.selected_line(page).cloned())
            .flatten();
        let combined = if picking_here {
            state
                .validated_ranges(note_key, patches, page)
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        let has_active_range = picking_here && state.has_active_range(note_key, page);
        let mut out = column().w_full().min_w_0().gap_2();
        out = out.child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_2()
                .child(
                    button(
                        "patch-line-selection",
                        if picking_here {
                            "Done selecting"
                        } else {
                            "Select lines"
                        },
                    )
                    .selected(picking_here)
                    .on_click(cx.listener(move |app, _, window, cx| {
                        if app.current_review_note_key(&toggle).as_ref() != Some(&toggle_key) {
                            return;
                        }
                        let already_picking = app.turn_review.as_ref().is_some_and(|st| {
                            st.picking_line() && st.active_note_key() == Some(&toggle_key)
                        });
                        if already_picking {
                            app.stash_active_review_note(cx);
                            if let Some(state) = app.turn_review.as_mut() {
                                state.cancel_line_selection();
                            }
                            app.clear_review_note_field(window, cx);
                        } else {
                            app.bind_review_note_key(&toggle_key, window, cx);
                            if let Some(state) = app.turn_review.as_mut()
                                && !state.picking_line()
                            {
                                state.toggle_line_selection(toggle_key.clone());
                            }
                        }
                        cx.notify();
                    })),
                )
                .when(picking_here && combined.is_empty(), |view| {
                    view.child(
                        div()
                            .text_sm()
                            .text_color(rgb(palette.muted))
                            .child("Tap patch lines or + Note on a hunk."),
                    )
                })
                .when_some(selected, |view, selected| {
                    let target = target.clone();
                    let copy_key = note_key.clone();
                    view.child(
                        button(
                            "copy-selected-patch-line",
                            if state.copied(turn_review::CopyKind::Line) {
                                "Copied"
                            } else if selected.partial {
                                "Copy fragment"
                            } else {
                                "Copy line"
                            },
                        )
                        .on_click(cx.listener(move |app, _, _, cx| {
                            let still_selected = app.current_review_note_key(&target).as_ref()
                                == Some(&copy_key)
                                && app.current_review_page(&target).is_some_and(|page| {
                                    app.turn_review
                                        .as_ref()
                                        .and_then(|state| state.selected_line(&page))
                                        == Some(&selected)
                                });
                            if still_selected {
                                app.copy_review_patch(
                                    &selected.text,
                                    turn_review::CopyKind::Line,
                                    cx,
                                );
                            }
                        })),
                    )
                }),
        );

        if picking_here {
            let summary = if combined.is_empty() {
                "Choose a start and end line in a hunk.".to_owned()
            } else if combined.len() == 1 {
                format!("{path} · {}", combined[0].1.label)
            } else {
                format!("{path} · {} ranges selected", combined.len())
            };
            let add_target = target.clone();
            let add_key = note_key.clone();
            let add_path = path.to_owned();
            let add_scope = scope_tag.map(str::to_owned);
            let stage_target = target.clone();
            let stage_key = note_key.clone();
            let mut note_card = arcade::card(palette)
                .flex_col()
                .gap_2()
                .child(arcade::eyebrow(
                    palette,
                    Tone::Accent,
                    "INLINE REVIEW NOTE",
                    cx,
                ))
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(palette.muted))
                        .child(summary),
                );
            if self.review_note_field_key.as_ref() == Some(note_key)
                && let Some(field) = &self.review_note_field
            {
                note_card = note_card.child(field.view(cx));
            }
            let contexts_full = self.store().is_some_and(|store| {
                store.contexts(Some(&note_key.thread)).len()
                    >= ox_desk_core::mentions::MAX_QUEUE_DEPTH
            });
            if contexts_full {
                note_card = note_card.child(
                    div()
                        .text_xs()
                        .text_color(rgb(palette.warning))
                        .child(turn_review::REVIEW_CONTEXT_FULL_NOTICE),
                );
            }
            note_card = note_card.child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(
                        arcade::primary_keycap(
                            button("mobile-add-review-note", "Add to composer"),
                            palette,
                        )
                        .disabled(combined.is_empty())
                        .on_click(cx.listener(
                            move |app, _, window, cx| {
                                app.add_mobile_review_note(
                                    &add_target,
                                    &add_key,
                                    &add_path,
                                    add_scope.as_deref(),
                                    window,
                                    cx,
                                );
                            },
                        )),
                    )
                    .when(has_active_range, |r| {
                        r.child(
                            button("mobile-stage-review-hunk", "+ Add another hunk").on_click(
                                cx.listener(move |app, _, _, cx| {
                                    if app.current_review_note_key(&stage_target).as_ref()
                                        == Some(&stage_key)
                                        && app.current_review_page(&stage_target).is_some()
                                        && let Some(st) = app.turn_review.as_mut()
                                        && st.stage_active_range()
                                    {
                                        arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                                        cx.notify();
                                    }
                                }),
                            ),
                        )
                    })
                    .child(
                        button("mobile-cancel-review-note", "Cancel").on_click(cx.listener(
                            |app, _, window, cx| {
                                app.discard_active_review_note(window, cx);
                                cx.notify();
                            },
                        )),
                    ),
            );
            out = out.child(note_card);
        }
        out
    }

    fn turn_review_screen(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = Palette::get(cx);
        let mut view = scroll("turn-review").track_scroll(&self.review_sheet.scroll);
        let Some(state) = self.turn_review.as_ref() else {
            return view;
        };
        if !state
            .binding
            .is_current(self.scope.as_ref(), self.owner(), &self.origin)
        {
            return view.child(arcade::banner(
                palette,
                Tone::Warning,
                "CONVERSATION CHANGED",
                "Go back and open Changes & plan in the current conversation.",
                cx,
            ));
        }
        // Pin the first substantive turn as soon as it arrives. Live updates and
        // older pages must never replace the turn someone is reading or copying.
        let thread = state.binding.thread.clone();
        if let Some(latest) = self
            .store()
            .and_then(|s| s.transcript(&thread))
            .and_then(|t| state.initial_turn(&t.reviews))
            .map(str::to_owned)
        {
            self.turn_review.as_mut().unwrap().select_turn(&latest);
        }
        let supports_git_scopes = self
            .store()
            .is_some_and(|s| s.supports_git_diff_scopes_for(Some(&thread)));
        let active_scope = if supports_git_scopes {
            self.turn_review.as_ref().unwrap().scope
        } else {
            turn_review::ReviewScope::Turn
        };
        if supports_git_scopes {
            let inspecting = self.turn_review.as_ref().unwrap().inspecting;
            let binding_for_scope = self.turn_review.as_ref().unwrap().binding.clone();
            let scope_chips =
                turn_review::ReviewScope::ALL
                    .into_iter()
                    .map(|(scope, chip_id, label)| {
                        let b = binding_for_scope.clone();
                        button(chip_id, label)
                            .selected(!inspecting && active_scope == scope)
                            .on_click(cx.listener(move |app, _, window, cx| {
                                arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                                if !b.is_current(app.scope.as_ref(), app.owner(), &app.origin) {
                                    return;
                                }
                                app.stash_active_review_note(cx);
                                let req = if let Some(st) =
                                    app.turn_review.as_mut().filter(|s| s.binding == b)
                                {
                                    st.set_scope(scope);
                                    st.git_diff_request()
                                } else {
                                    None
                                };
                                app.clear_review_note_field(window, cx);
                                if let Some(req) = req
                                    && let Some(store) = app.store_mut()
                                {
                                    let _ = store.request_git_diff(Some(b.thread.clone()), req);
                                }
                                cx.notify();
                            }))
                    });
            view = view.child(div().flex().flex_wrap().gap_2().children(scope_chips));
        }

        if let Some(notice) = self.store().and_then(Store::notice) {
            view = view.child(arcade::banner(
                palette,
                Tone::Warning,
                "HOST",
                notice.to_owned(),
                cx,
            ));
        }
        view = view.child(self.guide_actions(cx));
        if active_scope == turn_review::ReviewScope::Turn
            && let Some(store) = self.store()
        {
            use ox_desk_core::host_protocol::CheckpointOperation as Op;
            let points = store.checkpoints(&thread);
            let st = self.turn_review.as_ref().unwrap();
            let pick = |at: usize| {
                let turn = points[at].0.clone();
                cx.listener(move |app: &mut Self, _: &gpui::ClickEvent, _, cx| {
                    if let Some(st) = &mut app.turn_review {
                        arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                        st.select_checkpoint(Some(turn.clone()));
                    }
                    cx.notify();
                })
            };
            if let Some(i) = points
                .iter()
                .position(|(id, _)| Some(id) == st.checkpoint.as_ref())
            {
                let (turn, summary) = &points[i];
                let action = |op| {
                    let req = Action::Checkpoint(thread.clone(), turn.clone(), op);
                    cx.listener(move |app: &mut Self, _: &gpui::ClickEvent, w, cx| {
                        arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                        if let Some(st) = &mut app.turn_review {
                            st.restore_target = match &req {
                                Action::Checkpoint(
                                    owner,
                                    turn,
                                    Op::Restore {
                                        allow_shared: false,
                                    },
                                ) => Some((owner.clone(), turn.clone())),
                                _ => None,
                            };
                        }
                        app.action(req.clone(), w, cx);
                    })
                };
                let allow_shared = self.allow_shared_checkout_rewind;
                let safety = turn.starts_with("safety-");
                let controls = div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .when(i + 1 < points.len(), |row| {
                        row.child(button("older-checkpoint", "Older").on_click(pick(i + 1)))
                    })
                    .when(i > 0, |row| {
                        row.child(button("newer-checkpoint", "Newer").on_click(pick(i - 1)))
                    })
                    .child(button("close-checkpoint", "Hide").on_click(cx.listener(
                        |app, _, _, cx| {
                            if let Some(s) = &mut app.turn_review {
                                s.select_checkpoint(None);
                            }
                            cx.notify();
                        },
                    )));
                let inspect = button(
                    "inspect-checkpoint",
                    if safety {
                        "Inspect files"
                    } else {
                        "Inspect before turn"
                    },
                )
                .on_click(cx.listener(|app, _, _, cx| {
                    arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                    if let Some(st) = &mut app.turn_review {
                        st.set_scope(turn_review::ReviewScope::Uncommitted);
                        st.inspecting = true;
                        let owner = st.binding.thread.clone();
                        if let Some(req) = st.git_diff_request()
                            && let Some(s) = app.store_mut()
                        {
                            let _ = s.request_git_diff(Some(owner), req);
                        }
                    }
                    cx.notify();
                }));
                let warning = if allow_shared {
                    "Shared restore enabled. Other sessions can lose edits."
                } else if safety {
                    "Restore files without changing the conversation."
                } else {
                    "Continue in a new thread. Restore stops if another session shares this checkout."
                };
                let restore = if safety {
                    "Restore files"
                } else {
                    "Conversation + restore files"
                };
                let card = arcade::card(palette)
                    .gap_2()
                    .child(arcade::status_pill(
                        palette,
                        Tone::Muted,
                        format!("CHECKPOINT {} / {}", i + 1, points.len()),
                        cx,
                    ))
                    .child(div().min_w_0().truncate().child(summary.clone()))
                    .child(controls)
                    .child(inspect)
                    .when(!safety, |card| {
                        card.child(
                            button("fork-checkpoint", "Fork into worktree")
                                .on_click(action(Op::Fork)),
                        )
                    })
                    .child(arcade::banner(
                        palette,
                        Tone::Warning,
                        "REWIND",
                        warning,
                        cx,
                    ))
                    .when(!safety, |card| {
                        card.child(
                            button("rewind-chat", "Conversation only")
                                .on_click(action(Op::Conversation)),
                        )
                    })
                    .child(
                        button("rewind-files", restore)
                            .danger()
                            .on_click(action(Op::Restore { allow_shared })),
                    );
                view = view.child(card);
                if !allow_shared
                    && st.restore_target.as_ref() == Some(&(thread.clone(), turn.clone()))
                    && store.shared_restore_refused()
                {
                    view = view.child(
                        button("confirm-shared-restore", "Restore shared files once")
                            .danger()
                            .on_click(action(Op::Restore { allow_shared: true })),
                    );
                }
            } else if !points.is_empty() {
                let at = points
                    .iter()
                    .position(|(t, _)| Some(t) == st.binding.turn.as_ref())
                    .unwrap_or(0);
                view = view.child(button("open-checkpoint", "Checkpoint").on_click(pick(at)));
            }
        }
        if active_scope != turn_review::ReviewScope::Turn {
            return self.render_mobile_git_review_scope(view, palette, &thread, active_scope, cx);
        }

        let state = self.turn_review.as_ref().unwrap();
        let Some(transcript) = self.store().and_then(|s| s.transcript(&thread)) else {
            return view.child(arcade::banner(
                palette,
                Tone::Muted,
                "LOADING",
                "Waiting for conversation history…",
                cx,
            ));
        };
        let turn = state.binding.turn.as_deref();
        let neighbors = turn.and_then(|turn| turn_review::neighbors(&transcript.reviews, turn));
        view = view.child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_2()
                .child(arcade::status_pill(
                    palette,
                    Tone::Muted,
                    "HARNESS DIFF",
                    cx,
                ))
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(palette.muted))
                        .child("Reported by agent runtime per turn"),
                ),
        );
        if let Some(error) = transcript.error() {
            view = view.child(arcade::banner(
                palette,
                Tone::Warning,
                "HISTORY",
                error.to_owned(),
                cx,
            ));
        }
        if let Some(nav) = neighbors.as_ref() {
            view = view.child(arcade::section_rule(
                palette,
                format!("TURN {}", nav.ordinal),
                cx,
            ));
        }
        let mut controls = div().flex().flex_wrap().gap_2();
        let latest = if neighbors.is_none() && turn.is_some() {
            transcript
                .reviews
                .content_turns()
                .next()
                .map(|(_, id, _)| id)
        } else {
            None
        };
        for (id, label, dest) in [
            ("review-latest", "Latest review", latest),
            (
                "review-older",
                "Older review",
                neighbors.as_ref().and_then(|n| n.older),
            ),
            (
                "review-newer",
                "Newer review",
                neighbors.as_ref().and_then(|n| n.newer),
            ),
        ] {
            if let Some(dest) = dest {
                let dest = dest.to_owned();
                let binding = state.binding.clone();
                let entry = button(id, label).on_click(cx.listener(move |app, _, window, cx| {
                    if binding.is_current(app.scope.as_ref(), app.owner(), &app.origin) {
                        app.stash_active_review_note(cx);
                        if let Some(state) =
                            app.turn_review.as_mut().filter(|s| s.binding == binding)
                        {
                            state.select_turn(&dest);
                        }
                        app.clear_review_note_field(window, cx);
                        cx.notify();
                    }
                }));
                #[cfg(all(target_os = "ios", target_abi = "sim"))]
                let entry = scroll_test::find::review_control(id, entry);
                controls = controls.child(entry);
            }
        }
        if transcript.has_older() && neighbors.as_ref().is_none_or(|n| n.older.is_none()) {
            let binding = state.binding.clone();
            controls = controls.child(
                button(
                    "review-load-older",
                    if transcript.is_loading() {
                        "Loading history…"
                    } else {
                        "Load older turns"
                    },
                )
                .disabled(transcript.is_loading())
                .on_click(cx.listener(move |app, _, window, cx| {
                    if binding.is_current(app.scope.as_ref(), app.owner(), &app.origin) {
                        app.action(Action::LoadOlder(binding.thread.clone()), window, cx);
                    }
                })),
            );
        }
        view = view.child(controls);
        let Some(review) = turn
            .and_then(|id| transcript.reviews.get(id))
            .filter(|r| r.has_content())
        else {
            if transcript.error().is_some() {
                return view;
            }
            let message = if transcript.is_loading() || !transcript.is_ready() {
                "Loading conversation history…"
            } else if turn.is_some() {
                "This turn has no reported changes or plan yet."
            } else if transcript.has_older() {
                "No changes or plans in the loaded turns."
            } else {
                "This conversation has no reported changes or plans."
            };
            return view.child(arcade::banner(
                palette,
                Tone::Muted,
                "CHANGES & PLAN",
                message,
                cx,
            ));
        };
        let link_app = cx.weak_entity();
        let link_cwd = self
            .store()
            .and_then(|store| store.catalog_row(&thread))
            .map(|row| row.cwd.clone())
            .or_else(|| self.scope.as_ref().map(|scope| scope.project.clone()))
            .unwrap_or_default();
        let plan_markdown = |part: &str, turn: Option<&str>, text: &str| {
            let app = link_app.clone();
            let cwd = link_cwd.clone();
            TextView::markdown(
                SharedString::from(format!(
                    "review-{part}-{thread}-{}",
                    turn.unwrap_or_default()
                )),
                text.to_owned(),
            )
            .w_full()
            .min_w_0()
            .on_link_click(move |url, event, window, cx| {
                if !link_activated(event) {
                    return;
                }
                let _ = app.update(cx, |app, cx| {
                    app.activate_markdown_link(url.as_ref(), &cwd, window, cx);
                });
            })
        };
        if review.has_plan() {
            view = view.child(arcade::section_rule(palette, "PLAN", cx));
            let mut plan = arcade::card(palette)
                .flex_col()
                .gap_2()
                .text_color(rgb(palette.fg));
            if let Some(text) = review.explanation.as_ref().filter(|s| !s.trim().is_empty()) {
                plan = plan.child(plan_markdown("explanation", turn, text));
            }
            for step in review
                .steps
                .iter()
                .filter(|step| !step.text.trim().is_empty())
            {
                let (label, tone) = match step.status.as_str() {
                    "completed" => ("Done", Tone::Success),
                    "inProgress" | "in_progress" => ("In progress", Tone::Accent),
                    "pending" => ("Pending", Tone::Muted),
                    status => (status, Tone::Muted),
                };
                plan = plan.child(
                    div()
                        .flex()
                        .flex_col()
                        .items_start()
                        .gap_1()
                        .when(!label.is_empty(), |row| {
                            row.child(arcade::status_pill(palette, tone, label.to_owned(), cx))
                        })
                        .child(step.text.clone()),
                );
            }
            if !review.plan_text.trim().is_empty() {
                plan = plan.child(plan_markdown("plan", turn, &review.plan_text));
            }
            view = view.child(plan);
        }
        let files = review.file_groups();
        if !files.is_empty() {
            view = view.child(arcade::section_rule(
                palette,
                format!("CHANGED FILES · {}", files.len()),
                cx,
            ));
        }

        for (index, (path, patches)) in files.into_iter().enumerate() {
            let label = if path.is_empty() {
                "Unnamed file"
            } else {
                path
            };
            let (added, removed) =
                ox_desk_core::transcript::item::changes_diff_stats(patches.iter().copied());
            let shown = state.shown(path);
            if !patches
                .iter()
                .any(|patch| file_change::has_text(patch.diff.as_ref()))
            {
                view = view.child(
                    arcade::card(palette)
                        .gap(px(4.))
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .font_family(cx.theme().mono_font_family.clone())
                                .text_xs()
                                .text_color(rgb(palette.fg))
                                .child(label.to_owned()),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(rgb(palette.muted))
                                .child("No patch text in this transcript."),
                        ),
                );
                continue;
            }

            let open = shown.is_some();
            let toggle_path = path.to_owned();
            let binding = state.binding.clone();
            let row_id = SharedString::from(format!("review-file-{index}"));
            let file = arcade::tappable_card(row_id.clone(), palette, open)
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .min_w_0()
                        .child(arcade::disclosure(palette.muted, open))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .font_family(cx.theme().mono_font_family.clone())
                                .text_xs()
                                .text_color(rgb(palette.fg))
                                .child(label.to_owned()),
                        )
                        .when(added > 0 || removed > 0, |row| {
                            row.child(
                                div()
                                    .flex_shrink_0()
                                    .gap(px(3.))
                                    .flex()
                                    .font_family(cx.theme().mono_font_family.clone())
                                    .text_xs()
                                    .child(
                                        div()
                                            .text_color(rgb(palette.success))
                                            .child(format!("+{added}")),
                                    )
                                    .child(
                                        div()
                                            .text_color(rgb(palette.error))
                                            .child(format!("−{removed}")),
                                    ),
                            )
                        }),
                )
                .on_click(cx.listener(move |app, _, window, cx| {
                    arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                    if binding.is_current(app.scope.as_ref(), app.owner(), &app.origin) {
                        app.stash_active_review_note(cx);
                        if let Some(state) =
                            app.turn_review.as_mut().filter(|s| s.binding == binding)
                        {
                            state.toggle(&toggle_path);
                        }
                        app.clear_review_note_field(window, cx);
                        app.restore_open_file_review_note(&toggle_path, window, cx);
                    }
                    cx.notify();
                }));
            #[cfg(all(target_os = "ios", target_abi = "sim"))]
            let file = scroll_test::find::review_control(&row_id, file);
            view = view.child(file);

            let Some(offset) = shown else {
                continue;
            };
            let all_patches = patches;
            let whole_patch =
                turn_review::whole_file_patch(&all_patches, turn_review::FILE_COPY_LIMIT);
            let patches: Vec<&FileChange> = all_patches
                .iter()
                .copied()
                .filter(|patch| file_change::has_text(patch.diff.as_ref()))
                .collect();
            let host_id = self.review_host_identity();
            let note_key = state.note_key_for(&host_id, path, &all_patches, None, None);
            let page = patch_page(&patches, offset);
            let more = page.more;
            let copy_target =
                self.pairing
                    .as_deref()
                    .zip(self.client.as_ref())
                    .map(|(pairing, client)| {
                        state.copy_target(path, offset, pairing, client.local_pairing_id())
                    });
            let add = copy_target.clone().map(|target| {
                let path = path.to_owned();
                button(
                    SharedString::from(format!("review-add-{index}-{offset}")),
                    "Add to composer",
                )
                .min_h(px(arcade::TOUCH_TARGET))
                .on_click(cx.listener(move |app, _, w, cx| {
                    if let Some(page) = app.current_review_page(&target)
                        && let Some(state) = app.turn_review.as_ref()
                        && let Some(context) = state.context(&path, offset, &page)
                    {
                        app.add_context(context, cx);
                        app.navigate(Screen::Conversation, w, cx);
                    }
                }))
            });
            let copy = page.plain().zip(copy_target.clone()).map(|(text, target)| {
                button(
                    SharedString::from(format!("review-copy-{index}-{offset}")),
                    if state.copied(turn_review::CopyKind::Page) {
                        "Copied"
                    } else {
                        "Copy page"
                    },
                )
                .accessibility_label(if state.copied(turn_review::CopyKind::Page) {
                    format!("Page copied for {label}. Copy again")
                } else {
                    format!("Copy visible patch page for {label}")
                })
                .on_click(cx.listener(move |app, _, _, cx| {
                    let current = app
                        .current_review_page(&target)
                        .and_then(|page| page.plain());
                    if current.as_deref() == Some(text.as_str()) {
                        app.copy_review_patch(&text, turn_review::CopyKind::Page, cx);
                    }
                }))
            });
            let file_copy = whole_patch
                .filter(|text| turn_review::file_spans_pages(text, &page, offset))
                .cloned()
                .zip(copy_target.clone())
                .map(|(text, target)| {
                    button(
                        SharedString::from(format!("review-copy-file-{index}")),
                        if state.copied(turn_review::CopyKind::File) {
                            "File patch copied"
                        } else {
                            "Copy file patch"
                        },
                    )
                    .accessibility_label(if state.copied(turn_review::CopyKind::File) {
                        format!("File patch copied for {label}. Copy again")
                    } else {
                        format!("Copy full patch for {label}")
                    })
                    .on_click(cx.listener(move |app, _, _, cx| {
                        if app.current_review_patches(&target).is_some_and(|patches| {
                            turn_review::whole_file_patch(&patches, turn_review::FILE_COPY_LIMIT)
                                .is_some_and(|current| current == &text)
                        }) {
                            app.copy_review_patch(&text, turn_review::CopyKind::File, cx);
                        }
                    }))
                });
            let controls = div()
                .flex()
                .flex_wrap()
                .gap_2()
                .items_center()
                .child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(format!("Page {}", offset / file_change::PAGE_LINES + 1)),
                )
                .children(add)
                .children(copy)
                .children(file_copy)
                .children(
                    [
                        (
                            "Earlier lines",
                            (offset > 0).then_some(offset.saturating_sub(file_change::PAGE_LINES)),
                        ),
                        (
                            "More lines",
                            more.then_some(offset.saturating_add(file_change::PAGE_LINES)),
                        ),
                    ]
                    .into_iter()
                    .filter_map(|(label, next)| next.map(|next| (label, next)))
                    .map(|(label, next)| {
                        let key = path.to_owned();
                        button(
                            SharedString::from(format!("review-page-{index}-{next}")),
                            label,
                        )
                        .on_click(cx.listener(move |app, _, _, cx| {
                            if let Some(state) = app.turn_review.as_mut() {
                                state.set_offset(&key, next);
                            }
                            cx.notify();
                        }))
                    }),
                );
            let scroll_id = SharedString::from(format!("review-patch-scroll-{index}-{offset}"));
            let turn_tag = neighbors.as_ref().map(|n| format!("Turn {}", n.ordinal));
            let block =
                column()
                    .flex_shrink_0()
                    .child(controls)
                    .children(copy_target.as_ref().zip(note_key.as_ref()).map(
                        |(target, note_key)| {
                            self.review_line_controls(
                                path,
                                turn_tag.as_deref(),
                                state,
                                note_key,
                                &all_patches,
                                target,
                                &page,
                                cx,
                            )
                        },
                    ))
                    .when(state.copy_failed(), |block| {
                        block.child(arcade::banner_dismiss(
                            palette,
                            Tone::Warning,
                            "COPY FAILED",
                            "Could not copy the patch. Try again.",
                            "dismiss-review-copy-failed",
                            cx.listener(|app, _, _, cx| {
                                if let Some(review) = app.turn_review.as_mut() {
                                    review.clear_copy_feedback();
                                }
                                cx.notify();
                            }),
                            cx,
                        ))
                    })
                    .child(self.review_patch_block(
                        path,
                        scroll_id,
                        page,
                        state,
                        note_key.as_ref(),
                        copy_target.as_ref(),
                        cx,
                    ));
            view = view.child(
                block.id("review-open-patch").anchor_scroll(
                    self.review_sheet
                        .jump
                        .as_ref()
                        .filter(|(p, _)| p == path)
                        .map(|(_, a)| a.clone()),
                ),
            );
        }
        view
    }

    fn render_mobile_git_review_scope(
        &mut self,
        mut view: gpui::Stateful<gpui::Div>,
        palette: Palette,
        thread: &str,
        active_scope: turn_review::ReviewScope,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let Some(expected_req) = self
            .turn_review
            .as_ref()
            .and_then(|st| st.git_diff_request())
        else {
            return view;
        };
        let needs_load = self
            .store()
            .and_then(|s| s.git_diff_state())
            .filter(|st| st.thread.as_deref() == Some(thread) && st.request == expected_req)
            .is_none();
        if needs_load && let Some(store) = self.store_mut() {
            let _ = store.request_git_diff(Some(thread.to_owned()), expected_req.clone());
        }

        let host_id = self.review_host_identity();
        let pairing_and_cred = self
            .pairing
            .as_deref()
            .zip(self.client.as_ref())
            .map(|(pairing, client)| (pairing.to_owned(), client.local_pairing_id().to_owned()));
        let state = self.turn_review.as_ref().unwrap();
        let git_state = self
            .store()
            .and_then(|s| s.git_diff_state())
            .filter(|st| st.thread.as_deref() == Some(thread) && st.request == expected_req);
        let loading = git_state.is_none_or(|st| st.loading);
        let source_label = git_state
            .and_then(|st| st.view.as_ref())
            .map(|v| v.source_label.as_str())
            .filter(|s| !s.is_empty())
            .unwrap_or(match active_scope {
                turn_review::ReviewScope::Uncommitted if state.inspecting => {
                    "Checkpoint · working tree"
                }
                turn_review::ReviewScope::Uncommitted => "Host Git · working tree vs HEAD",
                turn_review::ReviewScope::Branch => "Host Git · three-dot merge-base diff",
                turn_review::ReviewScope::Workers => "Host Git · linked worker results",
                turn_review::ReviewScope::Turn => "",
            })
            .to_owned();

        let refresh_thread = thread.to_owned();
        let refresh_req = expected_req.clone();
        view = view.child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap_2()
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap_2()
                        .child(arcade::status_pill(
                            palette,
                            Tone::Accent,
                            if state.inspecting {
                                "CHECKPOINT"
                            } else {
                                "HOST GIT"
                            },
                            cx,
                        ))
                        .child(
                            div()
                                .text_xs()
                                .text_color(rgb(palette.muted))
                                .child(source_label),
                        ),
                )
                .child(
                    button(
                        "mobile-refresh-git-diff",
                        if loading { "Refreshing…" } else { "Refresh" },
                    )
                    .disabled(loading)
                    .on_click(cx.listener(move |app, _, _, cx| {
                        app.stash_active_review_note(cx);
                        if let Some(store) = app.store_mut() {
                            let _ = store.request_git_diff(
                                Some(refresh_thread.clone()),
                                refresh_req.clone(),
                            );
                        }
                        cx.notify();
                    })),
                ),
        );

        let Some(git_state) = git_state else {
            return view.child(arcade::banner(
                palette,
                Tone::Muted,
                "HOST GIT",
                "Reading Git diff from host…",
                cx,
            ));
        };
        let Some(diff_view) = git_state.view.as_ref() else {
            return view.child(arcade::banner(
                palette,
                Tone::Muted,
                "HOST GIT",
                "Reading Git diff from host…",
                cx,
            ));
        };
        let changes_ref = &git_state.changes;

        if active_scope == turn_review::ReviewScope::Branch && !diff_view.base_candidates.is_empty()
        {
            let active_base = state
                .branch_base
                .as_deref()
                .or(diff_view.resolved_base.as_deref());
            let t_id = thread.to_owned();
            let chips = diff_view
                .base_candidates
                .iter()
                .enumerate()
                .map(|(idx, candidate)| {
                    let selected = active_base == Some(candidate.as_str());
                    let next_base = candidate.clone();
                    let thread_copy = t_id.clone();
                    button(("mobile-branch-base", idx), candidate.clone())
                        .selected(selected)
                        .disabled(loading)
                        .on_click(cx.listener(move |app, _, window, cx| {
                            arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                            app.stash_active_review_note(cx);
                            if let Some(st) = app.turn_review.as_mut() {
                                st.branch_base = Some(next_base.clone());
                                st.cancel_line_selection();
                            }
                            app.clear_review_note_field(window, cx);
                            if let Some(store) = app.store_mut() {
                                let _ = store.request_git_diff(
                                    Some(thread_copy.clone()),
                                    ox_desk_core::host_protocol::GitDiffScope::Branch {
                                        base: Some(next_base.clone()),
                                    },
                                );
                            }
                            cx.notify();
                        }))
                });
            view = view
                .child(arcade::section_rule(palette, "BASE BRANCH", cx))
                .child(div().flex().flex_wrap().gap_2().children(chips));
        }

        if active_scope == turn_review::ReviewScope::Workers && !diff_view.workers.is_empty() {
            let active_worker = state
                .worker_job
                .as_deref()
                .or(diff_view.selected_worker.as_deref());
            let t_id = thread.to_owned();
            let cards = diff_view.workers.iter().enumerate().map(|(idx, w)| {
                let selected = active_worker == Some(w.job_id.as_str());
                let job_id = w.job_id.clone();
                let thread_copy = t_id.clone();
                arcade::tappable_card(("mobile-worker-diff", idx), palette, selected)
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .min_w_0()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_sm()
                                    .text_color(rgb(palette.fg))
                                    .child(w.label.clone()),
                            )
                            .when(!w.status.is_empty(), |r| {
                                r.child(arcade::status_pill(
                                    palette,
                                    Tone::Muted,
                                    w.status.to_ascii_uppercase(),
                                    cx,
                                ))
                            }),
                    )
                    .on_click(cx.listener(move |app, _, window, cx| {
                        arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                        app.stash_active_review_note(cx);
                        if let Some(st) = app.turn_review.as_mut() {
                            st.worker_job = Some(job_id.clone());
                            st.cancel_line_selection();
                        }
                        app.clear_review_note_field(window, cx);
                        if let Some(store) = app.store_mut() {
                            let _ = store.request_git_diff(
                                Some(thread_copy.clone()),
                                ox_desk_core::host_protocol::GitDiffScope::WorkerResult {
                                    job_id: Some(job_id.clone()),
                                },
                            );
                        }
                        cx.notify();
                    }))
            });
            view = view
                .child(arcade::section_rule(palette, "LINKED WORKERS", cx))
                .children(cards);
        }

        if let Some(error) = &diff_view.error {
            return view.child(arcade::banner(
                palette,
                Tone::Warning,
                "GIT DIFF",
                error.clone(),
                cx,
            ));
        }

        if let Some(note) = &diff_view.note {
            view = view.child(arcade::banner(
                palette,
                Tone::Muted,
                "HOST GIT",
                note.clone(),
                cx,
            ));
        }

        if diff_view.truncated || diff_view.omitted_files > 0 {
            let truncation_msg = if diff_view.omitted_files > 0 {
                format!(
                    "Showing bounded diff preview ({} additional {} omitted to keep scrolling fast).",
                    diff_view.omitted_files,
                    if diff_view.omitted_files == 1 {
                        "file"
                    } else {
                        "files"
                    }
                )
            } else {
                "Large diff output was bounded cleanly — open individual files in conversation preview for full contents.".to_owned()
            };
            view = view.child(arcade::banner(
                palette,
                Tone::Muted,
                "BOUNDED DIFF",
                truncation_msg,
                cx,
            ));
        }

        if diff_view.files.is_empty() {
            if diff_view.note.is_none() {
                let empty_msg = match active_scope {
                    turn_review::ReviewScope::Uncommitted if state.inspecting => {
                        "No changes since this checkpoint."
                    }
                    turn_review::ReviewScope::Uncommitted => "Working tree is clean against HEAD.",
                    turn_review::ReviewScope::Branch => {
                        "No committed differences between HEAD and the base branch."
                    }
                    turn_review::ReviewScope::Workers => "No Git changes recorded for this worker.",
                    turn_review::ReviewScope::Turn => "",
                };
                view = view.child(arcade::banner(
                    palette,
                    Tone::Muted,
                    "NO CHANGES",
                    empty_msg,
                    cx,
                ));
            }
            return view;
        }

        let scope_tag = match active_scope {
            turn_review::ReviewScope::Uncommitted if state.inspecting => "Checkpoint".to_owned(),
            turn_review::ReviewScope::Uncommitted => "Uncommitted".to_owned(),
            turn_review::ReviewScope::Branch => format!(
                "Branch {}...{}",
                diff_view.resolved_base.as_deref().unwrap_or("base"),
                diff_view.head_label.as_deref().unwrap_or("HEAD")
            ),
            turn_review::ReviewScope::Workers => format!(
                "Worker #{}",
                diff_view.selected_worker.as_deref().unwrap_or("?")
            ),
            turn_review::ReviewScope::Turn => String::new(),
        };

        view = view.child(arcade::section_rule(
            palette,
            format!("CHANGED FILES · {}", diff_view.files.len()),
            cx,
        ));

        for (index, (meta, change)) in diff_view.files.iter().zip(changes_ref.iter()).enumerate() {
            let path = meta.path.as_str();
            let label = if path.is_empty() {
                "Unnamed file"
            } else {
                path
            };
            let shown = state.shown(path);
            let has_text = file_change::has_text(&meta.diff);

            if !has_text {
                view = view.child(
                    arcade::card(palette)
                        .gap(px(4.))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap_2()
                                .min_w_0()
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .font_family(cx.theme().mono_font_family.clone())
                                        .text_xs()
                                        .text_color(rgb(palette.fg))
                                        .child(label.to_owned()),
                                )
                                .when(!meta.status.is_empty(), |r| {
                                    r.child(arcade::status_pill(
                                        palette,
                                        Tone::Muted,
                                        meta.status.to_ascii_uppercase(),
                                        cx,
                                    ))
                                }),
                        )
                        .child(
                            div().text_xs().text_color(rgb(palette.muted)).child(
                                meta.summary
                                    .clone()
                                    .unwrap_or_else(|| "No patch text for this file.".into()),
                            ),
                        ),
                );
                continue;
            }

            let open = shown.is_some();
            let toggle_path = path.to_owned();
            let binding = state.binding.clone();
            let row_id = SharedString::from(format!("git-review-file-{index}"));
            let file_card = arcade::tappable_card(row_id, palette, open)
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .min_w_0()
                        .child(arcade::disclosure(palette.muted, open))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .font_family(cx.theme().mono_font_family.clone())
                                .text_xs()
                                .text_color(rgb(palette.fg))
                                .child(label.to_owned()),
                        )
                        .when(!meta.status.is_empty() && meta.status != "modified", |r| {
                            r.child(arcade::status_pill(
                                palette,
                                Tone::Muted,
                                meta.status.to_ascii_uppercase(),
                                cx,
                            ))
                        })
                        .when(meta.additions > 0 || meta.deletions > 0, |row| {
                            row.child(
                                div()
                                    .flex_shrink_0()
                                    .gap(px(3.))
                                    .flex()
                                    .font_family(cx.theme().mono_font_family.clone())
                                    .text_xs()
                                    .child(
                                        div()
                                            .text_color(rgb(palette.success))
                                            .child(format!("+{}", meta.additions)),
                                    )
                                    .child(
                                        div()
                                            .text_color(rgb(palette.error))
                                            .child(format!("-{}", meta.deletions)),
                                    ),
                            )
                        }),
                )
                .on_click(cx.listener(move |app, _, window, cx| {
                    arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                    if binding.is_current(app.scope.as_ref(), app.owner(), &app.origin) {
                        app.stash_active_review_note(cx);
                        if let Some(st) = app.turn_review.as_mut().filter(|s| s.binding == binding)
                        {
                            st.toggle(&toggle_path);
                        }
                        app.clear_review_note_field(window, cx);
                        app.restore_open_file_review_note(&toggle_path, window, cx);
                    }
                    cx.notify();
                }));
            view = view.child(file_card);

            let Some(offset) = shown else {
                continue;
            };
            let patches = [change];
            let note_key = state.note_key_for(
                &host_id,
                path,
                &patches,
                diff_view.resolved_base.as_deref(),
                diff_view.selected_worker.as_deref(),
            );
            let page = patch_page(&patches, offset);
            let more = page.more;
            let copy_target = pairing_and_cred
                .as_ref()
                .map(|(pairing, cred)| state.copy_target(path, offset, pairing, cred));
            let add = copy_target.clone().map(|target| {
                let path = path.to_owned();
                let tag = scope_tag.clone();
                button(
                    SharedString::from(format!("git-review-add-{index}-{offset}")),
                    "Add to composer",
                )
                .min_h(px(arcade::TOUCH_TARGET))
                .on_click(cx.listener(move |app, _, w, cx| {
                    if let Some(page) = app.current_review_page(&target)
                        && let Some(state) = app.turn_review.as_ref()
                        && let Some(mut context) = state.context(&path, offset, &page)
                    {
                        if let Some(note_slot) = context.note_mut() {
                            *note_slot = Some(match note_slot.take() {
                                Some(existing) => format!("[{tag}] {existing}"),
                                None => format!("[{tag}]"),
                            });
                        }
                        app.add_context(context, cx);
                        app.navigate(Screen::Conversation, w, cx);
                    }
                }))
            });
            let copy = page.plain().zip(copy_target.clone()).map(|(text, target)| {
                button(
                    SharedString::from(format!("git-review-copy-{index}-{offset}")),
                    if state.copied(turn_review::CopyKind::Page) {
                        "Copied"
                    } else {
                        "Copy page"
                    },
                )
                .on_click(cx.listener(move |app, _, _, cx| {
                    let current = app.current_review_page(&target).and_then(|p| p.plain());
                    if current.as_deref() == Some(text.as_str()) {
                        app.copy_review_patch(&text, turn_review::CopyKind::Page, cx);
                    }
                }))
            });
            let controls = div()
                .flex()
                .flex_wrap()
                .gap_2()
                .items_center()
                .child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(format!("Page {}", offset / file_change::PAGE_LINES + 1)),
                )
                .children(add)
                .children(copy)
                .children(
                    [
                        (
                            "Earlier lines",
                            (offset > 0).then_some(offset.saturating_sub(file_change::PAGE_LINES)),
                        ),
                        (
                            "More lines",
                            more.then_some(offset.saturating_add(file_change::PAGE_LINES)),
                        ),
                    ]
                    .into_iter()
                    .filter_map(|(lbl, next)| next.map(|next| (lbl, next)))
                    .map(|(lbl, next)| {
                        let key = path.to_owned();
                        button(
                            SharedString::from(format!("git-review-page-{index}-{next}")),
                            lbl,
                        )
                        .on_click(cx.listener(move |app, _, _, cx| {
                            if let Some(st) = app.turn_review.as_mut() {
                                st.set_offset(&key, next);
                            }
                            cx.notify();
                        }))
                    }),
                );
            let scroll_id = SharedString::from(format!("git-review-patch-scroll-{index}-{offset}"));
            let block =
                column()
                    .flex_shrink_0()
                    .when_some(meta.summary.as_ref(), |b, sum| {
                        b.child(
                            div()
                                .text_xs()
                                .text_color(rgb(palette.muted))
                                .child(sum.clone()),
                        )
                    })
                    .child(controls)
                    .children(copy_target.as_ref().zip(note_key.as_ref()).map(
                        |(target, note_key)| {
                            self.review_line_controls(
                                path,
                                Some(&scope_tag),
                                state,
                                note_key,
                                &patches,
                                target,
                                &page,
                                cx,
                            )
                        },
                    ))
                    .child(self.review_patch_block(
                        path,
                        scroll_id,
                        page,
                        state,
                        note_key.as_ref(),
                        copy_target.as_ref(),
                        cx,
                    ));
            view = view.child(
                block.id("review-open-patch").anchor_scroll(
                    self.review_sheet
                        .jump
                        .as_ref()
                        .filter(|(p, _)| p == path)
                        .map(|(_, a)| a.clone()),
                ),
            );
        }
        view
    }

    fn copy_review_patch(
        &mut self,
        text: &str,
        kind: turn_review::CopyKind,
        cx: &mut Context<Self>,
    ) {
        let Some(state) = self.turn_review.as_mut() else {
            return;
        };
        let succeeded = turn_review::write_clipboard(text);
        if succeeded {
            arcade::haptics::trigger(arcade::haptics::Haptic::Light);
        }
        let stamp = state.record_copy(kind, succeeded);
        cx.notify();
        cx.spawn(async move |view, cx| {
            cx.background_executor()
                .timer(code_copy::FEEDBACK_FOR)
                .await;
            let _ = view.update(cx, |app, cx| {
                if let Some(review) = app.turn_review.as_mut() {
                    review.expire_copy(stamp);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn current_review_patches(&self, target: &turn_review::CopyTarget) -> Option<Vec<&FileChange>> {
        let state = self.turn_review.as_ref()?;
        let client = self.client.as_ref()?;
        if self.screen != Screen::TurnReview
            || !target
                .binding
                .is_current(self.scope.as_ref(), self.owner(), &self.origin)
        {
            return None;
        }
        if state.scope != turn_review::ReviewScope::Turn {
            let expected = state.git_diff_request()?;
            let git_state = self
                .store()?
                .git_diff_state()
                .filter(|st| st.thread.as_deref() == self.owner() && st.request == expected)?;
            if !state.matches_page(&target.binding, target.path_str(), target.offset) {
                return None;
            }
            let fc = git_state
                .changes
                .iter()
                .find(|fc| fc.path == target.path_str())?;
            return Some(vec![fc]);
        }
        let transcript = self.store()?.transcript(self.owner()?)?;
        target.patches(
            state,
            self.pairing.as_deref()?,
            client.local_pairing_id(),
            &transcript.reviews,
        )
    }

    fn current_review_page(&self, target: &turn_review::CopyTarget) -> Option<file_change::Page> {
        let mut patches = self.current_review_patches(target)?;
        patches.retain(|patch| file_change::has_text(patch.diff.as_ref()));
        Some(patch_page(&patches, target.offset))
    }

    #[allow(clippy::too_many_arguments)]
    fn conversation_markdown(
        &self,
        key: &ItemKey,
        revision: u64,
        text: &str,
        app: WeakEntity<Self>,
        cwd: PathBuf,
        layout: MarkdownLayout,
        cx: &mut App,
    ) -> TextView {
        self.conversation_markdown_with(
            key,
            revision,
            || std::borrow::Cow::Borrowed(text),
            app,
            cwd,
            layout,
            cx,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn conversation_markdown_with<'a>(
        &self,
        key: &ItemKey,
        revision: u64,
        text: impl FnOnce() -> std::borrow::Cow<'a, str>,
        app: WeakEntity<Self>,
        cwd: PathBuf,
        layout: MarkdownLayout,
        cx: &mut App,
    ) -> TextView {
        let style = StyleKey {
            dark: cx.theme().is_dark(),
            font_bits: f32::from(cx.theme().font_size).to_bits(),
        };
        let existing = self.markdown_cache.borrow_mut().take(style, key);
        let (mut cached, scrollable) = match existing {
            Some(cached) if cached.revision == revision => {
                let scrollable = cached.scrollable;
                (cached, scrollable)
            }
            existing => {
                let text = text();
                let scrollable = MarkdownCache::<Entity<TextViewState>>::should_scroll(text.len());
                let cached = match existing {
                    Some(mut cached) => {
                        cached
                            .state
                            .update(cx, |state, cx| state.set_text(text.as_ref(), cx));
                        cached.revision = revision;
                        cached
                    }
                    None => CachedMarkdown {
                        key: key.clone(),
                        revision,
                        scrollable: false,
                        state: cx.new(|cx| TextViewState::markdown(text.as_ref(), cx)),
                    },
                };
                (cached, scrollable)
            }
        };
        if scrollable && !cached.scrollable && layout.following_tail {
            cached
                .state
                .read(cx)
                .list_state()
                .set_follow_mode(gpui::FollowMode::Tail);
            cached.state.read(cx).list_state().scroll_to_end();
        }
        cached.scrollable = scrollable;
        let doc_height = layout.doc_height;
        let card = StyleRefinement::default()
            .pt(px(code_copy::CODE_BLOCK_TOP_PAD))
            .pb(px(14.))
            .px(px(14.))
            .rounded(px(arcade::CARD_RADIUS))
            .min_w_0();
        let origin = self.origin.clone();
        let owner = self.owner().unwrap_or_default().to_owned();
        let turn = key.turn.clone();
        let item = key.item.clone();
        let terminal_app = app.clone();
        let terminal_cwd = cwd.clone();
        let view = TextView::new(&cached.state)
            .w_full()
            .min_w_0()
            .whitespace_normal()
            .when(scrollable, |view| view.scrollable(true).h(doc_height))
            .style(TextViewStyle::default().code_block(card))
            .on_link_click(move |url, event, window, cx| {
                if !link_activated(event) {
                    return;
                }
                let _ = app.update(cx, |app, cx| {
                    app.activate_markdown_link(url.as_ref(), &cwd, window, cx);
                });
            })
            .code_block_actions(move |block, _, cx| {
                let code = block.code();
                let has_code = !code.is_empty();
                let lang = block.lang().filter(|lang| !lang.trim().is_empty());
                let shell = has_code
                    && matches!(
                        lang.as_deref().map(str::trim),
                        Some("sh" | "shell" | "bash" | "zsh" | "fish")
                    );
                let span = block.span.map(|span| (span.start, span.end));
                let copy_key = code_copy::scoped_key(&origin, &owner, &turn, &item, span, &code);
                let palette = Palette::get(cx);
                let mono = cx.theme().mono_font_family.clone();
                div()
                    .flex()
                    .items_start()
                    .gap(px(6.))
                    .when_some(lang, |bar, lang| {
                        bar.child(
                            div()
                                .pt(px(code_copy::ACTIONS_INSET))
                                .min_h(px(code_copy::PILL_HEIGHT + code_copy::ACTIONS_INSET))
                                .flex()
                                .items_center()
                                .px(px(4.))
                                .font_family(mono)
                                .text_xs()
                                .text_color(rgb(palette.muted))
                                .child(lang),
                        )
                    })
                    .when(shell, |bar| {
                        let app = terminal_app.clone();
                        let directory = terminal_cwd.clone();
                        let script = code.clone();
                        bar.child(
                            code_copy::action_pill(
                                "open-shell-block",
                                code_copy::pill_colors(
                                    palette,
                                    palette.panel,
                                    code_copy::CopyState::Idle,
                                ),
                                gpui_component::IconName::SquareTerminal,
                                "Terminal",
                                "Open command in the conversation terminal".into(),
                                format!("pill-terminal-{copy_key}"),
                                true,
                                cx,
                            )
                            .on_click(move |_, window, cx| {
                                let _ = app.update(cx, |app, cx| {
                                    app.open_inline_shell(
                                        directory.clone(),
                                        Some(script.to_string()),
                                        window,
                                        cx,
                                    );
                                });
                            }),
                        )
                    })
                    .when(has_code, |bar| {
                        bar.child(code_copy::copy_pill(
                            "copy-code",
                            palette,
                            palette.panel,
                            copy_key,
                            code,
                            "code block",
                            true,
                            cx,
                        ))
                    })
            });
        self.markdown_cache.borrow_mut().put(style, cached);
        view
    }
}

#[derive(Clone, Copy)]
pub(super) struct MarkdownLayout {
    following_tail: bool,
    doc_height: gpui::Pixels,
}

fn tool_activity(name: &str, status: &str, palette: Palette, cx: &App) -> impl IntoElement {
    let (state, tone) = conversation_view::activity_status(status, None);
    div()
        .w_full()
        .min_w_0()
        .flex()
        .flex_wrap()
        .items_center()
        .gap(px(8.))
        .px(px(12.))
        .py(px(8.))
        .child(arcade::eyebrow(palette, Tone::Muted, "TOOL", cx))
        .child(
            div()
                .min_w_0()
                .max_w_full()
                .text_xs()
                .font_family(cx.theme().mono_font_family.clone())
                .text_color(rgb(palette.fg))
                .child(name.to_owned()),
        )
        .when(!state.is_empty(), |row| {
            row.child(arcade::eyebrow(palette, tone, state, cx))
        })
}

fn compact_project_path(path: &std::path::Path) -> String {
    crate::defined_projects::compact_path(path)
}

fn patch_page(patches: &[&FileChange], offset: usize) -> file_change::Page {
    file_change::page(
        patches.iter().map(|patch| patch.diff.as_ref()),
        offset,
        file_change::PAGE_LINES,
    )
}

/// Whether this event opens a link, as opposed to starting a selection.
fn link_activated(event: &ClickEvent) -> bool {
    match event {
        ClickEvent::Mouse(click) => {
            matches!(click.up.button, MouseButton::Left | MouseButton::Middle)
        }
        ClickEvent::Keyboard(_) => true,
        ClickEvent::Touch(click) => !click.long_press,
    }
}

fn patch_pending(status: &str) -> bool {
    matches!(
        status,
        "inProgress" | "in_progress" | "running" | "pending" | "started"
    )
}

mod access_picker;
mod file_preview;
mod interactive_terminal;
mod model_picker;
mod preview_access;
#[cfg(all(
    feature = "paired-terminal-smoke",
    any(
        all(target_os = "ios", target_abi = "sim"),
        all(target_os = "android", debug_assertions)
    )
))]
pub(crate) mod preview_smoke;
mod session_actions;
mod session_details;
mod syntax;
mod terminal_settings;
mod usage;

mod move_controls;

#[cfg(test)]
mod route_back_tests {
    use super::{RoutePick, Screen, routes_back};

    #[test]
    fn routes_back_returns_to_the_screen_that_opened_the_picker() {
        for origin in [
            Screen::Model,
            Screen::Sessions,
            Screen::Project,
            Screen::Conversation,
        ] {
            assert_eq!(
                routes_back(Some(origin), RoutePick::Folder),
                origin,
                "the recorded origin wins over the picker kind"
            );
        }
        // Without a recorded origin the historical destination still applies.
        assert_eq!(routes_back(None, RoutePick::Folder), Screen::Projects);
        assert_eq!(routes_back(None, RoutePick::Draft), Screen::Conversation);
        assert_eq!(routes_back(None, RoutePick::Default), Screen::Settings);
    }
}
