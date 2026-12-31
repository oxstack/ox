//! Shared device protocol. Only this versioned projection crosses the host boundary.
use crate::{
    actions::Action,
    asks::{LockScreenDecisions, Question, SecretPrompt, SecretString},
    runtime::{RequestId, Route},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
};

pub mod patch;
pub mod route_sets;
pub mod slim;
mod workspace_png;
mod workspace_read;
pub use patch::MERGE_PATCH_VERSION;
pub use slim::{SLIM_ITEMS_VERSION, TAIL_ITEMS};
pub use workspace_png::WorkspacePng;
pub use workspace_read::read_workspace_file;

pub const IDLE_UPDATE: &str = "idle_update";
pub const LOCAL_OPENCODE_AVAILABLE: &str = "local_opencode_available";
pub const ROUTINE_INTERVAL_VERSION: u32 = 5;
/// From this version a host ends a successful scoped `Subscribe { after }` replay with
/// an empty `Server::Delta` at its current cursor, so a resuming client always gets a
/// first frame: deltas when the host replayed, a `Server::Snapshot` when it could not.
pub const SUBSCRIBE_RESUME_VERSION: u32 = 7;
/// From this version the hello and a project directory send their routes as
/// [`route_sets::GroupedRoutes`]. The oldest version a peer accepts is now [`MIN_VERSION`].
pub const COMPACT_ROUTES_VERSION: u32 = 8;
/// From this version a host answers `Client::FleetSummary`. A client needs a host of at
/// least this version for its fleet card; against an older one it says which side to
/// update (`version_mismatch`).
pub const FLEET_SUMMARY_VERSION: u32 = 9;
/// From this version the host can advertise and open bundled Oxa routes.
pub const OXA_VERSION: u32 = 10;
/// Version 11 sends each timeline item's content once ([`slim`]), no transcripts in a
/// snapshot, and the last [`TAIL_ITEMS`] items of a thread a client asks for with
/// `Action::ReadItems`. Version 12 sends scope and timeline details as merge patches
/// ([`patch`]). Keep that baseline even as optional features are added.
pub const MIN_VERSION: u32 = MERGE_PATCH_VERSION;
pub const SHARED_CHECKOUT_WARNING: &str =
    "Another session shares this checkout. Confirm shared restore to replace its files.";
pub const TURN_CHECKPOINTS: &str = "turn_checkpoints";
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum CheckpointOperation {
    Fork,
    Conversation,
    Restore { allow_shared: bool },
}

pub const OUTBOX_DEDUPE: &str = "outbox_dedupe";
/// Advertised both at hello and on the subscribed scope of the owning engine.
pub const PROMPT_QUEUE_CAPABILITY: &str = "prompt_queue";
/// Advertised at hello when the host supports `request_ox_secret` (`Client::SubmitSecret` / `Client::DeclineSecret`).
pub const SECRET_REQUEST_CAPABILITY: &str = "secret_request";
/// Version 13 adds an optional client declaration after the host hello.
pub const CLIENT_CAPABILITIES_VERSION: u32 = 13;
pub const CLIENT_CAPABILITIES: &str = "client_capabilities";
pub const VERSION: u32 = CLIENT_CAPABILITIES_VERSION;
/// The first protocol version. The version gates below count from it.
pub const FIRST_VERSION: u32 = 1;
const ANTIGRAVITY_VERSION: u32 = 2;

/// The hello advertises a maximum. Clients check the selected version against
/// their own floor before sending any actions. Features are capability gated.
pub fn negotiate(client_max: u32) -> Option<u32> {
    let selected = client_max.min(VERSION);
    (selected >= MIN_VERSION).then_some(selected)
}
/// Bound the declaration retained for each session, including unknown names.
pub fn valid_client_capabilities(caps: &BTreeSet<String>) -> bool {
    caps.len() <= 64 && caps.iter().all(|name| name.len() <= 64)
}

/// Both a compatible selection and an explicit offer are required, including
/// through gateways that may have updated independently of the engine.
pub fn accepts_client_capabilities(version: u32, caps: &[String]) -> bool {
    supported(version)
        && version >= CLIENT_CAPABILITIES_VERSION
        && caps.iter().any(|c| c == CLIENT_CAPABILITIES)
}

pub fn declare_capabilities(
    out: &mut impl std::io::Write,
    version: u32,
    caps: &[String],
) -> std::io::Result<()> {
    if accepts_client_capabilities(version, caps) {
        let mut declared = BTreeSet::from(["merge_patch".into()]);
        for cap in [
            MULTI_STAGE_ROUTINES_CAPABILITY,
            FLEET_CAPABILITY,
            EVIDENCE_BOARD_CAPABILITY,
            crate::routines::ROUTINE_GATES_CAPABILITY,
            PR_WATCH_CAPABILITY,
            PROJECT_ACTIONS_CAPABILITY,
            TRANSCRIPT_SEARCH_CAPABILITY,
            QUOTA_RESUME_CAPABILITY,
            EXECUTION_PLANNER_CAPABILITY,
            MEMORY_FRESHNESS_CAPABILITY,
            PORTABLE_TASK_CAPABILITY,
        ] {
            if caps.iter().any(|c| c == cap) {
                declared.insert(cap.into());
            }
        }
        if caps.iter().any(|c| c == SECRET_REQUEST_CAPABILITY) {
            declared.insert(SECRET_REQUEST_CAPABILITY.into());
        }
        write_frame(
            out,
            &Client::Capabilities {
                capabilities: declared,
            },
        )?;
    }
    Ok(())
}

pub fn supported(selected: u32) -> bool {
    (MIN_VERSION..=VERSION).contains(&selected)
}

pub fn supports_runtime(version: u32, runtime: crate::runtime::Runtime) -> bool {
    use crate::runtime::Runtime;
    match runtime {
        Runtime::Antigravity => version >= ANTIGRAVITY_VERSION,
        Runtime::OpenCode => version >= 3,
        Runtime::Oxa => version >= OXA_VERSION,
        Runtime::Codex | Runtime::Claude => true,
    }
}

pub fn supports_route(version: u32, route: &Route) -> bool {
    supports_runtime(version, route.runtime)
}

fn handoff_runtimes_supported(version: u32, packet: &crate::handoff::HandoffTransfer) -> bool {
    supports_runtime(version, packet.start.runtime)
        && supports_runtime(version, packet.source.runtime)
        && packet
            .source
            .selection
            .earlier
            .iter()
            .all(|earlier| supports_runtime(version, earlier.runtime))
}

/// Keep the plan text readable on hosts that only recognize the original transfer item kinds.
pub fn project_handoff_transfer(
    version: u32,
    packet: &mut crate::handoff::HandoffTransfer,
) -> bool {
    if !handoff_runtimes_supported(version, packet) {
        return false;
    }
    if version < 2 {
        use crate::handoff::Kind;
        for item in &mut packet.carried {
            if item.kind == Kind::Plan {
                item.kind = Kind::Outcome;
                item.text.insert_str(0, "[Plan from the source session]\n");
            }
        }
    }
    true
}

#[derive(Clone, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Scope {
    pub project: PathBuf,
    pub route: Route,
}
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Cursor {
    pub epoch: String,
    pub seq: u64,
}
#[derive(Debug, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Client {
    Routine {
        id: String,
        request: crate::routines::RoutineRequest,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        host: Option<String>,
    },
    /// Forwarded by the local gateway after authenticating the paired device.
    RoutineDevice {
        id: String,
        request: crate::routines::RoutineRequest,
        device: String,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        routine_gates: bool,
    },
    /// Read a phase from an already-running scope. No subscription or launch.
    ReadLiveActivity {
        scope: Scope,
        thread: String,
    },
    Hello {
        version: u32,
    },
    /// Optional declaration after Hello. v12 rejects unknown fields on Hello itself.
    Capabilities {
        #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
        capabilities: BTreeSet<String>,
    },
    /// The interface this connection's person uses. Send it once, after a host hello that
    /// lists `surface::CAPABILITY`; an older host rejects the frame. The phone bridge
    /// declares the phone itself and never forwards a phone's own declaration. A
    /// connection that declares nothing is stamped as an unknown OX client.
    Surface {
        surface: crate::surface::Surface,
    },
    /// Ask whether the local host has OpenCode for this checkout without launching it.
    #[serde(rename = "local_opencode_available")]
    LocalOpenCodeAvailable {
        project: PathBuf,
    },
    /// Reserve a quiescent host until this same-user connection closes.
    ReserveIdleUpdate,
    /// Ask the stock clients for their subscription limits again when the last read is
    /// old enough, then answer `HostStatus`. Send only to a host that lists
    /// `usage::overview::CAPABILITY`; an older host rejects the frame.
    RefreshSubscriptionUsage {
        /// A person asked: read again unless the last read was moments ago.
        #[serde(default)]
        force: bool,
    },
    WatchCatalog,
    /// List the execution hosts linked to this host for a project. Answers WorkerReply.
    WorkerHosts {
        id: String,
        project: PathBuf,
    },
    WatchHandoffReads {
        proof: String,
    },
    ReadHandoffPage {
        id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        broker: Option<String>,
        source_host: String,
        target_host: String,
        scope: Scope,
        transfer: String,
        page: HandoffPage,
    },
    FinishHandoffRead {
        token: String,
        result: Result<Value, String>,
    },
    InspectHandoffTarget {
        id: String,
        scope: Scope,
    },
    PrepareRemoteHandoff {
        id: String,
        scope: Scope,
        start: crate::handoff::HandoffStart,
        target_host: String,
        window: Option<u64>,
    },
    ReceiveRemoteHandoff {
        id: String,
        scope: Scope,
        packet: Box<crate::handoff::HandoffTransfer>,
    },
    /// Opt in to host-wide samples, including when no projects are open.
    WatchHost,
    TerminalPreview {
        id: String,
        scope: Scope,
        thread: String,
    },
    Discover {
        id: String,
        /// Request the project directory without scanning session history. Requires project_directory.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        projects: Option<ProjectQuery>,
    },
    Subscribe {
        scope: Option<Scope>,
        after: Option<Cursor>,
        /// The client is a desktop window that can take a terminal handoff held for its
        /// scope. Phones and other gateways never set it, and the web bridge refuses it.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        terminal: bool,
    },
    Act {
        id: String,
        scope: Scope,
        action: Action,
        approval: Option<String>,
    },
    /// Provide a secret requested via `request_ox_secret` without entering transcripts,
    /// action journals, or model context. Answered by `Server::Ack` or `Server::Error`.
    SubmitSecret {
        id: String,
        scope: Scope,
        request: RequestId,
        approval: String,
        secret: SecretString,
    },
    /// Decline a pending `request_ox_secret` ask cleanly (`{"status": "declined"}`).
    /// Answered by `Server::Ack` or `Server::Error`.
    DeclineSecret {
        id: String,
        scope: Scope,
        request: RequestId,
        approval: String,
    },
    /// A same-user OX gateway that the host does not run asks it to own a worker.
    WorkerLaunch {
        id: String,
        caller: crate::origin::ExternalCaller,
        start: crate::origin::WorkerStart,
    },
    /// Queue a message from the host owner on the local CLI. Answers WorkerReply.
    MessageSession {
        id: String,
        thread: String,
        text: String,
    },
    /// Ask for what a fleet card shows of this host: its running and waiting
    /// sessions, its resources and its subscription usage. Send only to a host whose
    /// hello selected `FLEET_SUMMARY_VERSION` or later. Answered by
    /// `Server::FleetSummary` with the same id.
    FleetSummary {
        id: String,
    },
    /// Ask for the live processes the host runs. Answered by `Server::Processes`.
    /// Only clients that send this receive that frame, so older clients are unaffected.
    ListProcesses {
        id: String,
    },
    /// Change the projects defined on this host. Send only to a host that lists `PROJECTS`.
    /// Answered by `Server::Projects` or `Server::Error { id: Some(id) }`.
    EditProject {
        id: String,
        edit: ProjectEdit,
        /// The `revision` the client last saw. When it differs from the host's, the edit
        /// is refused with "Projects changed on the host. Refresh and try again." and
        /// nothing changes. Omit it to apply the edit to whatever the host has.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        revision: Option<u64>,
    },
    /// Make a new empty folder for a session that belongs to no project. Send only to a
    /// host that lists `SCRATCH`. Answered by `Server::Scratch` or
    /// `Server::Error { id: Some(id) }`. The client then opens the folder like any other.
    NewScratch {
        id: String,
    },
    /// Make a Git worktree for one session of `project`, on a branch `ox/<name>` started
    /// from the project's committed `HEAD`. Send only to a host that lists `WORKTREES`.
    /// Answered by `Server::Worktree`, `Server::WorktreeHookApprovalRequired`, or
    /// `Server::Error { id: Some(id) }`. The client then opens the returned path like any other checkout.
    NewWorktree {
        id: String,
        project: PathBuf,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        approved_hooks: Vec<String>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        skip_hooks: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        operation_id: Option<String>,
    },
    /// Every Git worktree of `project`'s repository, with what each one holds. Send only
    /// to a host that lists `WORKTREES`. Answered by `Server::Worktrees`.
    Worktrees {
        id: String,
        project: PathBuf,
    },
    /// Remove one worktree of `project`'s repository, keeping its branch. `force` is the
    /// acknowledgement that uncommitted or ignored files in it are discarded. Send only
    /// to a host that lists `WORKTREES`. Answered by `Server::WorktreeRemoved` or
    /// `Server::WorktreeHookApprovalRequired`.
    RemoveWorktree {
        id: String,
        project: PathBuf,
        path: PathBuf,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        force: bool,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        approved_hooks: Vec<String>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        skip_hooks: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        operation_id: Option<String>,
    },
    /// Execute a repository `[actions.<name>]` task configured in `codeox.toml`.
    /// Send only to a host that lists `PROJECT_ACTIONS_CAPABILITY`.
    RunProjectAction {
        id: String,
        project: PathBuf,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        checkout: Option<PathBuf>,
        action: String,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        automatic: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        approved_sha256: Option<String>,
    },
    /// Persist per-repository SHA-256 approvals for `[worktrees]` setup/cleanup hooks
    /// or automatic `[actions.<name>]` scripts. Send only to a host that lists `PROJECT_ACTIONS_CAPABILITY`.
    ApproveRepoHook {
        id: String,
        project: PathBuf,
        sha256: Vec<String>,
    },
    /// Query `ox-host`'s derived full-text transcript search index.
    /// Send only to a host that lists `TRANSCRIPT_SEARCH_CAPABILITY`.
    SearchTranscripts {
        id: String,
        #[serde(flatten)]
        query: crate::transcript_search::TranscriptSearchQuery,
    },
    /// Read a bounded preview of a file or directory inside a known project or one of
    /// its git worktrees. Send only to a host that lists `WORKSPACE_FILES`. Answered by
    /// `Server::WorkspaceFile` or `Server::Error { id: Some(id) }`.
    ReadWorkspaceFile {
        id: String,
        project: PathBuf,
        path: PathBuf,
        /// Literal path before stripping a `:line` suffix, when a suffix was stripped.
        /// Hosts check this path first before falling back to `path`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        literal_path: Option<PathBuf>,
        /// Include bounded still PNG bytes. Send only if the host advertises `WORKSPACE_FILE_PNG`.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        include_png: bool,
    },
    /// The parent-agent tools of such a gateway.
    WorkerCall {
        id: String,
        caller: crate::origin::ExternalCaller,
        call: crate::origin::ParentCall,
    },
    /// A routine request of an agent the host runs on a second engine while an
    /// update finishes, sent by that engine to the engine that keeps the routine
    /// schedule. The sending engine has already checked the agent. A same-user
    /// connection may send `Routine` with the operator's authority, so this grants
    /// nothing new. Not part of the client protocol. Answered by `WorkerReply`.
    #[cfg_attr(feature = "schema", schemars(skip))]
    EngineRoutine {
        id: String,
        request: crate::routines::RoutineRequest,
        level: Option<crate::modes::Level>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        unverified_terminal: bool,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        routine_gates: bool,
        project: Option<Box<Project>>,
        folder: PathBuf,
        identity: String,
    },
    /// A worker completion event emitted on a second engine while an update
    /// finishes, forwarded to the engine that keeps the routine schedule so
    /// subscribed routines fire once with a stable event identity. Not part of
    /// the client protocol. Answered by `WorkerReply`.
    #[cfg_attr(feature = "schema", schemars(skip))]
    EngineWorkerEvent {
        id: String,
        event: crate::routines::RoutineEvent,
        scope: Scope,
        session: String,
    },
}
impl Client {
    pub fn supported_by(&self, version: u32) -> bool {
        let scope = match self {
            Self::Act { scope, action, .. } => {
                if matches!(action, Action::AnswerOpenCodeQuestions(..))
                    && scope.route.runtime != crate::runtime::Runtime::OpenCode
                {
                    return false;
                }
                if let Action::StartHandoff(start) = action
                    && !supports_runtime(version, start.runtime)
                {
                    return false;
                }
                Some(scope)
            }
            Self::Subscribe { scope, .. } => scope.as_ref(),
            Self::Capabilities { .. } => return version >= CLIENT_CAPABILITIES_VERSION,
            Self::FleetSummary { .. } => return version >= FLEET_SUMMARY_VERSION,
            Self::LocalOpenCodeAvailable { .. } => {
                return supports_runtime(version, crate::runtime::Runtime::OpenCode);
            }
            Self::PrepareRemoteHandoff { scope, start, .. } => {
                if !supports_runtime(version, start.runtime) {
                    return false;
                }
                Some(scope)
            }
            Self::ReceiveRemoteHandoff { scope, packet, .. } => {
                if !handoff_runtimes_supported(version, packet)
                    || (version < 2
                        && packet
                            .carried
                            .iter()
                            .any(|item| item.kind == crate::handoff::Kind::Plan))
                {
                    return false;
                }
                Some(scope)
            }
            Self::ReadHandoffPage { scope, .. }
            | Self::InspectHandoffTarget { scope, .. }
            | Self::TerminalPreview { scope, .. }
            | Self::SubmitSecret { scope, .. }
            | Self::DeclineSecret { scope, .. } => Some(scope),
            _ => None,
        };
        scope.is_none_or(|scope| supports_route(version, &scope.route))
    }
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct HostResources {
    pub os: String,
    pub arch: String,
    #[serde(default)]
    pub gpus: Vec<String>,
    pub cpus: Option<usize>,
    /// Memory sizes in bytes.
    pub total_memory: u64,
    pub available_memory: u64,
    pub load_one_minute: f64,
    /// Host-wide CPU utilization since the preceding sample.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_usage_percent: Option<f32>,
    pub running_workers: usize,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct HostInfo {
    #[serde(
        default,
        deserialize_with = "crate::usage::reported::deserialize_windows",
        skip_serializing_if = "std::collections::BTreeMap::is_empty"
    )]
    #[cfg_attr(
        feature = "schema",
        schemars(
            with = "std::collections::BTreeMap<String, Vec<crate::usage::reported::ReportedWindow>>"
        )
    )]
    pub subscription_limits:
        std::collections::BTreeMap<String, Vec<crate::usage::reported::ReportedWindow>>,
    /// Each installed harness's subscription, plan and limit windows, from a host that
    /// lists `usage::overview::CAPABILITY`. A malformed value reads as absent.
    #[serde(
        default,
        deserialize_with = "crate::usage::overview::lenient",
        skip_serializing_if = "Option::is_none"
    )]
    pub subscription_usage: Option<crate::usage::overview::SubscriptionUsage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode_policy: Option<crate::host_policy::HostPolicy>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resources: Option<HostResources>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub labels: Vec<String>,
    /// Stable across host restarts. Legacy hosts supply only version and epoch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub version: String,
    pub epoch: String,
}

/// Which side to update when a client and host speak different protocol versions.
pub fn version_mismatch(host: u32, client: u32) -> String {
    if host < client {
        format!(
            "The running OX session host speaks protocol {host}, older than this client's {client}. Run `ox host restart` to start the installed host, or rerun the installer with --desktop."
        )
    } else {
        format!(
            "This client speaks OX protocol {client}, older than the session host's {host}. Update OX Desktop by rerunning the installer with --desktop; on a phone, reload the OX page."
        )
    }
}

/// A position in the conversation selected by the operator for a handoff.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct HandoffPage {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ancestor: Option<HistoryRef>,
    pub item: Option<String>,
    pub after: Option<String>,
    pub limit: Option<u32>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct HistoryRef {
    pub host: String,
    pub session: String,
}

/// A checkout query revalidates a specific known path after a user selects it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum ProjectQuery {
    List,
    Checkout(PathBuf),
}

/// Operator-visible checkouts. The path belongs to the reporting host.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ProjectCheckout {
    pub path: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repository: Option<String>,
}
/// Read a directory a client saved to disk, or `None` when an earlier release
/// saved it in a format this one no longer reads, such as a plain route list.
pub fn saved_directory<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Option<ProjectDirectory>, D::Error> {
    Ok(serde_json::from_value(Value::deserialize(d)?).ok())
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ProjectDirectory {
    /// Every checkout the host knows: workspace history, project folders and session scopes.
    /// A client that reads `projects` shows a checkout outside every project folder as an
    /// unassigned folder (`crate::projects::unassigned`).
    pub checkouts: Vec<ProjectCheckout>,
    /// Sent grouped ([`route_sets::GroupedRoutes`]); read as the plain list.
    #[serde(with = "route_sets")]
    #[cfg_attr(feature = "schema", schemars(with = "route_sets::GroupedRoutes"))]
    pub routes: Vec<Route>,
    /// The projects defined on this host. Filled for `ProjectQuery::List` by hosts that
    /// advertise `PROJECTS`; older hosts omit it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub projects: Vec<Project>,
    /// Why the host could not read its projects file, as a sentence for the user. Filled
    /// for `ProjectQuery::List` by hosts that advertise `PROJECTS_REPAIR`; such a host
    /// accepts `ProjectEdit::Repair`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub projects_error: Option<String>,
    /// The revision of the host's projects file, raised by every saved edit. 0 before the
    /// first save. Filled with `projects` for `ProjectQuery::List`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub projects_revision: Option<u64>,
    /// The route a new thread starts on: the harness and its billing. Stored by the host
    /// with its projects and filled with `projects` for `ProjectQuery::List` by hosts that
    /// advertise `NEW_THREAD_ROUTE`. Absent when none is set; clients then start a new
    /// thread on the route they used last, or ask. It can name a route `routes` no longer
    /// offers (the runtime was uninstalled, the alias removed): clients then show it as
    /// unavailable and ask, and the host keeps it until it is changed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub new_thread_route: Option<Route>,
}

/// Hosts that store a default route for new threads (`ProjectDirectory::new_thread_route`,
/// `Server::Projects::new_thread_route`) and accept `ProjectEdit::NewThreadRoute`.
pub const NEW_THREAD_ROUTE: &str = "new_thread_route";

/// Hosts that report `ProjectDirectory::projects_error` and accept `ProjectEdit::Repair`.
pub const PROJECTS_REPAIR: &str = "projects_repair";

/// A host's fleet card: the counts its live catalog shows, without the catalog. The
/// catalog snapshot this replaces carries every session's detail; this is a few
/// hundred bytes.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct FleetSummary {
    /// Counted as `live_catalog::activity_counts` counts a `WatchCatalog` snapshot.
    pub activity: crate::live_catalog::ActivityCounts,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resources: Option<HostResources>,
    /// The overview the host holds now, as its `HostInfo` carries it. The summary
    /// starts a read of the stock clients when the last one is old enough, like
    /// `Client::RefreshSubscriptionUsage` without `force`, but does not wait for it:
    /// the next summary carries what it found. A malformed value reads as absent.
    #[serde(
        default,
        deserialize_with = "crate::usage::overview::lenient",
        skip_serializing_if = "Option::is_none"
    )]
    pub subscription_usage: Option<crate::usage::overview::SubscriptionUsage>,
}

/// Hosts that accept `Client::NewScratch`.
pub const SCRATCH: &str = "scratch_threads";

/// Hosts that accept `Client::NewWorktree`, `Client::Worktrees` and
/// `Client::RemoveWorktree`, and store `Project::new_session`.
pub const WORKTREES: &str = "worktrees";

/// Hosts that accept `Client::ReadWorkspaceFile`.
pub const WORKSPACE_FILES: &str = "workspace_files";

/// Hosts that accept `Client::ReadWorkspaceFile::literal_path` and report
/// `WorkspaceFile::matched_literal`.
pub const WORKSPACE_FILE_LITERALS: &str = "workspace_file_literals";

/// Hosts that accept the optional PNG flag on workspace file reads.
pub const WORKSPACE_FILE_PNG: &str = "workspace_file_png";

pub const FLEET_CAPABILITY: &str = "fleet";
pub const EVIDENCE_BOARD_CAPABILITY: &str = "evidence_board";
pub const MULTI_STAGE_ROUTINES_CAPABILITY: &str = "multi_stage_routines";
pub const REVIEW_GUIDE_CAPABILITY: &str = "review_guide";
pub const SIDE_CHAT_CAPABILITY: &str = "side_chat";
/// Hosts that accept `Action::ReadGitDiff` and reply with `Server::GitDiff`.
pub const GIT_DIFF_SCOPES_CAPABILITY: &str = "git_diff_scopes";

/// Hosts that support `watch_ox_pr` / `Action::WatchPr`, `StopWatchingPr`, `InvestigatePr`.
pub const PR_WATCH_CAPABILITY: &str = crate::pr_watch::CAPABILITY;

/// Hosts that parse repository `[actions.<name>]` & SHA-256-gated `[worktrees]` hooks.
pub const PROJECT_ACTIONS_CAPABILITY: &str = "project_actions";

/// Hosts that serve derived full-text transcript search (`Client::SearchTranscripts`).
pub const TRANSCRIPT_SEARCH_CAPABILITY: &str = crate::transcript_search::CAPABILITY;

/// Hosts that support quota-reset auto-resume (`Action::ArmQuotaResume`, `CancelQuotaResume`, `CompactThread`).
pub const QUOTA_RESUME_CAPABILITY: &str = crate::quota_resume::CAPABILITY;

/// Hosts that compute pre-run execution plans (`Action::BuildExecutionPlan`).
pub const EXECUTION_PLANNER_CAPABILITY: &str = crate::planner::CAPABILITY;

/// Hosts that track evidence-backed memory freshness & lifecycle actions (`Action::ManageMemoryLifecycle`).
pub const MEMORY_FRESHNESS_CAPABILITY: &str = crate::portable_task::MEMORY_FRESHNESS_CAPABILITY;

/// Hosts that build portable task bundles & run destination capability preflight (`Action::PreflightPortableTask`).
pub const PORTABLE_TASK_CAPABILITY: &str = crate::portable_task::CAPABILITY;

/// Hosts that store defined projects and accept `Client::EditProject`.
pub const PROJECTS: &str = "projects";

/// Hosts whose paired settings endpoint accepts `{"action":"create_folder","parent",
/// "name"}`: one new subfolder of an existing folder, named by `folder_name_error`'s
/// rules. The reply is `{"path","parent"}`, or `{"error"}` with a sentence to show.
/// Clients hide "New folder" on a host without it.
pub const CREATE_FOLDER: &str = "create_folder";

/// Why `name` cannot name one new folder inside another, or `None` when it can. The
/// name is trimmed first, as the host trims it. Separators and `.`/`..` are refused
/// so the folder can only appear directly inside the folder being browsed.
pub fn folder_name_error(name: &str) -> Option<&'static str> {
    let name = name.trim();
    if name.is_empty() {
        Some("Enter a folder name.")
    } else if name == "." || name == ".." {
        Some("A folder cannot be named . or ..")
    } else if name.contains('/') || name.contains('\\') {
        Some("A folder name cannot contain / or \\.")
    } else if name.chars().any(char::is_control) {
        Some("A folder name cannot contain control characters.")
    } else if name.len() > 255 {
        Some("A folder name can be at most 255 bytes long.")
    } else {
        None
    }
}

/// A project defined on one host: a name, an optional repository and the folders it covers.
/// A session belongs to the project with the longest folder that contains its working
/// directory (`crate::projects::owner`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Project {
    /// Stable and opaque. Unique on its host only.
    pub id: String,
    pub name: String,
    /// For display, such as `github.com/owner/repo`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repository: Option<String>,
    /// The `ox-repository-v1` identity of `repository`, equal to `ProjectCheckout::repository`
    /// for a checkout of it, so clients can match projects across hosts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repository_id: Option<String>,
    /// Absolute paths on the reporting host. Never empty.
    pub folders: Vec<PathBuf>,
    /// Unix milliseconds when the project was pinned.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pinned_at: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workers: Option<ProjectWorkers>,
    /// Where a new session of this project starts. Absent is `Checkout`, which is what
    /// stock Codex and Claude Code do: the project's own folder. `Worktree` makes each
    /// new session run in its own Git worktree under the repository's `.worktrees`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub new_session: Option<SessionStart>,
    /// Reported by the host, never stored: entries of the host's `[workers]
    /// yolo_grant_projects` (in `codeox.toml`) that lie inside this project's folders.
    /// They grant YOLO to sessions working in exactly that folder, whatever
    /// `workers.yolo_grant` says. Read-only; an edit ignores it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub yolo_grant_folders: Vec<PathBuf>,
    /// Reported by the host from the repository's `codeox.toml` `[actions.<name>]`; never stored in `projects.json`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub repo_actions: Vec<RepoActionView>,
    /// Reported by the host from the repository's `codeox.toml` `[worktrees]`; never stored in `projects.json`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree_hooks: Option<WorktreeHooksView>,
}

/// Command specification in a repository `codeox.toml` `[actions.<name>]` or `[worktrees]` hook.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(untagged)]
pub enum ProjectCommand {
    Single(String),
    Argv(Vec<String>),
}

impl ProjectCommand {
    pub fn display_text(&self) -> String {
        match self {
            Self::Single(cmd) => cmd.trim().to_owned(),
            Self::Argv(argv) => argv.join(" "),
        }
    }
}

/// Read-only projection of a `[actions.<name>]` entry in a project's `codeox.toml`.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct RepoActionView {
    pub name: String,
    pub label: String,
    pub command_display: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_seconds: Option<u64>,
    pub sha256: String,
    #[serde(default)]
    pub approved: bool,
}

/// Read-only projection of a single `[worktrees]` `setup` or `cleanup` hook.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct WorktreeHookView {
    pub index: usize,
    pub command_display: String,
    pub sha256: String,
    #[serde(default)]
    pub approved: bool,
}

/// Read-only projection of `[worktrees]` `setup` and `cleanup` hooks for a project.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct WorktreeHooksView {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub setup: Vec<WorktreeHookView>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cleanup: Vec<WorktreeHookView>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_seconds: Option<u64>,
}

/// Which worktree lifecycle operation triggered an unapproved hook gate.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum WorktreeHookOp {
    Setup {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
    },
    Cleanup {
        path: PathBuf,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        force: bool,
    },
}

/// SHA-256 content approval challenge for an unapproved repository hook or automatic action.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct HookApprovalPrompt {
    pub repo: PathBuf,
    pub kind: String,
    pub label: String,
    pub command_display: String,
    pub cwd: PathBuf,
    pub sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub script_excerpt: Option<String>,
}

/// Result of `Client::RunProjectAction`.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum ProjectActionOutcome {
    Completed {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        exit_code: Option<i32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        output: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        host: Option<String>,
        #[serde(default)]
        duration_ms: u64,
    },
    ApprovalRequired {
        prompt: HookApprovalPrompt,
    },
}

/// Where a new session of a project starts.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum SessionStart {
    /// The project's own checkout. The stock behaviour, and the default.
    #[default]
    Checkout,
    /// A Git worktree of the repository, one per session, under `.worktrees/`.
    Worktree,
}

/// One worktree of a project's repository, as the host reports it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct WorktreeInfo {
    pub path: PathBuf,
    /// The short branch name; None for a detached checkout.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// The commit it currently holds.
    pub head: String,
    /// The repository's own checkout, which OX never removes.
    pub main: bool,
    /// The branch is one OX made for a session (`ox/...`).
    pub ox: bool,
    /// Staged, modified or untracked entries.
    pub dirty: usize,
    /// Ignored entries, such as build output or a local `.env`.
    pub ignored: usize,
    /// Entries Git status does not check (`assume-unchanged`, `skip-worktree`),
    /// whose edits a removal would discard silently.
    #[serde(default)]
    pub unverified: usize,
    /// The checkout has submodules, which Git refuses to remove without force.
    #[serde(default)]
    pub submodules: bool,
}

/// Hosts that apply `ProjectWorkers` rules to the OX workers a project's sessions start.
pub const PROJECT_WORKER_RULES: &str = "project_worker_rules";
pub const PROJECT_READ_WORKER_COMMANDS: &str = "project_read_worker_commands";

/// Worker rules for a project. They govern the OX workers started from a session whose
/// working directory is in the project's folders. With nested projects each setting
/// comes from the innermost project that sets it (`crate::projects::owners`), and
/// `yolo_grant: true` on any of them grants. Every field is optional;
/// a missing field leaves the host's behaviour as it is without project rules. Fields a
/// newer host or client writes are kept unchanged through every edit.
///
/// Precedence for each setting: an explicit value in the worker request, then this rule,
/// then the repository's `codeox.toml`, then the host's global configuration or
/// environment, then the built-in default.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ProjectWorkers {
    /// Where workers run when the request names no host and no hardware needs. Each key
    /// replaces the same key of the repository's `[workers.placement]`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub placement: Option<ProjectPlacement>,
    /// Named placement advice for long, portable workers. "off" clears inherited advice.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub background_placement: Option<String>,
    /// Where a remote worker's results are kept.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub results: Option<ProjectResults>,
    /// Days a remote worker's result is kept before it may be removed. 1 or more.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result_max_age_days: Option<u32>,
    /// Advice for the agent: the route to use when the task does not call for another.
    /// Reported with the worker hosts; never enforced.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_route: Option<Route>,
    /// Wall-clock limit in minutes, 1 to 10080, for a worker whose request sets none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_max_minutes: Option<u32>,
    /// Guardrail, opt-in: the only routes an agent may start workers on. Never empty when
    /// set. A worker the operator starts from a client is not limited by it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allowed_routes: Option<Vec<Route>>,
    /// Guardrail, opt-in: the most permissive mode an agent's worker may get. A worker
    /// that inherits is lowered to it; a request above it is refused. A worker the
    /// operator starts from a client is not limited by it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_permission: Option<crate::modes::Level>,
    /// Guardrail, opt-in: how many workers one parent session may have running at once.
    /// Replaces `OX_WORKER_MAX_PER_PARENT` for this project. 1 or more.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_per_parent: Option<u32>,
    /// Who answers worker approvals and questions. Replaces the Desktop preference
    /// for this project.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approvals: Option<crate::desktop_behavior::WorkerApprovals>,
    /// Lets a local YOLO parent answer a read worker's native one-time command approvals.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_read_commands: Option<bool>,
    /// True grants YOLO to the workers and handoffs of every session in the project's
    /// folders and their subdirectories, like `yolo_grant_projects` does for one exact
    /// folder. False or missing leaves `yolo_grant_projects` to decide; it never removes
    /// a grant from that list.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub yolo_grant: Option<bool>,
    #[serde(flatten)]
    pub extra: serde_json::Map<String, Value>,
}

/// A project's placement rules, the same keys as `[workers.placement]` in `codeox.toml`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ProjectPlacement {
    /// A host selector for workers that name no rule, such as a host name or `label:big`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<String>,
    /// The operating system workers need, such as `linux` or `macos`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub os: Option<String>,
    /// Rules a request names with `placement`. `default` and `os` are not rule names.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub named: BTreeMap<String, String>,
}

/// Where a remote worker's results are kept: a branch, a ref, or sent directly
/// between the hosts. `tailnet`, the earlier name of `direct`, is still read.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum ProjectResults {
    Branch,
    Ref,
    // Sent as "tailnet" so clients and hosts of the previous release still
    // read it; "direct" is read too. Change the wire name with a protocol version.
    #[serde(rename = "tailnet", alias = "direct")]
    Direct,
}
impl ProjectResults {
    pub fn name(self) -> &'static str {
        match self {
            Self::Branch => "branch",
            Self::Ref => "ref",
            Self::Direct => "direct",
        }
    }
}

/// A change to the projects defined on a host. Answered by `Server::Projects`, or by
/// `Server::Error` with the request id and a sentence for the user. Deleting a project
/// removes only its definition, never files or sessions.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
// One edit is built per user action, so the unboxed worker rules cost nothing, and
// clients construct `Update { workers: Some(rules) }` directly.
#[allow(clippy::large_enum_variant)]
pub enum ProjectEdit {
    /// Without a repository the host reads the first folder's `origin` remote.
    Create {
        name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        repository: Option<String>,
        folders: Vec<PathBuf>,
    },
    /// Changes only the fields that are present. `repository: null` clears it.
    Update {
        project: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        #[serde(
            default,
            deserialize_with = "present",
            skip_serializing_if = "Option::is_none"
        )]
        #[cfg_attr(feature = "schema", schemars(with = "Option<String>"))]
        repository: Option<Option<String>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        folders: Option<Vec<PathBuf>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        workers: Option<ProjectWorkers>,
        /// Where new sessions start. `checkout` is the same as leaving it unset.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        new_session: Option<SessionStart>,
    },
    Pin {
        project: String,
        pinned: bool,
    },
    Delete {
        project: String,
    },
    /// Make an unreadable projects file usable again. The host keeps the file as
    /// `projects.json.broken-<unix ms>`, saves every project and rule it can recover, and
    /// says in `Server::Projects::notes` what it dropped. A readable file is left as it is.
    Repair {},
    /// Set the route a new thread starts on, or clear it with `route: null`. Send only to
    /// a host that lists `NEW_THREAD_ROUTE`. The host refuses a runtime it cannot run.
    /// Like every edit it raises the projects revision.
    NewThreadRoute {
        #[serde(default)]
        route: Option<Route>,
    },
}

/// Distinguishes a field set to null from a missing one.
fn present<'de, D, T>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(deserializer).map(Some)
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Server {
    Routines {
        id: String,
        response: crate::routines::RoutineResponse,
    },
    LiveActivity {
        status: LiveActivityStatus,
    },
    RelayHandoffRead {
        token: String,
        transfer: String,
        target_host: String,
        page: HandoffPage,
    },
    HostStatus {
        host: HostInfo,
    },
    IdleUpdate {
        ready: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        busy: Option<String>,
    },
    Opened {
        id: String,
        scope: Scope,
        thread: String,
    },
    Hello {
        version: u32,
        capabilities: Vec<String>,
        /// Sent grouped ([`route_sets::GroupedRoutes`]); read as the plain list.
        #[serde(with = "route_sets")]
        #[cfg_attr(feature = "schema", schemars(with = "route_sets::GroupedRoutes"))]
        routes: Vec<Route>,
        projects: Vec<PathBuf>,
        /// The host's build version and boot epoch. Older hosts omit it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        host: Option<HostInfo>,
    },
    #[serde(rename = "local_opencode_available")]
    LocalOpenCodeAvailable {
        available: bool,
        /// Whether the same local host includes the Oxa runtime.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        oxa: bool,
    },
    Discovered {
        id: String,
        scope: Scope,
        rows: Vec<SessionView>,
    },
    DiscoveredEnd {
        id: String,
        errors: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        directory: Option<ProjectDirectory>,
    },
    Snapshot {
        cursor: Cursor,
        scopes: Vec<ScopeState>,
    },
    Delta {
        cursor: Cursor,
        scope: Scope,
        changes: Vec<Change>,
    },
    TerminalPreview {
        id: String,
        scope: Scope,
        thread: String,
        argv: Vec<String>,
    },
    Handoff {
        #[serde(default)]
        argv: Vec<String>,
        id: String,
        scope: Scope,
        thread: Option<String>,
        command: String,
    },
    Ack {
        id: String,
    },
    WorkerReply {
        id: String,
        result: Option<Value>,
        error: Option<String>,
    },
    /// What a fleet card shows of this host. Answers `Client::FleetSummary`.
    FleetSummary {
        id: String,
        summary: FleetSummary,
    },
    /// The live processes of this host, newest first by start. Answers `Client::ListProcesses`.
    Processes {
        id: String,
        processes: Vec<ProcessView>,
    },
    /// Every project defined on the host after an edit. Answers `Client::EditProject`;
    /// `project` names the project created or changed, and is absent after a delete.
    Projects {
        id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        project: Option<String>,
        projects: Vec<Project>,
        /// Sentences for the user after `ProjectEdit::Repair`: where the old file was kept
        /// and what was dropped from each project. Empty for every other edit.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        notes: Vec<String>,
        /// The projects file's revision after this edit. A reply with a lower revision
        /// than one already seen is out of date.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        revision: Option<u64>,
        /// The default route for new threads after this edit, from a host that lists
        /// `NEW_THREAD_ROUTE`; absent when none is set.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        new_thread_route: Option<Route>,
    },
    /// A new empty scratch folder on the host, listed as an unassigned checkout from now
    /// on. Answers `Client::NewScratch`.
    Scratch {
        id: String,
        path: PathBuf,
    },
    /// A new Git worktree for one session. Answers `Client::NewWorktree`.
    Worktree {
        id: String,
        path: PathBuf,
        branch: String,
        /// The commit the worktree was started from.
        base: String,
    },
    /// Every worktree of a repository. Answers `Client::Worktrees`.
    Worktrees {
        id: String,
        worktrees: Vec<WorktreeInfo>,
    },
    /// A removed worktree, whose branch is kept. Answers `Client::RemoveWorktree`.
    WorktreeRemoved {
        id: String,
        path: PathBuf,
    },
    /// Unapproved `[worktrees]` setup/cleanup hooks require operator SHA-256 approval
    /// (unless `trust_repo_worktree_hooks` is enabled or `skip_hooks` is chosen).
    WorktreeHookApprovalRequired {
        id: String,
        project: PathBuf,
        operation: WorktreeHookOp,
        hooks: Vec<HookApprovalPrompt>,
    },
    /// Outcome of `Client::RunProjectAction`.
    ProjectActionResult {
        id: String,
        project: PathBuf,
        action: String,
        outcome: ProjectActionOutcome,
    },
    /// Confirmation of `Client::ApproveRepoHook`.
    RepoHooksApproved {
        id: String,
        project: PathBuf,
        approved: Vec<String>,
    },
    /// Ranked full-text transcript hits answering `Client::SearchTranscripts`.
    TranscriptSearch {
        id: String,
        query: String,
        hits: Vec<crate::transcript_search::TranscriptSearchHit>,
    },
    /// A bounded read-only preview of a workspace file or directory. Answers
    /// `Client::ReadWorkspaceFile`.
    WorkspaceFile {
        id: String,
        file: WorkspaceFile,
    },
    ReviewResult {
        id: String,
        scope: Scope,
        thread: String,
        result: Box<crate::side_chat::ReviewResult>,
    },
    /// A bounded Git diff computed on the host for the checkout or linked worker
    /// results of a subscribed scope. Answers `Action::ReadGitDiff`.
    GitDiff {
        id: String,
        scope: Scope,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        thread: Option<String>,
        request: GitDiffScope,
        view: GitDiffView,
    },
    /// On-demand pre-run execution plan snapshot answering `Action::BuildExecutionPlan`.
    ExecutionPlan {
        id: String,
        scope: Scope,
        plan: Box<crate::planner::ExecutionPlan>,
    },
    /// Destination host capability preflight & bundle summary answering `Action::PreflightPortableTask`.
    PortableTaskPreflight {
        id: String,
        scope: Scope,
        preflight: Box<crate::portable_task::PortableTaskPreflight>,
    },
    /// Confirmation of an `ox-memory` freshness lifecycle mutation (`Action::ManageMemoryLifecycle`).
    MemoryLifecycle {
        id: String,
        scope: Scope,
        entry_id: String,
        status: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        stale_reason: Option<String>,
    },
    Error {
        id: Option<String>,
        message: String,
    },
}

/// Which Git diff a client requests from the host for the subscribed checkout or lead.
#[derive(Clone, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum GitDiffScope {
    Checkpoint {
        turn: String,
    },
    /// Working tree + staged changes vs `HEAD`, plus bounded untracked file summaries.
    Uncommitted,
    /// Three-dot `base...HEAD` merge-base diff (`None` auto-detects the repository's default base branch).
    Branch {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        base: Option<String>,
    },
    /// Diffs worker result refs, branches, or isolated checkouts linked to the active lead session.
    WorkerResult {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        job_id: Option<String>,
    },
}

impl GitDiffScope {
    pub fn is_valid(&self) -> bool {
        match self {
            Self::Checkpoint { turn } => !turn.is_empty() && turn.len() <= 512,
            Self::Uncommitted => true,
            Self::Branch { base } => base.as_ref().is_none_or(|b| valid_git_diff_ref(b)),
            Self::WorkerResult { job_id } => job_id.as_ref().is_none_or(|id| {
                let trimmed = id.trim();
                !trimmed.is_empty()
                    && trimmed.len() <= 128
                    && !trimmed.chars().any(char::is_control)
            }),
        }
    }
}

pub fn valid_git_diff_ref(name: &str) -> bool {
    let trimmed = name.trim();
    !trimmed.is_empty()
        && trimmed.len() <= 256
        && !trimmed.starts_with('-')
        && !trimmed.contains("..")
        && !trimmed.chars().any(|c| c.is_control() || c.is_whitespace())
}

/// One worker choice available under the `Workers` diff scope for the active lead.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct GitDiffWorkerOption {
    pub job_id: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reference: Option<String>,
}

/// One changed or untracked file entry in a host-generated [`GitDiffView`].
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct GitDiffFile {
    pub path: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub diff: String,
    /// `"modified"`, `"added"`, `"deleted"`, `"renamed"`, `"untracked"`, or `"binary"`.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(default)]
    pub additions: usize,
    #[serde(default)]
    pub deletions: usize,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub truncated: bool,
}

/// Host-generated Git diff payload with explicit provenance, base/worker metadata, and bounded patches.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct GitDiffView {
    /// Immutable revision identities and digest before display pagination.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub snapshot_refs: Vec<String>,
    /// Human-readable provenance label (e.g. `"Host Git · working tree vs HEAD"`).
    #[serde(default)]
    pub source_label: String,
    /// Canonical checkout directory on the host that `files` are relative to when
    /// inspecting an isolated worker worktree or result checkout.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkout_root: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_base: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head_label: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub base_candidates: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected_worker: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub workers: Vec<GitDiffWorkerOption>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<GitDiffFile>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub truncated: bool,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub omitted_files: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}
/// A bounded, read-only preview of a file or directory inside a workspace.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct WorkspaceFile {
    /// Canonical path on the owning host.
    pub path: PathBuf,
    /// UTF-8 text content for text files, or newline-joined sorted names for directories.
    /// `None` when `is_binary` is true.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
    /// A complete, bounded still PNG. Older hosts return only binary metadata.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "schema", schemars(with = "Option<String>"))]
    pub png: Option<WorkspacePng>,
    /// Whether `content` was truncated at the host's preview budget.
    #[serde(default)]
    pub truncated: bool,
    /// Total file size in bytes (or total entry count for directories).
    #[serde(default)]
    pub total_bytes: u64,
    #[serde(default)]
    pub is_directory: bool,
    #[serde(default)]
    pub is_binary: bool,
    /// True when the host matched `Client::ReadWorkspaceFile::literal_path`
    /// rather than falling back to the line-stripped `path`.
    #[serde(default)]
    pub matched_literal: bool,
}

/// One live process the host runs for a project and billing route.
///
/// A Claude process serves one thread. A Codex app-server serves a scope and lists
/// every thread subscribed on it. To end a process, send `Action::EndSession(thread)`
/// for each id in `threads` (scoped to `scope`). The host refuses `EndSession` on a busy
/// thread; `Action::ForceEndSession(thread)` ends it anyway, after the user confirmed.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ProcessView {
    /// `antigravity`, `claude`, `codex`, `opencode` or `worker` (every thread of the last kind is host-owned).
    pub kind: String,
    pub scope: Scope,
    pub project: PathBuf,
    pub threads: Vec<String>,
    /// The scope's billing route label, such as the model alias.
    pub route: String,
    pub model: Option<String>,
    /// Unix seconds when the host started or first saw the process.
    pub started_at: i64,
    /// Unix seconds of the last event or action on any of its threads.
    pub last_activity: i64,
    /// A turn is in progress or an approval is pending, so ending would lose work.
    pub running: bool,
    /// The blank process kept warm for new sessions (the sign-in and version probe), not a
    /// conversation. `kind` stays `claude`. End all idle skips it, since it respawns.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub draft: bool,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ScopeState {
    pub scope: Scope,
    pub connection: String,
    pub capabilities: Vec<String>,
    pub sessions: Vec<SessionView>,
    pub asks: Vec<AskView>,
    /// Every loaded thread. In a snapshot each one carries its detail without its
    /// reviews and no items: `hidden` counts them, and a client asks for the threads
    /// it shows with `Action::ReadItems`.
    pub transcripts: BTreeMap<String, Timeline>,
    pub detail: Value,
    /// What the host's copy was last compared with. Never sent.
    #[serde(skip)]
    #[cfg_attr(feature = "schema", schemars(skip))]
    pub synced: ScopeSynced,
}
/// The stamps of the store state a host scope snapshot was built from, so the
/// next projection knows whether the session catalog changed without conflating
/// recovered rows or unpublished move writers. Zero means unknown.
#[derive(Clone, Copy, Debug, Default)]
pub struct ScopeSynced {
    pub catalog: u64,
    pub unpublished: u64,
}
pub const LIVE_ACTIVITY_STATUS: &str = "live_activity_status";

/// The generic phase of one live conversation. The turn identifies only its
/// elapsed timer; none of the identifiers or transcript data reach ActivityKit.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(tag = "phase", rename_all = "snake_case")]
pub enum LiveActivityStatus {
    Unknown,
    Idle,
    Running { turn: String },
    NeedsApproval { turn: Option<String> },
}

impl ScopeState {
    /// This scope as a snapshot sends it: each thread's state, which its row shows
    /// (running, error, unread), but not its items or reviews.
    pub fn without_items(&self) -> Self {
        let transcripts = self
            .transcripts
            .iter()
            .map(|(thread, timeline)| {
                let detail = match &timeline.detail {
                    Value::Object(fields) => Value::Object(
                        fields
                            .iter()
                            .filter(|(key, _)| key.as_str() != "reviews")
                            .map(|(key, value)| (key.clone(), value.clone()))
                            .collect(),
                    ),
                    other => other.clone(),
                };
                let timeline = Timeline {
                    items: Vec::new(),
                    detail,
                    hidden: timeline.hidden + timeline.items.len(),
                    synced: Default::default(),
                };
                (thread.clone(), timeline)
            })
            .collect();
        Self {
            scope: self.scope.clone(),
            connection: self.connection.clone(),
            capabilities: self.capabilities.clone(),
            sessions: self.sessions.clone(),
            asks: self.asks.clone(),
            transcripts,
            detail: self.detail.clone(),
            synced: self.synced,
        }
    }
    pub fn live_activity_status(&self, thread: &str) -> LiveActivityStatus {
        if self.connection != "ready" {
            return LiveActivityStatus::Unknown;
        }
        let Some(timeline) = self.transcripts.get(thread) else {
            return LiveActivityStatus::Unknown;
        };
        let active = timeline.detail["active"].as_str();
        if let Some(ask) = self
            .asks
            .iter()
            .find(|ask| ask.thread.as_deref() == Some(thread))
        {
            return LiveActivityStatus::NeedsApproval {
                turn: ask.turn.as_deref().or(active).map(str::to_owned),
            };
        }
        if let Some(turn) = active {
            return LiveActivityStatus::Running {
                turn: turn.to_owned(),
            };
        }
        if timeline.detail["ready"] == true
            && timeline.detail["loading"] == false
            && timeline.detail["error"].is_null()
        {
            LiveActivityStatus::Idle
        } else {
            LiveActivityStatus::Unknown
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SessionView {
    pub id: String,
    pub title: String,
    pub parent: Option<String>,
    pub status: String,
    pub updated_at: i64,
    pub capabilities: Vec<String>,
    pub detail: Value,
}
impl SessionView {
    pub fn last_result(&self) -> Option<SessionResult> {
        serde_json::from_value(self.detail["last_result"].clone()).ok()
    }
}

/// The last terminal turn observed live by the session host.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionResult {
    pub turn: String,
    pub completed_at: i64,
    pub outcome: SessionOutcome,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionOutcome {
    Completed,
    Failed,
    Stopped,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct AskView {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<crate::asks::CommandApproval>,
    pub id: RequestId,
    pub token: String,
    pub thread: Option<String>,
    pub turn: Option<String>,
    pub item: Option<String>,
    pub choice_details: Vec<Option<String>>,
    pub title: String,
    pub detail: String,
    pub choices: Vec<String>,
    pub questions: Vec<Question>,
    /// True while the host is giving the parent agent time to answer this
    /// worker request before alerting the operator. Clients list the request
    /// and may answer it, but do not alert for it yet. Absent on older hosts.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub held_for_parent: bool,
    /// The exact allow-once and deny decision indices a lock-screen action may
    /// send, when the host proved that pair. Absent on older hosts and for
    /// every approval that is not the stock two-decision form.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lock_screen: Option<LockScreenDecisions>,
    /// The file changes the request would apply, from the item it names, so a
    /// client that was not sent that thread's items can show them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub changes: Vec<AskChange>,
    /// Present when this ask requests a masked secret via `request_ox_secret`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secret: Option<SecretPrompt>,
}
/// One file of the changes an approval request would apply.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct AskChange {
    pub path: String,
    pub diff: String,
}
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Timeline {
    pub items: Vec<TimelineItem>,
    pub detail: Value,
    /// How many items the host holds before `items`. A client fetches them a page at
    /// a time with `Action::ReadItems`. Always zero in the host's own copy.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub hidden: usize,
    /// What the host's copy was last compared with. Never sent.
    #[serde(skip)]
    #[cfg_attr(feature = "schema", schemars(skip))]
    pub synced: Synced,
}
/// The stamps of the transcript content a host timeline was built from, so the
/// next projection can tell what cannot have changed without comparing it. Zero
/// means unknown: a timeline read from the wire or from disk has no stamps. Two
/// timelines with the same content are equal whatever their stamps.
#[derive(Clone, Copy, Debug, Default)]
pub struct Synced {
    pub reviews: u64,
    pub items: u64,
    /// How many items of an archived source come before the thread's own.
    pub prior: usize,
}
impl PartialEq for Synced {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct TimelineItem {
    pub turn: String,
    pub id: String,
    pub role: String,
    pub text: String,
    pub revision: u64,
    pub detail: Value,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Change {
    Notification {
        thread: String,
        title: String,
        event: NotificationKind,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        goal_reached: bool,
        /// One bounded line saying what the alert is about: the request, the
        /// question, the error, or the end of the reply. Empty when the host has
        /// nothing to say. Phone push payloads never carry it.
        #[serde(default, skip_serializing_if = "String::is_empty")]
        detail: String,
        /// The approval this alert is about, when the host proved its pair. The
        /// alert answers exactly this request; it carries no token.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        approval: Option<ApprovalRef>,
    },
    Session {
        session: SessionView,
    },
    Sessions {
        sessions: Vec<SessionView>,
    },
    Asks {
        asks: Vec<AskView>,
    },
    Transcript {
        thread: String,
        timeline: Timeline,
    },
    /// Items the client has not been sent, in order after everything it holds.
    Items {
        thread: String,
        items: Vec<TimelineItem>,
    },
    /// New content for items the host sent before. A client that does not hold one
    /// (it lies before the tail the client was sent) ignores it.
    Revised {
        thread: String,
        items: Vec<TimelineItem>,
    },
    /// More text for an item the client already has.
    Append {
        thread: String,
        turn: String,
        id: String,
        text: String,
        revision: u64,
        #[serde(default, skip_serializing_if = "AppendTarget::is_reply")]
        target: AppendTarget,
    },
    /// Items the host just put in front of all it holds for this thread, oldest
    /// first. Only a client that holds the thread from its first item applies them.
    Earlier {
        thread: String,
        items: Vec<TimelineItem>,
    },
    /// Sent to one client in answer to `Action::ReadItems` with an item: the page of
    /// items before it, oldest first, and how many the host still holds before those.
    Older {
        thread: String,
        items: Vec<TimelineItem>,
        hidden: usize,
    },
    /// A merge patch ([`patch`]) of the thread's detail.
    TimelineState {
        thread: String,
        detail: Value,
    },
    /// The scope's connection and capabilities, and a merge patch ([`patch`]) of its
    /// detail.
    State {
        connection: String,
        capabilities: Vec<String>,
        detail: Value,
    },
    Retired {
        thread: String,
    },
}

/// What an [`Change::Append`] extends.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum AppendTarget {
    /// The text of an assistant message.
    #[default]
    Reply,
    /// What a running command has printed.
    Output,
    /// The text of a streamed plan.
    Plan,
    /// The streamed output of a file change.
    File,
    /// The current summary part of a thinking block.
    Thinking,
}
impl AppendTarget {
    fn is_reply(&self) -> bool {
        *self == Self::Reply
    }
}
fn is_zero(n: &usize) -> bool {
    *n == 0
}

/// The approval an alert answers: the host's request id and the exact decision
/// indices it proved. The approval token is never sent in a notification; a
/// client fetches it from the catalog when the user presses a button.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ApprovalRef {
    pub id: RequestId,
    pub decisions: crate::asks::LockScreenDecisions,
    /// The opaque reference of the token the host minted for this ask generation
    /// (`ox_host_web::approval_ref::ask_ref`). It is never the token itself. The
    /// host fills it before it sends the notification; the projection that builds
    /// the notification does not know tokens and leaves it empty. A client that
    /// finds it empty or malformed shows the alert without buttons.
    #[serde(default)]
    pub reference: String,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum NotificationKind {
    Finished,
    Failed,
    Approval,
    Question,
}

#[cfg(test)]
#[test]
fn a_fleet_summary_needs_a_host_of_its_version_and_says_which_side_to_update() {
    let summary = Client::FleetSummary { id: "f".into() };
    assert!(summary.supported_by(FLEET_SUMMARY_VERSION));
    assert!(!summary.supported_by(FLEET_SUMMARY_VERSION - 1));
    // A phone that reads an older host's hello tells the person to update the host.
    assert!(version_mismatch(FLEET_SUMMARY_VERSION - 1, VERSION).contains("ox host restart"));
    let reply = Server::FleetSummary {
        id: "f".into(),
        summary: FleetSummary::default(),
    };
    assert_eq!(
        serde_json::to_string(&reply).unwrap(),
        r#"{"type":"fleet_summary","id":"f","summary":{"activity":{"approvals":0,"running":0}}}"#
    );
}

#[cfg(test)]
#[test]
fn detail_is_additive_to_the_notification_change() {
    let legacy = serde_json::json!({"kind":"notification","thread":"t","title":"Example","event":"approval"});
    let parsed: Change = serde_json::from_value(legacy.clone()).unwrap();
    assert!(matches!(&parsed, Change::Notification { detail, .. } if detail.is_empty()));
    assert_eq!(serde_json::to_value(parsed).unwrap(), legacy);
    let next = serde_json::to_value(Change::Notification {
        thread: "t".into(),
        title: "Example".into(),
        event: NotificationKind::Approval,
        goal_reached: false,
        detail: "Run cargo test".into(),
        approval: None,
    })
    .unwrap();
    assert_eq!(next["detail"], "Run cargo test");
    assert!(next.get("goal_reached").is_none());
}

#[cfg(test)]
#[test]
fn approval_is_additive_to_the_notification_change() {
    let legacy = serde_json::json!({"kind":"notification","thread":"t","title":"Example","event":"approval"});
    let parsed: Change = serde_json::from_value(legacy.clone()).unwrap();
    assert!(matches!(
        &parsed,
        Change::Notification { approval: None, .. }
    ));
    assert_eq!(serde_json::to_value(parsed).unwrap(), legacy);
    let next = serde_json::to_value(Change::Notification {
        thread: "t".into(),
        title: "Example".into(),
        event: NotificationKind::Approval,
        goal_reached: false,
        detail: String::new(),
        approval: Some(ApprovalRef {
            id: RequestId::Number(7),
            decisions: crate::asks::LockScreenDecisions {
                allow_once: 0,
                deny: 1,
            },
            reference: "r".repeat(43),
        }),
    })
    .unwrap();
    assert_eq!(
        next["approval"],
        serde_json::json!({
            "id": 7,
            "decisions": {"allow_once": 0, "deny": 1},
            "reference": "r".repeat(43)
        })
    );
    // An older host sends no reference: the alert still parses, with none.
    let older = serde_json::json!({
        "kind": "notification", "thread": "t", "title": "Example", "event": "approval",
        "approval": {"id": 7, "decisions": {"allow_once": 0, "deny": 1}}
    });
    let Change::Notification { approval, .. } = serde_json::from_value(older).unwrap() else {
        panic!("expected a notification");
    };
    assert_eq!(approval.unwrap().reference, "");
    assert!(
        !next.to_string().contains("token"),
        "a notification never carries an approval token: {next}"
    );
    let back: Change = serde_json::from_value(next).unwrap();
    assert!(matches!(
        back,
        Change::Notification {
            approval: Some(_),
            ..
        }
    ));
}

#[cfg(test)]
#[test]
fn held_for_parent_is_additive_to_the_v1_ask() {
    #[derive(Deserialize)]
    struct LegacyAsk {
        token: String,
    }
    let legacy = serde_json::json!({
        "id": 1,
        "token": "0a",
        "thread": "t",
        "turn": null,
        "item": null,
        "choice_details": [null, null],
        "title": "Run command",
        "detail": "cargo test",
        "choices": ["Allow", "Decline"],
        "questions": [],
    });
    let parsed: AskView = serde_json::from_value(legacy.clone()).unwrap();
    assert!(!parsed.held_for_parent);
    assert_eq!(serde_json::to_value(&parsed).unwrap(), legacy);
    let mut held = parsed.clone();
    held.held_for_parent = true;
    let next = serde_json::to_value(&held).unwrap();
    assert_eq!(next["held_for_parent"], true);
    let LegacyAsk { token } = serde_json::from_value(next).unwrap();
    assert_eq!(token, "0a");
}

#[cfg(test)]
#[test]
fn goal_reached_is_additive_to_the_v1_finished_notification() {
    #[derive(Deserialize)]
    #[serde(tag = "kind", rename_all = "snake_case")]
    enum LegacyChange {
        Notification {
            thread: String,
            title: String,
            event: NotificationKind,
        },
    }
    let legacy = serde_json::json!({"kind":"notification","thread":"t","title":"Example","event":"finished"});
    let parsed: Change = serde_json::from_value(legacy.clone()).unwrap();
    assert!(matches!(
        parsed,
        Change::Notification {
            goal_reached: false,
            ..
        }
    ));
    assert_eq!(serde_json::to_value(parsed).unwrap(), legacy);
    let next = serde_json::to_value(Change::Notification {
        thread: "t".into(),
        title: "Example".into(),
        event: NotificationKind::Finished,
        goal_reached: true,
        detail: String::new(),
        approval: None,
    })
    .unwrap();
    assert_eq!(next["goal_reached"], true);
    let LegacyChange::Notification {
        thread,
        title,
        event,
    } = serde_json::from_value(next).unwrap();
    assert_eq!(
        (thread.as_str(), title.as_str(), event),
        ("t", "Example", NotificationKind::Finished)
    );
}

pub mod history_stream;

use std::io;
const MAX_FRAME: u64 = 64 * 1024 * 1024;

pub fn write_frame(out: &mut impl std::io::Write, request: &Client) -> io::Result<()> {
    if matches!(request, Client::SubmitSecret { .. }) {
        let mut buf = crate::asks::ZeroizingBytes(serde_json::to_vec(request)?);
        buf.0.push(b'\n');
        out.write_all(&buf)?;
        return out.flush();
    }
    serde_json::to_writer(&mut *out, request)?;
    out.write_all(b"\n")?;
    out.flush()
}
pub fn read_frame(input: &mut impl std::io::BufRead) -> io::Result<Server> {
    let first = loop {
        match input.fill_buf() {
            Ok(buf) => break buf.first().copied(),
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(err),
        }
    };
    if first == Some(history_stream::MARKER) {
        return history_stream::read(input);
    }
    read_local_frame(&mut std::io::Read::take(input, MAX_FRAME))
}

// The same-user desktop replica reads authoritative snapshots assembled by its
// local host. A long transcript can exceed the remote transport's frame limit.
pub(crate) fn read_local_frame(input: &mut impl std::io::BufRead) -> io::Result<Server> {
    let mut bytes = Vec::new();
    let n = input.read_until(b'\n', &mut bytes)?;
    if n == 0 {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "Session host disconnected",
        ));
    }
    if bytes.last() != Some(&b'\n') {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Incomplete or oversized host frame",
        ));
    }
    serde_json::from_slice(&bytes).map_err(|error| {
        // A host older than `COMPACT_ROUTES_VERSION` sends a plain route list in
        // its hello. Report it as the version mismatch it is, so a client shows
        // "needs update", not "offline".
        if error.to_string().contains(route_sets::OLDER_HOST) {
            io::Error::new(io::ErrorKind::Unsupported, route_sets::OLDER_HOST)
        } else {
            error.into()
        }
    })
}

#[cfg(test)]
#[test]
fn only_the_local_replica_can_read_frames_over_the_remote_limit() {
    use std::io::{BufReader, Read};

    let input = || {
        let mut frames = serde_json::to_vec(&Server::Snapshot {
            cursor: Cursor {
                epoch: "test".into(),
                seq: 1,
            },
            scopes: vec![],
        })
        .unwrap();
        frames.extend_from_slice(b"\n{\"type\":\"ack\",\"id\":\"next\"}\n");
        BufReader::new(
            std::io::repeat(b' ')
                .take(MAX_FRAME)
                .chain(std::io::Cursor::new(frames)),
        )
    };
    assert_eq!(
        read_frame(&mut input()).unwrap_err().kind(),
        io::ErrorKind::InvalidData
    );
    let mut input = input();
    assert!(matches!(
        read_local_frame(&mut input).unwrap(),
        Server::Snapshot { cursor, .. } if cursor.seq == 1
    ));
    assert!(matches!(
        read_local_frame(&mut input).unwrap(),
        Server::Ack { id } if id == "next"
    ));
}

#[cfg(test)]
#[test]
fn read_frame_retries_interrupted_fill_buf() {
    use std::io::{BufRead, Read};

    struct InterruptingBuf {
        interrupts_left: usize,
        inner: std::io::Cursor<&'static [u8]>,
    }

    impl Read for InterruptingBuf {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            self.inner.read(buf)
        }
    }

    impl BufRead for InterruptingBuf {
        fn fill_buf(&mut self) -> io::Result<&[u8]> {
            if self.interrupts_left > 0 {
                self.interrupts_left -= 1;
                return Err(io::Error::new(
                    io::ErrorKind::Interrupted,
                    "Interrupted system call",
                ));
            }
            self.inner.fill_buf()
        }

        fn consume(&mut self, amt: usize) {
            self.inner.consume(amt);
        }
    }

    let mut reader = InterruptingBuf {
        interrupts_left: 2,
        inner: std::io::Cursor::new(b"{\"type\":\"ack\",\"id\":\"after-eintr\"}\n"),
    };
    assert!(matches!(
        read_frame(&mut reader).unwrap(),
        Server::Ack { id } if id == "after-eintr"
    ));
    assert_eq!(reader.interrupts_left, 0);
}

#[cfg(test)]
mod folder_name_tests {
    use super::folder_name_error;

    #[test]
    fn a_folder_name_names_one_folder_directly_inside_the_parent() {
        for ok in [
            "fresh",
            "  my project  ",
            "v1..2",
            ".config",
            "ünïcode 名前",
        ] {
            assert_eq!(folder_name_error(ok), None, "{ok:?}");
        }
        for (bad, why) in [
            ("", "Enter a folder name."),
            ("   ", "Enter a folder name."),
            (".", "A folder cannot be named . or .."),
            (" .. ", "A folder cannot be named . or .."),
            ("../escape", "A folder name cannot contain / or \\."),
            ("a/b", "A folder name cannot contain / or \\."),
            ("a\\b", "A folder name cannot contain / or \\."),
            ("/abs", "A folder name cannot contain / or \\."),
            (
                "tab\there",
                "A folder name cannot contain control characters.",
            ),
            ("nul\0", "A folder name cannot contain control characters."),
        ] {
            assert_eq!(folder_name_error(bad), Some(why), "{bad:?}");
        }
        assert_eq!(folder_name_error(&"a".repeat(255)), None);
        assert!(folder_name_error(&"a".repeat(256)).is_some());
    }
}

#[cfg(test)]
mod project_discovery_tests {
    use super::*;
    #[test]
    fn ordinary_discovery_preserves_the_v1_wire_format() {
        let frame = serde_json::json!({"type":"discover","id":"sessions"});
        let client: Client = serde_json::from_value(frame.clone()).unwrap();
        assert!(matches!(client, Client::Discover { projects: None, .. }));
        assert_eq!(serde_json::to_value(client).unwrap(), frame);
        let end = serde_json::json!({"type":"discovered_end","id":"sessions","errors":[]});
        let reply: Server = serde_json::from_value(end.clone()).unwrap();
        assert!(matches!(
            reply,
            Server::DiscoveredEnd {
                directory: None,
                ..
            }
        ));
        assert_eq!(serde_json::to_value(reply).unwrap(), end);
    }

    #[test]
    fn a_directory_without_projects_keeps_the_earlier_shape() {
        let old = serde_json::json!({"checkouts":[{"path":"/w/ox","repository":"abc"}],"routes":{"aliases":[],"runtimes":[]}});
        let directory: ProjectDirectory = serde_json::from_value(old.clone()).unwrap();
        assert!(directory.projects.is_empty());
        assert_eq!(serde_json::to_value(&directory).unwrap(), old);
    }

    #[test]
    fn a_directory_lists_defined_projects() {
        let frame = serde_json::json!({
            "checkouts": [],
            "routes": {"aliases": [], "runtimes": []},
            "projects": [{
                "id": "p1",
                "name": "OX",
                "repository": "github.com/oxstack/ox",
                "repository_id": "abc",
                "folders": ["/w/ox"],
                "pinned_at": 1700000000000u64,
                "workers": {"future_rule": [1, 2]}
            }, {"id": "p2", "name": "Notes", "folders": ["/w/notes", "/w/more"]}]
        });
        let directory: ProjectDirectory = serde_json::from_value(frame.clone()).unwrap();
        let [ox, notes] = directory.projects.as_slice() else {
            panic!("two projects");
        };
        assert_eq!(ox.pinned_at, Some(1_700_000_000_000));
        assert_eq!(
            ox.workers.as_ref().unwrap().extra["future_rule"],
            serde_json::json!([1, 2])
        );
        assert_eq!(notes.repository, None);
        assert_eq!(notes.workers, None);
        assert_eq!(serde_json::to_value(&directory).unwrap(), frame);
    }

    #[test]
    fn project_worker_rules_default_to_nothing_and_keep_unknown_fields() {
        let none: ProjectWorkers = serde_json::from_value(serde_json::json!({})).unwrap();
        assert_eq!(none, ProjectWorkers::default());
        assert_eq!(serde_json::to_value(&none).unwrap(), serde_json::json!({}));
        let project: Project =
            serde_json::from_value(serde_json::json!({"id":"p","name":"OX","folders":["/w"]}))
                .unwrap();
        assert_eq!(
            (project.workers, project.yolo_grant_folders.len()),
            (None, 0)
        );
        let full = serde_json::json!({
            "placement": {"default": "big", "os": "linux", "named": {"gpu": "label:gpu"}},
            "results": "tailnet",
            "result_max_age_days": 3,
            "default_route": {"runtime": "codex", "billing": "subscription"},
            "default_max_minutes": 60,
            "allowed_routes": [{"runtime": "claude", "billing": {"api": "sonnet"}}],
            "max_permission": "classifier",
            "max_per_parent": 2,
            "approvals": "operator",
            "yolo_grant": false,
            "from_a_newer_ox": {"x": [1]}
        });
        let parsed: ProjectWorkers = serde_json::from_value(full.clone()).unwrap();
        assert_eq!(parsed.extra.len(), 1);
        assert_eq!(parsed.max_permission, Some(crate::modes::Level::Classifier));
        assert_eq!(serde_json::to_value(&parsed).unwrap(), full);
        assert!(crate::projects::validate_workers(&parsed).is_ok());
    }

    #[test]
    fn direct_results_keep_the_wire_name_the_previous_release_reads() {
        // Clients and hosts of the previous release only know "tailnet".
        assert_eq!(
            serde_json::to_value(ProjectResults::Direct).unwrap(),
            serde_json::json!("tailnet")
        );
        for name in ["tailnet", "direct"] {
            let read: ProjectResults = serde_json::from_value(serde_json::json!(name)).unwrap();
            assert_eq!(read, ProjectResults::Direct);
        }
        assert_eq!(ProjectResults::Direct.name(), "direct");
    }

    #[test]
    fn project_edits_have_a_stable_wire_format() {
        let cases = [
            serde_json::json!({"type":"edit_project","id":"e1","edit":{"type":"create","name":"OX","folders":["/w/ox"]}}),
            serde_json::json!({"type":"edit_project","id":"e2","edit":{"type":"create","name":"OX","repository":"oxstack/ox","folders":["/w/ox","/w/ox-docs"]}}),
            serde_json::json!({"type":"edit_project","id":"e3","edit":{"type":"update","project":"p1","name":"Renamed"}}),
            serde_json::json!({"type":"edit_project","id":"e4","edit":{"type":"update","project":"p1","repository":null}}),
            serde_json::json!({"type":"edit_project","id":"e5","edit":{"type":"update","project":"p1","repository":"github.com/a/b","folders":["/w/b"],"workers":{"x":true}}}),
            serde_json::json!({"type":"edit_project","id":"e6","edit":{"type":"pin","project":"p1","pinned":true}}),
            serde_json::json!({"type":"edit_project","id":"e7","edit":{"type":"delete","project":"p1"}}),
        ];
        for frame in cases {
            let client: Client = serde_json::from_value(frame.clone()).unwrap();
            assert!(client.supported_by(MIN_VERSION));
            assert_eq!(serde_json::to_value(&client).unwrap(), frame);
        }
        let Client::EditProject {
            edit: ProjectEdit::Update { repository, .. },
            ..
        } = serde_json::from_value(serde_json::json!({"type":"edit_project","id":"e","edit":{"type":"update","project":"p1"}})).unwrap()
        else {
            panic!("update");
        };
        assert_eq!(repository, None, "a missing repository is left unchanged");
        let Client::EditProject {
            edit: ProjectEdit::Update { repository, .. },
            ..
        } = serde_json::from_value(serde_json::json!({"type":"edit_project","id":"e","edit":{"type":"update","project":"p1","repository":null}})).unwrap()
        else {
            panic!("update");
        };
        assert_eq!(repository, Some(None), "null clears the repository");
        assert!(
            serde_json::from_value::<Client>(serde_json::json!({"type":"edit_project","id":"e","edit":{"type":"delete","project":"p1","files":true}}))
                .is_err(),
            "an edit this host cannot carry out is refused, not half applied"
        );
        let reply = serde_json::json!({"type":"projects","id":"e1","project":"p1","projects":[{"id":"p1","name":"OX","folders":["/w/ox"]}]});
        let parsed: Server = serde_json::from_value(reply.clone()).unwrap();
        assert!(
            matches!(&parsed, Server::Projects { project: Some(p), projects, .. } if p == "p1" && projects.len() == 1)
        );
        assert_eq!(serde_json::to_value(parsed).unwrap(), reply);
        let repair = serde_json::json!({"type":"edit_project","id":"r1","edit":{"type":"repair"}});
        let client: Client = serde_json::from_value(repair.clone()).unwrap();
        assert!(matches!(
            &client,
            Client::EditProject {
                edit: ProjectEdit::Repair {},
                ..
            }
        ));
        assert_eq!(serde_json::to_value(&client).unwrap(), repair);
        let repaired = serde_json::json!({"type":"projects","id":"r1","projects":[],"notes":["OX kept the unreadable projects file as /s/projects.json.broken-1."]});
        let parsed: Server = serde_json::from_value(repaired.clone()).unwrap();
        assert!(matches!(&parsed, Server::Projects { notes, .. } if notes.len() == 1));
        assert_eq!(serde_json::to_value(parsed).unwrap(), repaired);
        let broken = serde_json::json!({"checkouts":[],"routes":{"aliases":[],"runtimes":[]},"projects_error":"OX cannot read it."});
        let directory: ProjectDirectory = serde_json::from_value(broken.clone()).unwrap();
        assert_eq!(
            directory.projects_error.as_deref(),
            Some("OX cannot read it.")
        );
        assert_eq!(serde_json::to_value(&directory).unwrap(), broken);
        let scratch = serde_json::json!({"type":"new_scratch","id":"s1"});
        let client: Client = serde_json::from_value(scratch.clone()).unwrap();
        assert!(client.supported_by(MIN_VERSION));
        assert_eq!(serde_json::to_value(&client).unwrap(), scratch);
        let made =
            serde_json::json!({"type":"scratch","id":"s1","path":"/d/scratch/2026-11-30-0a1b2c3d"});
        let parsed: Server = serde_json::from_value(made.clone()).unwrap();
        assert!(matches!(&parsed, Server::Scratch { id, .. } if id == "s1"));
        assert_eq!(serde_json::to_value(parsed).unwrap(), made);
        let deleted = serde_json::json!({"type":"projects","id":"e7","projects":[]});
        let parsed: Server = serde_json::from_value(deleted.clone()).unwrap();
        assert_eq!(serde_json::to_value(parsed).unwrap(), deleted);
    }

    #[test]
    fn the_new_thread_route_is_an_edit_a_listing_field_and_a_reply_field() {
        let set = serde_json::json!({"type":"edit_project","id":"n1","revision":3,"edit":{"type":"new_thread_route","route":{"runtime":"claude","billing":{"api":"fixture/demo"}}}});
        let client: Client = serde_json::from_value(set.clone()).unwrap();
        let Client::EditProject {
            edit: ProjectEdit::NewThreadRoute { route: Some(route) },
            revision: Some(3),
            ..
        } = &client
        else {
            panic!("{client:?}");
        };
        assert_eq!(
            route,
            &crate::runtime::Runtime::Claude.route(Some("fixture/demo".into()))
        );
        assert!(client.supported_by(MIN_VERSION));
        assert_eq!(serde_json::to_value(&client).unwrap(), set);
        // Clearing says so: the frame carries `route: null`, and a missing route reads
        // the same way.
        let unset = serde_json::json!({"type":"edit_project","id":"n2","edit":{"type":"new_thread_route","route":null}});
        let client: Client = serde_json::from_value(unset.clone()).unwrap();
        assert!(matches!(
            client,
            Client::EditProject {
                edit: ProjectEdit::NewThreadRoute { route: None },
                ..
            }
        ));
        assert_eq!(serde_json::to_value(&client).unwrap(), unset);
        let bare: Client = serde_json::from_value(
            serde_json::json!({"type":"edit_project","id":"n3","edit":{"type":"new_thread_route"}}),
        )
        .unwrap();
        assert!(matches!(
            bare,
            Client::EditProject {
                edit: ProjectEdit::NewThreadRoute { route: None },
                ..
            }
        ));
        assert!(
            serde_json::from_value::<Client>(serde_json::json!({"type":"edit_project","id":"n4","edit":{"type":"new_thread_route","route":null,"project":"p1"}})).is_err(),
            "an unknown field is refused"
        );

        let listing = serde_json::json!({"checkouts":[],"routes":{"aliases":[],"runtimes":[{"runtime":"codex","subscription":true}]},"projects_revision":3,"new_thread_route":{"runtime":"codex","billing":"subscription"}});
        let directory: ProjectDirectory = serde_json::from_value(listing.clone()).unwrap();
        assert_eq!(
            directory.new_thread_route,
            Some(crate::runtime::Route::CODEX_SUBSCRIPTION)
        );
        assert_eq!(serde_json::to_value(&directory).unwrap(), listing);
        let none: ProjectDirectory = serde_json::from_value(
            serde_json::json!({"checkouts":[],"routes":{"aliases":[],"runtimes":[]}}),
        )
        .unwrap();
        assert_eq!(
            none.new_thread_route, None,
            "absent on older hosts and when unset"
        );

        let reply = serde_json::json!({"type":"projects","id":"n1","projects":[],"revision":4,"new_thread_route":{"runtime":"antigravity","billing":"subscription"}});
        let parsed: Server = serde_json::from_value(reply.clone()).unwrap();
        assert!(matches!(
            &parsed,
            Server::Projects { new_thread_route: Some(r), .. } if r.runtime == crate::runtime::Runtime::Antigravity
        ));
        assert_eq!(serde_json::to_value(parsed).unwrap(), reply);
    }

    #[test]
    fn an_ask_lock_screen_pair_is_omitted_when_absent_and_read_when_present() {
        let view = AskView {
            changes: Vec::new(),
            command: None,
            id: RequestId::Number(1),
            token: "t".into(),
            thread: None,
            turn: None,
            item: None,
            choice_details: Vec::new(),
            title: "Run command".into(),
            detail: String::new(),
            choices: vec!["Allow once".into(), "Deny".into()],
            questions: Vec::new(),
            lock_screen: None,
            held_for_parent: false,
            secret: None,
        };
        let old = serde_json::to_value(&view).unwrap();
        assert!(
            old.get("lock_screen").is_none(),
            "an absent pair keeps the earlier wire shape"
        );
        let parsed: AskView = serde_json::from_value(old).unwrap();
        assert_eq!(parsed.lock_screen, None);

        let mut with_pair = serde_json::to_value(&view).unwrap();
        with_pair["lock_screen"] = serde_json::json!({"allow_once":0,"deny":1});
        let parsed: AskView = serde_json::from_value(with_pair).unwrap();
        assert_eq!(
            parsed.lock_screen,
            Some(crate::asks::LockScreenDecisions {
                allow_once: 0,
                deny: 1,
            })
        );
    }
}

#[test]
fn strict_legacy_hello_and_optional_client_capabilities() {
    assert_eq!((MIN_VERSION, VERSION), (12, 13));
    assert_eq!(negotiate(11), None);
    assert_eq!(negotiate(12), Some(12));
    assert_eq!(negotiate(17), Some(13));
    let mut bytes = vec![];
    write_frame(&mut bytes, &Client::Hello { version: VERSION }).unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&bytes).unwrap(),
        serde_json::json!({"type":"hello","version":13})
    );
    assert!(
        serde_json::from_value::<Client>(
            serde_json::json!({"type":"hello","version":13,"capabilities":[]})
        )
        .is_err()
    );
    for (version, offers) in [
        (12, vec![CLIENT_CAPABILITIES.into()]),
        (13, vec!["future".into()]),
        (13, vec![]),
        (17, vec![CLIENT_CAPABILITIES.into()]),
    ] {
        bytes.clear();
        declare_capabilities(&mut bytes, version, &offers).unwrap();
        assert!(bytes.is_empty());
    }
    let frame = serde_json::from_value::<Client>(
        serde_json::json!({"type":"capabilities","capabilities":["z","a","z"]}),
    )
    .unwrap();
    assert!(!frame.supported_by(12));
    assert!(frame.supported_by(13));
    assert_eq!(
        serde_json::to_value(frame).unwrap()["capabilities"],
        serde_json::json!(["a", "z"])
    );
}
