//! In-memory presentation state for a subscribed client. Native I/O exists only
//! on the publishing store. The caller provides one ordered, nonblocking writer.
mod resume;
mod review;
pub use review::ReviewTools;
#[cfg(unix)]
mod transport;
pub(in crate::store) use resume::KeptThread;
#[cfg(unix)]
pub use transport::ReplicaTransport;

use super::*;
use crate::{
    actions::{Action, Effect},
    asks::Decision,
    host_protocol::{Change, ScopeState, Server, SessionResult, SessionView, TimelineItem, patch},
    runtime::{Access, RequestId, Route},
    slash::Capabilities,
    transcript::item::Item,
};
use serde::de::DeserializeOwned;
use serde_json::Value;
type Writer = Box<dyn Fn(Action, Option<String>) -> io::Result<String> + Send + Sync>;
type OutboxWriter = Box<dyn Fn(String, Action) -> io::Result<()> + Send + Sync>;
type SecretWriter = Box<
    dyn Fn(RequestId, String, Option<crate::asks::SecretString>) -> io::Result<String>
        + Send
        + Sync,
>;
pub struct Remote {
    review_routes: Vec<Route>,
    reviews: HashMap<String, ReviewTools>,
    writer: Writer,
    outbox_writer: Option<OutboxWriter>,
    secret_writer: Option<SecretWriter>,
    prepared: Option<String>,
    dedupe: bool,
    checkpoints: HashMap<String, Vec<(String, String)>>,
    pub(super) scope_caps: Vec<String>,
    caps: HashMap<String, Vec<String>>,
    tokens: HashMap<RequestId, String>,
    /// In-flight ask answers keyed by ask `RequestId`, storing `(ask_token, receipt_id)`.
    answering_asks: HashMap<RequestId, (String, String)>,
    /// The file changes each ask would apply, as the host sent them.
    pub(super) ask_changes: HashMap<RequestId, Vec<crate::host_protocol::AskChange>>,
    /// Page requests in flight, by request ID, to the thread they page.
    paging: HashMap<String, String>,
    pub(super) routes: HashMap<String, Route>,
    pub(super) access: HashMap<String, Access>,
    /// The mode a saved session will resume in, published by the host before
    /// `access` is confirmed (Claude and moved history).
    pub(super) resume_access: HashMap<String, Access>,
    /// The modes the host negotiated for one live session (Antigravity).
    pub(super) access_choices: HashMap<String, Vec<Access>>,
    /// The effective next mode the host last published in its scope detail.
    /// `Some(None)` is the host's "none"; `None` until the host published one.
    pub(super) next_access: Option<Option<Access>>,
    /// The scope's detail, with every merge patch the host sent applied.
    pub(super) detail: Value,
    pub(super) changing: HashSet<String>,
    pub(super) unconfirmed_options: HashMap<String, String>,
    pub(super) commands: HashMap<String, Capabilities>,
    pub(super) sending: HashSet<String>,
    pub(super) schema: bool,
    pub(super) options: HashMap<String, routes_thread::Options>,
    pub(super) draft_access: Option<Access>,
    /// The newest host draft restore applied per session.
    restored_seen: HashMap<String, String>,
    /// Submitted input awaiting its host acknowledgement or Antigravity image result.
    queue_receipts: HashMap<String, (String, QueueReceipt)>,
    pending: HashMap<String, PendingInput>,
    /// Input a replacement replica got back from its predecessor because the host never
    /// acknowledged it. The host may still have received it, so it waits in the composer
    /// until the transcript shows it (then it is cleared) and is never sent again for
    /// the user.
    unconfirmed: Vec<Unconfirmed>,
    /// Says that input came back unconfirmed, until this connection's first
    /// snapshot: that replaces `notice` with the host's own.
    restored_notice: Option<&'static str>,
    pub(super) origins: HashMap<String, crate::origin::Origin>,
    /// The runtime-confirmed model each session answered with, when the host has
    /// observed one. Kept apart from the origin stamp, which records what was
    /// requested before the first turn.
    /// Host marks on a session: handoffs from it and its YOLO grant.
    pub(super) marks: HashMap<String, Value>,
    results: HashMap<String, SessionResult>,
    /// The request that opens the session this client is waiting for. Only its
    /// own `Opened` selects, and only its own `Error` stops the wait.
    pub(super) await_new: Option<String>,
    shared_restore_refused: bool,
    /// The turn each Stop was sent for and its request, until that turn ends
    /// or the host refuses the request.
    stopping: HashMap<String, StopRequest>,
    /// Rows the catalog held before a fresh snapshot replaced it, and the
    /// loaded length at the last page request made to get back to them.
    pub(super) restore: Option<(usize, Option<usize>)>,
    resume: resume::Resume,
    pub(super) git_diff_scopes: bool,
    pub(super) session_git_diff_scopes: HashMap<String, bool>,
    pub(super) git_diff: Option<GitDiffState>,
    pub(super) pr_watch: bool,
    pub(super) session_pr_watch: HashMap<String, bool>,
    pub(super) project_actions: bool,
    pub(super) transcript_search: bool,
    pub(super) quota_resume: bool,
    pub(super) session_quota_resume: HashMap<String, bool>,
    pub(super) execution_planner: bool,
    pub(super) session_execution_planner: HashMap<String, bool>,
    pub(super) memory_freshness: bool,
    pub(super) session_memory_freshness: HashMap<String, bool>,
    pub(super) portable_task: bool,
    pub(super) session_portable_task: HashMap<String, bool>,
    pub(super) execution_plan: Option<ExecutionPlanState>,
    pub(super) portable_preflight: Option<PortablePreflightState>,
}

/// Cached on-demand Execution Planner state for Desktop and Mobile.
#[derive(Clone, Debug)]
pub struct ExecutionPlanState {
    pub request_id: Option<String>,
    pub loading: bool,
    pub thread: Option<String>,
    pub plan: Option<crate::planner::ExecutionPlan>,
    pub error: Option<String>,
}

/// Cached on-demand Portable Task ("Continue elsewhere") preflight state for Desktop and Mobile.
#[derive(Clone, Debug)]
pub struct PortablePreflightState {
    pub request_id: Option<String>,
    pub loading: bool,
    pub thread: String,
    /// Exact `destination_host` sent in the request that produced (or is loading) this state.
    pub requested_destination: Option<String>,
    pub destination_host: Option<String>,
    pub target_route: Option<Route>,
    pub known_destinations: Vec<crate::portable_task::PortableTaskDestination>,
    pub last_request: Option<crate::portable_task::PortablePreflightRequest>,
    pub preflight: Option<crate::portable_task::PortableTaskPreflight>,
    pub error: Option<String>,
    pub last_memory_status: Option<String>,
}

impl PortablePreflightState {
    /// Return the completed preflight ONLY when it is not loading, has no error, and
    /// matches the complete request identity `(thread, selected_destination, target_route)`.
    pub fn ready_preflight(
        &self,
        thread: &str,
        selected_destination: Option<&str>,
        target_route: Option<&Route>,
    ) -> Option<&crate::portable_task::PortableTaskPreflight> {
        if self.loading
            || self.error.is_some()
            || self.thread != thread
            || self.target_route.as_ref() != target_route
        {
            return None;
        }
        let pf = self.preflight.as_ref()?;
        if pf.thread != thread {
            return None;
        }
        let destination_matches = match selected_destination {
            Some(dest) => {
                self.requested_destination.as_deref() == Some(dest)
                    && pf.destination_host.as_deref() == Some(dest)
            }
            None => self.requested_destination.is_none(),
        };
        destination_matches.then_some(pf)
    }

    /// Whether this cached preflight completed for the exact `(thread, destination, route)` tuple.
    pub fn matches_ready(
        &self,
        thread: &str,
        destination_host: Option<&str>,
        target_route: Option<&Route>,
    ) -> bool {
        self.ready_preflight(thread, destination_host, target_route)
            .is_some()
    }
}

/// Cached host-generated Git diff state for the open review workspace on Desktop and Mobile.
#[derive(Clone, Debug)]
pub struct GitDiffState {
    pub request_id: Option<String>,
    pub loading: bool,
    pub thread: Option<String>,
    pub request: crate::host_protocol::GitDiffScope,
    pub view: Option<crate::host_protocol::GitDiffView>,
    /// Stable `FileChange` items corresponding 1:1 with `view.files` so UI patchers
    /// retain `Arc<str>` pointer identity across render frames.
    pub changes: Vec<crate::transcript::item::FileChange>,
}
struct StopRequest {
    turn: String,
    request: String,
    /// The connection that carried it closed first, so nobody knows whether
    /// the host received it. It is never sent again for the user.
    lost: bool,
}

/// What became of a Stop for the turn that is running now.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StopState {
    /// Sent on the open connection. The turn has not ended yet.
    Sent,
    /// The connection dropped before the turn ended, and it is still running.
    Lost,
}

struct PendingInput {
    owner: Option<String>,
    draft: Option<compose::Draft>,
    seen: usize,
    /// The last item of the owner's transcript when it was sent.
    after: Option<crate::transcript::ItemKey>,
    acknowledged: bool,
}

const UNCONFIRMED_SEND: &str = "The connection dropped while sending. Your message is back in the composer; check the conversation before sending it again.";
/// There is no conversation to check for the first message of a new one.
const UNCONFIRMED_OPENING: &str = "The connection dropped while sending. It may have started a conversation: check Sessions before sending again.";
const UNCONFIRMED_ATTACHMENT: &str = "OX closed before the host confirmed your last message. Its text is back in the composer, but its attachments were not kept. Check the conversation before sending it again.";

/// A send whose delivery is unknown, in the form a client can keep on disk.
/// It holds what is needed to recognise the message if the host did take it.
#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct UnconfirmedSend {
    pub thread: Option<String>,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outbox: Option<Outbox>,
    /// Legacy records only kept the number of attachments.
    #[serde(default)]
    pub attachments: usize,
    /// Identical messages the conversation already held when it was sent.
    #[serde(default)]
    pub seen: usize,
    /// The last transcript item held when it was sent.
    #[serde(default)]
    pub after: Option<crate::transcript::ItemKey>,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Outbox {
    /// A negative receipt requires explicit retry, even after relaunch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rejection: Option<String>,
    pub request: String,
    /// A nonempty prompt ID identifies a follow-up.
    pub prompt: crate::mentions::QueuedPrompt,
}
impl Outbox {
    fn record(request: &str, prompt: crate::mentions::QueuedPrompt) -> Option<Self> {
        (request.starts_with("outbox-") || request.starts_with("uncertain-")).then(|| Self {
            rejection: None,
            request: request.into(),
            prompt,
        })
    }
}
enum QueueReceipt {
    Enqueue {
        prompt: crate::mentions::QueuedPrompt,
        seen: usize,
        after: Option<crate::transcript::ItemKey>,
    },
    Edit {
        text: String,
    },
}

struct Unconfirmed {
    rejection: Option<String>,
    request: String,
    owner: Option<String>,
    text: String,
    images: Vec<crate::mentions::ImageInput>,
    seen: usize,
    after: Option<crate::transcript::ItemKey>,
    queued: Option<crate::mentions::QueuedPrompt>,
}

fn queued_draft(prompt: &crate::mentions::QueuedPrompt) -> compose::Draft {
    let mut draft = compose::Draft::with_input(prompt.text.clone(), prompt.attachments.clone());
    draft.contexts.clone_from(&prompt.contexts);
    draft
}

impl Unconfirmed {
    fn composer_copy<'a>(&self, store: &'a Store) -> Option<&'a compose::Draft> {
        store
            .drafts
            .get(&self.owner)
            .filter(|d| d.rendered() == self.text && d.images == self.images)
    }
}

/// Local composer state that a client can keep while a scope is disconnected.
pub struct ReplicaDrafts {
    stashes: HashMap<Option<String>, Vec<compose::Draft>>,
    awaiting_image_results: HashMap<String, PendingInput>,
    drafts: HashMap<Option<String>, compose::Draft>,
    unconfirmed: Vec<Unconfirmed>,
    restored_seen: HashMap<String, String>,
    /// The notice for a send this copy put back in the composer.
    restored_pending: Option<&'static str>,
}
impl Remote {
    pub(super) fn can(&self, id: &str, cap: &str) -> bool {
        self.caps
            .get(id)
            .is_some_and(|c| c.iter().any(|v| v == cap))
    }
}
fn bits<T: DeserializeOwned>(value: &Value) -> Option<T> {
    T::deserialize(value).ok()
}
pub fn row(view: &SessionView) -> Option<ThreadRow> {
    let mut row: ThreadRow = bits(&view.detail["row"])?;
    if view.parent.is_some() || view.detail["origin"].is_object() {
        row.parent_thread_id.clone_from(&view.parent);
    }
    row.worker = view.detail["worker"] == true;
    row.generated_title = bits(&view.detail["generated"]);
    row.unread = view.detail["unread"] == true;
    row.activity_order = view.detail["order"]
        .as_str()
        .and_then(|s| s.parse().ok())
        .unwrap_or_default();
    Some(row)
}
fn lost_stops(stops: HashMap<String, StopRequest>) -> HashMap<String, StopRequest> {
    stops
        .into_iter()
        .map(|(thread, stop)| (thread, StopRequest { lost: true, ..stop }))
        .collect()
}
impl Remote {
    pub(super) fn has_pending(&self) -> bool {
        !self.pending.is_empty()
            || !self.queue_receipts.is_empty()
            || !self.sending.is_empty()
            || !self.answering_asks.is_empty()
            || !self.unconfirmed.is_empty()
    }
}

impl Store {
    pub fn remote_client(
        profile: Profile,
        send: impl Fn(Action, Option<String>) -> io::Result<String> + Send + Sync + 'static,
    ) -> Self {
        let remote = Remote {
            review_routes: vec![],
            writer: Box::new(send),
            outbox_writer: None,
            secret_writer: None,
            prepared: None,
            dedupe: false,
            reviews: Default::default(),
            checkpoints: Default::default(),
            scope_caps: vec![],
            caps: HashMap::new(),
            tokens: HashMap::new(),
            answering_asks: HashMap::new(),
            ask_changes: HashMap::new(),
            paging: HashMap::new(),
            routes: HashMap::new(),
            access: HashMap::new(),
            resume_access: HashMap::new(),
            access_choices: HashMap::new(),
            next_access: None,
            detail: Value::Null,
            commands: HashMap::new(),
            changing: HashSet::new(),
            unconfirmed_options: HashMap::new(),
            sending: HashSet::new(),
            schema: false,
            draft_access: None,
            restored_seen: HashMap::new(),
            options: HashMap::new(),
            await_new: None,
            shared_restore_refused: false,
            stopping: HashMap::new(),
            restore: None,
            queue_receipts: Default::default(),
            pending: HashMap::new(),
            unconfirmed: vec![],
            restored_notice: None,
            origins: HashMap::new(),
            marks: HashMap::new(),
            results: HashMap::new(),
            resume: Default::default(),
            git_diff_scopes: false,
            session_git_diff_scopes: HashMap::new(),
            git_diff: None,
            pr_watch: false,
            session_pr_watch: HashMap::new(),
            project_actions: false,
            transcript_search: false,
            quota_resume: false,
            session_quota_resume: HashMap::new(),
            execution_planner: false,
            session_execution_planner: HashMap::new(),
            memory_freshness: false,
            session_memory_freshness: HashMap::new(),
            portable_task: false,
            session_portable_task: HashMap::new(),
            execution_plan: None,
            portable_preflight: None,
        };
        Self::with_link(profile, Link::Host(Box::new(remote)))
    }
    /// Whether the owning OX session host generation for the selected session
    /// (or draft when no session is selected) supports `git_diff_scopes`.
    pub fn supports_git_diff_scopes(&self) -> bool {
        self.supports_git_diff_scopes_for(self.selected())
    }
    /// Whether the owning OX session host generation for `thread` (`None` for the
    /// draft composer) advertised `git_diff_scopes`.
    pub fn supports_git_diff_scopes_for(&self, thread: Option<&str>) -> bool {
        let Some(remote) = self.remote() else {
            return false;
        };
        match thread {
            Some(id) => remote
                .session_git_diff_scopes
                .get(id)
                .copied()
                .unwrap_or(remote.git_diff_scopes),
            None => remote
                .detail
                .get("git_diff_scopes")
                .and_then(Value::as_bool)
                .unwrap_or(remote.git_diff_scopes),
        }
    }
    pub fn set_git_diff_scopes(&mut self, supported: bool) {
        if let Link::Host(remote) = &mut self.link {
            remote.git_diff_scopes = supported;
        }
    }
    /// Latest host-generated Git diff state on this replica, if requested.
    pub fn git_diff_state(&self) -> Option<&GitDiffState> {
        self.remote()?.git_diff.as_ref()
    }
    /// Clear any cached host-generated Git diff (e.g. when closing the review workspace).
    pub fn clear_git_diff(&mut self) {
        if let Link::Host(remote) = &mut self.link
            && remote.git_diff.take().is_some()
        {
            self.changed.mark(Changed::GIT_DIFF);
        }
    }
    /// Request a host-generated Git diff for `thread` and `request`, retaining prior
    /// files when refreshing the exact same `(thread, request)` to prevent blanking.
    pub fn shared_restore_refused(&self) -> bool {
        self.remote().is_some_and(|r| r.shared_restore_refused)
            && self
                .notice()
                .is_some_and(|s| s.contains(crate::host_protocol::SHARED_CHECKOUT_WARNING))
    }
    pub fn checkpoints(&self, id: &str) -> &[(String, String)] {
        self.remote()
            .filter(|r| r.can(id, crate::host_protocol::TURN_CHECKPOINTS))
            .and_then(|r| r.checkpoints.get(id))
            .map_or(&[], Vec::as_slice)
    }
    pub fn request_git_diff(
        &mut self,
        thread: Option<String>,
        request: crate::host_protocol::GitDiffScope,
    ) -> io::Result<String> {
        if !self.supports_git_diff_scopes_for(thread.as_deref()) {
            return Err(io::Error::other(
                "This host does not advertise Git diff scopes yet.",
            ));
        }
        if let crate::host_protocol::GitDiffScope::Checkpoint { turn } = &request
            && !thread
                .as_ref()
                .is_some_and(|id| self.checkpoints(id).iter().any(|(t, _)| t == turn))
        {
            return Err(io::Error::other("Checkpoint unavailable on this host"));
        }
        if !request.is_valid() {
            return Err(io::Error::other(
                "Enter a valid Git branch or worker ID without leading dashes or '..'.",
            ));
        }
        let id = self.forward_id(Action::ReadGitDiff(thread.clone(), request.clone()))?;
        let remote = self.remote_mut();
        let same_target = remote
            .git_diff
            .as_ref()
            .is_some_and(|s| s.thread == thread && s.request == request);
        let (view, changes) = if same_target {
            let prev = remote.git_diff.take().unwrap();
            (prev.view, prev.changes)
        } else {
            (None, Vec::new())
        };
        remote.git_diff = Some(GitDiffState {
            request_id: Some(id.clone()),
            loading: true,
            thread,
            request,
            view,
            changes,
        });
        self.changed.mark(Changed::GIT_DIFF);
        Ok(id)
    }
    /// The host's immutable lineage stamp for a worker session or its fork.
    pub fn origin(&self, id: &str) -> Option<&crate::origin::Origin> {
        self.remote()?.origins.get(id)
    }
    /// The modes the host negotiated for one live session. An old host that
    /// publishes none stays closed rather than falling back to the runtime list.
    pub fn host_access_choices(&self, id: &str) -> Option<&[Access]> {
        self.remote()?.access_choices.get(id).map(Vec::as_slice)
    }
    pub fn last_result(&self, id: &str) -> Option<&SessionResult> {
        if let Some(remote) = self.remote() {
            remote.results.get(id)
        } else {
            self.transcript(id)?.last_result.as_ref()
        }
    }
    /// The model the runtime itself confirmed for a session, once it has answered.
    /// The launch stamp keeps the requested choice; this is what actually ran.
    pub fn actual_model(&self, id: &str) -> Option<&str> {
        self.session_mark(id, "worker_model")?["actual_model"].as_str()
    }
    /// A host mark on a session, such as `linked_workers` or `worker_model`.
    pub fn session_mark(&self, id: &str, key: &str) -> Option<&Value> {
        self.remote()?
            .marks
            .get(id)
            .and_then(|m| m.get(key))
            .filter(|v| !v.is_null())
    }
    pub fn set_wave2_capabilities(
        &mut self,
        pr_watch: bool,
        project_actions: bool,
        transcript_search: bool,
        quota_resume: bool,
    ) {
        if let Link::Host(remote) = &mut self.link {
            remote.pr_watch = pr_watch;
            remote.project_actions = project_actions;
            remote.transcript_search = transcript_search;
            remote.quota_resume = quota_resume;
        }
    }
    pub fn set_wave4_capabilities(
        &mut self,
        execution_planner: bool,
        memory_freshness: bool,
        portable_task: bool,
    ) {
        if let Link::Host(remote) = &mut self.link {
            remote.execution_planner = execution_planner;
            remote.memory_freshness = memory_freshness;
            remote.portable_task = portable_task;
        }
    }
    pub fn supports_execution_planner(&self) -> bool {
        self.supports_execution_planner_for(self.selected())
    }
    pub fn supports_execution_planner_for(&self, thread: Option<&str>) -> bool {
        let Some(remote) = self.remote() else {
            return false;
        };
        match thread {
            Some(id) => remote
                .session_execution_planner
                .get(id)
                .copied()
                .unwrap_or_else(|| {
                    remote.can(id, crate::host_protocol::EXECUTION_PLANNER_CAPABILITY)
                        || remote.execution_planner
                }),
            None => remote
                .detail
                .get("execution_planner")
                .and_then(Value::as_bool)
                .unwrap_or(remote.execution_planner),
        }
    }
    pub fn supports_memory_freshness(&self) -> bool {
        self.supports_memory_freshness_for(self.selected())
    }
    pub fn supports_memory_freshness_for(&self, thread: Option<&str>) -> bool {
        let Some(remote) = self.remote() else {
            return false;
        };
        match thread {
            Some(id) => remote
                .session_memory_freshness
                .get(id)
                .copied()
                .unwrap_or_else(|| {
                    remote.can(id, crate::host_protocol::MEMORY_FRESHNESS_CAPABILITY)
                        || remote.memory_freshness
                }),
            None => remote
                .detail
                .get("memory_freshness")
                .and_then(Value::as_bool)
                .unwrap_or(remote.memory_freshness),
        }
    }
    pub fn supports_portable_task_for(&self, thread: &str) -> bool {
        let Some(remote) = self.remote() else {
            return false;
        };
        remote
            .session_portable_task
            .get(thread)
            .copied()
            .unwrap_or_else(|| {
                remote.can(thread, crate::host_protocol::PORTABLE_TASK_CAPABILITY)
                    || remote.portable_task
            })
    }
    pub fn execution_plan_state(&self) -> Option<&ExecutionPlanState> {
        self.remote()?.execution_plan.as_ref()
    }
    pub fn clear_execution_plan(&mut self) {
        if let Link::Host(remote) = &mut self.link
            && remote.execution_plan.take().is_some()
        {
            self.changed.mark(Changed::PLANNER);
        }
    }
    pub fn request_execution_plan(
        &mut self,
        request: crate::planner::ExecutionPlanRequest,
    ) -> io::Result<String> {
        if !self.supports_execution_planner_for(request.thread.as_deref()) {
            return Err(io::Error::other(
                "Update OX on this host to use the Execution Planner.",
            ));
        }
        if !request.is_valid() {
            return Err(io::Error::other("Invalid execution plan request."));
        }
        let thread = request.thread.clone();
        let id = self.forward_id(Action::BuildExecutionPlan(request))?;
        let remote = self.remote_mut();
        let prev_plan = remote
            .execution_plan
            .as_ref()
            .filter(|s| s.thread == thread)
            .and_then(|s| s.plan.clone());
        remote.execution_plan = Some(ExecutionPlanState {
            request_id: Some(id.clone()),
            loading: true,
            thread,
            plan: prev_plan,
            error: None,
        });
        self.changed.mark(Changed::PLANNER);
        Ok(id)
    }
    pub fn portable_preflight_state(&self) -> Option<&PortablePreflightState> {
        self.remote()?.portable_preflight.as_ref()
    }
    pub fn clear_portable_preflight(&mut self) {
        if let Link::Host(remote) = &mut self.link
            && remote.portable_preflight.take().is_some()
        {
            self.changed.mark(Changed::PORTABLE_TASK);
        }
    }
    pub fn request_portable_preflight(
        &mut self,
        request: crate::portable_task::PortablePreflightRequest,
    ) -> io::Result<String> {
        if !self.supports_portable_task_for(&request.thread) {
            return Err(io::Error::other(
                "Update OX on this host to inspect portable tasks.",
            ));
        }
        if !request.is_valid() {
            return Err(io::Error::other("Invalid portable task preflight request."));
        }
        let thread = request.thread.clone();
        let destination_host = request.destination_host.clone();
        let target_route = request.target_route.clone();
        let saved_request = request.clone();
        let id = self.forward_id(Action::PreflightPortableTask(Box::new(request)))?;
        let remote = self.remote_mut();
        let prev_status = remote
            .portable_preflight
            .as_ref()
            .filter(|s| s.thread == thread)
            .and_then(|s| s.last_memory_status.clone());
        let known_destinations = remote
            .portable_preflight
            .as_ref()
            .filter(|s| s.thread == thread)
            .map(|s| {
                s.preflight
                    .as_ref()
                    .map(|pf| pf.destinations.clone())
                    .unwrap_or_else(|| s.known_destinations.clone())
            })
            .unwrap_or_default();
        // Never retain a previous destination/route's preflight result while a replacement
        // request is loading so stale `can_continue` or export bundles can never be acted on.
        remote.portable_preflight = Some(PortablePreflightState {
            request_id: Some(id.clone()),
            loading: true,
            thread,
            requested_destination: destination_host.clone(),
            destination_host,
            target_route,
            known_destinations,
            last_request: Some(saved_request),
            preflight: None,
            error: None,
            last_memory_status: prev_status,
        });
        self.changed.mark(Changed::PORTABLE_TASK);
        Ok(id)
    }
    pub fn manage_memory_lifecycle(
        &mut self,
        thread: Option<String>,
        op: crate::portable_task::MemoryLifecycleAction,
    ) -> io::Result<String> {
        if !self.supports_memory_freshness_for(thread.as_deref()) {
            return Err(io::Error::other(
                "Update OX on this host to manage memory freshness.",
            ));
        }
        if !op.is_valid() {
            return Err(io::Error::other("Invalid memory lifecycle action."));
        }
        self.forward_id(Action::ManageMemoryLifecycle(thread, op))
    }
    pub fn supports_pr_watch(&self) -> bool {
        self.supports_pr_watch_for(self.selected())
    }
    pub fn supports_pr_watch_for(&self, thread: Option<&str>) -> bool {
        let Some(remote) = self.remote() else {
            return false;
        };
        match thread {
            Some(id) => remote
                .session_pr_watch
                .get(id)
                .copied()
                .unwrap_or(remote.pr_watch),
            None => remote
                .detail
                .get("pr_watch")
                .and_then(Value::as_bool)
                .unwrap_or(remote.pr_watch),
        }
    }
    pub fn supports_project_actions(&self) -> bool {
        self.remote().is_some_and(|r| r.project_actions)
    }
    pub fn supports_transcript_search(&self) -> bool {
        self.remote().is_some_and(|r| r.transcript_search)
    }
    pub fn supports_quota_resume(&self) -> bool {
        self.supports_quota_resume_for(self.selected())
    }
    pub fn supports_quota_resume_for(&self, thread: Option<&str>) -> bool {
        let Some(remote) = self.remote() else {
            return false;
        };
        match thread {
            Some(id) => remote
                .session_quota_resume
                .get(id)
                .copied()
                .unwrap_or(remote.quota_resume),
            None => remote
                .detail
                .get("quota_resume")
                .and_then(Value::as_bool)
                .unwrap_or(remote.quota_resume),
        }
    }
    pub fn pr_watch(&self, id: &str) -> Option<crate::pr_watch::PrWatchView> {
        serde_json::from_value(self.session_mark(id, "pr_watch_state")?.clone()).ok()
    }
    pub fn quota_resume(&self, id: &str) -> Option<crate::quota_resume::QuotaResumeView> {
        serde_json::from_value(self.session_mark(id, "quota_resume_state")?.clone()).ok()
    }
    pub fn cache_compaction(&self, id: &str) -> Option<crate::quota_resume::CacheCompactionView> {
        serde_json::from_value(self.session_mark(id, "cache_compaction")?.clone()).ok()
    }
    pub fn is_host_client(&self) -> bool {
        self.remote().is_some()
    }
    /// The session switch for commands on linked hosts: `None` when it is not
    /// offered (no host, or a YOLO session that needs no switch), otherwise
    /// whether it is on. A switch that is on stays shown so it can be turned
    /// off, whatever the session's mode is now.
    pub fn linked_shell_grant(&self, id: &str) -> Option<bool> {
        self.remote()?;
        // The host publishes when the grant ends, and nothing republishes the
        // session at that moment, so an ended grant reads as off here.
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let live = self
            .session_mark(id, "linked_shell_grant_expires")
            .and_then(|v| v.as_u64())
            .is_none_or(|ends| ends > now);
        let granted = live
            && self
                .session_mark(id, "linked_shell_grant")
                .is_some_and(|v| v == true);
        let yolo = self
            .applied_access(Some(id))
            .is_some_and(crate::runtime::Access::bypasses_permissions);
        (granted || !yolo).then_some(granted)
    }
    /// The host restore identity already applied for each thread, so a phone
    /// can keep them across a relaunch. Without them the first snapshot of the
    /// new process puts the same restored text back over what the user typed
    /// or cleared.
    pub fn applied_restores(&self) -> Vec<(String, String)> {
        let Some(remote) = self.remote() else {
            return vec![];
        };
        let mut applied: Vec<_> = remote
            .restored_seen
            .iter()
            .map(|(thread, message)| (thread.clone(), message.clone()))
            .collect();
        applied.sort();
        applied
    }
    /// Take the restore identities saved by an earlier process before this
    /// connection's first snapshot is drained into the store.
    pub fn seed_applied_restores(&mut self, saved: impl IntoIterator<Item = (String, String)>) {
        if self.remote().is_none() {
            return;
        }
        let remote = self.remote_mut();
        for (thread, message) in saved {
            if !thread.is_empty() && !message.is_empty() {
                remote.restored_seen.insert(thread, message);
            }
        }
    }
    pub fn can_move_session(&self, id: &str) -> bool {
        self.has_capability(id, "move_session")
    }
    /// Whether the host granted this session the named capability.
    pub fn has_capability(&self, id: &str, capability: &str) -> bool {
        self.remote()
            .is_some_and(|remote| remote.can(id, capability))
    }
    /// A thread's advertised capability, or for the new-conversation draft
    /// (`None`) the scope's.
    pub fn has_owner_capability(&self, owner: Option<&str>, capability: &str) -> bool {
        self.replica_composer_capability(owner, capability)
    }
    pub fn prefers_queue(&self, owner: Option<&str>, preferred: bool) -> bool {
        owner.is_some_and(|id| self.can_queue(id) && (preferred || !self.can_steer(id)))
    }
    pub fn has_queue_capacity(&self, id: &str) -> bool {
        self.prompt_queues
            .get(id)
            .is_none_or(|q| q.len() < crate::mentions::MAX_QUEUE_DEPTH)
    }
    pub fn can_queue(&self, id: &str) -> bool {
        self.state == Connection::Ready
            && self.has_capability(id, crate::host_protocol::PROMPT_QUEUE_CAPABILITY)
            && self.has_queue_capacity(id)
            && self
                .transcript(id)
                .is_some_and(|t| t.active_turn().is_some())
            && !self
                .remote()
                .is_some_and(|r| r.queue_receipts.values().any(|(owner, _)| owner == id))
    }
    /// Whether `owner`'s composer draft can accept staged attachments right now:
    /// directly composable (`can_compose`), or eligible for the follow-up queue
    /// with remaining `MAX_QUEUE_DEPTH` capacity (`can_queue`).
    pub fn can_stage_draft_attachment(&self, owner: Option<&str>) -> bool {
        match owner {
            Some(id) => self.can_compose(Some(id)) || self.can_queue(id),
            None => self.can_compose(None),
        }
    }
    pub fn can_steer(&self, id: &str) -> bool {
        if let Some(remote) = self.remote() {
            return remote.can(id, "steer");
        }
        (!self.is_opencode() || self.profile().route.runtime == crate::runtime::Runtime::Oxa)
            && self
                .transcript(id)
                .is_some_and(|t| t.active_turn().is_some())
            && self.can_send(Some(id))
    }
    /// Whether this host advertised image input for the selected draft.
    pub fn replica_can_attach_image(&self, id: Option<&str>) -> bool {
        self.replica_composer_capability(id, "attach_image")
    }

    pub fn replica_can_attach_file(&self, id: Option<&str>) -> bool {
        self.replica_composer_capability(id, "attach_file")
    }

    fn replica_composer_capability(&self, id: Option<&str>, capability: &str) -> bool {
        self.remote().is_some_and(|remote| match id {
            Some(id) => remote.can(id, capability),
            None => remote.scope_caps.iter().any(|cap| cap == capability),
        })
    }

    pub(crate) fn remote(&self) -> Option<&Remote> {
        if let Link::Host(r) = &self.link {
            Some(r)
        } else {
            None
        }
    }
    pub(super) fn remote_mut(&mut self) -> &mut Remote {
        match &mut self.link {
            Link::Host(r) => r,
            _ => unreachable!("remote state requires a host subscription"),
        }
    }
    /// Whether an answer for `id` is currently in flight to the host.
    pub fn answering_ask(&self, id: &RequestId) -> bool {
        self.remote()
            .is_some_and(|r| r.answering_asks.contains_key(id))
    }
    /// A local confirmation must still refer to the exact incarnation the user reviewed.
    pub fn command_review_token(&self, id: &RequestId) -> Option<&str> {
        self.remote()?.tokens.get(id).map(String::as_str)
    }
    pub fn decline_reviewed_command(&self, id: &RequestId, token: &str) -> io::Result<String> {
        let decline = self
            .asks()
            .iter()
            .find(|ask| &ask.id == id)
            .and_then(|ask| ask.command.as_ref())
            .filter(|_| self.command_review_token(id) == Some(token))
            .ok_or_else(|| {
                io::Error::other("The command request changed or was already answered.")
            })?
            .decline;
        (self.remote().expect("verified host token").writer)(
            Action::AnswerAsk(id.clone(), decline),
            Some(token.to_owned()),
        )
    }
    /// Submit a masked secret for a pending `request_ox_secret` ask over the
    /// dedicated `Client::SubmitSecret` frame without entering `Action` journals.
    pub fn submit_secret(
        &mut self,
        request: RequestId,
        mut secret: crate::asks::SecretString,
    ) -> io::Result<()> {
        if secret.is_empty() || secret.len() > crate::asks::MAX_SECRET_BYTES {
            secret.zeroize();
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Enter a secret of 1 B to 64 KiB.",
            ));
        }
        self.dispatch_secret_reply(request, Some(secret))
    }
    /// Decline a pending `request_ox_secret` ask cleanly via `Client::DeclineSecret`.
    pub fn decline_secret(&mut self, request: RequestId) -> io::Result<()> {
        self.dispatch_secret_reply(request, None)
    }
    fn dispatch_secret_reply(
        &mut self,
        request: RequestId,
        mut secret: Option<crate::asks::SecretString>,
    ) -> io::Result<()> {
        let token = {
            let r = self
                .remote()
                .ok_or_else(|| io::Error::other("No host connection"))?;
            if r.answering_asks.contains_key(&request) {
                if let Some(ref mut s) = secret {
                    s.zeroize();
                }
                return Ok(());
            }
            r.tokens.get(&request).cloned().ok_or_else(|| {
                if let Some(ref mut s) = secret {
                    s.zeroize();
                }
                io::Error::other("This request has already been resolved")
            })?
        };
        let receipt = if let Some(writer) = self.remote().and_then(|r| r.secret_writer.as_ref()) {
            writer(request.clone(), token.clone(), secret)?
        } else if secret.is_none() {
            (self.remote().expect("checked host connection").writer)(
                Action::AnswerAsk(request.clone(), 0),
                Some(token.clone()),
            )?
        } else {
            if let Some(ref mut s) = secret {
                s.zeroize();
            }
            return Err(io::Error::other(
                "This host connection does not support secret submission",
            ));
        };
        self.remote_mut()
            .answering_asks
            .insert(request, (token, receipt));
        self.changed.mark(Changed::ASK);
        Ok(())
    }
    pub(crate) fn forward(&mut self, action: Action) -> io::Result<()> {
        let ask_id = match &action {
            Action::AnswerAsk(id, _)
            | Action::AnswerQuestions(id, _)
            | Action::AnswerOpenCodeQuestions(id, _) => Some(id.clone()),
            _ => None,
        };
        let token =
            {
                let r = self
                    .remote()
                    .ok_or_else(|| io::Error::other("No host connection"))?;
                if let Some(id) = &ask_id {
                    if r.answering_asks.contains_key(id) {
                        return Ok(());
                    }
                    Some(r.tokens.get(id).cloned().ok_or_else(|| {
                        io::Error::other("This request has already been resolved")
                    })?)
                } else {
                    None
                }
            };
        let receipt =
            (self.remote().expect("checked host connection").writer)(action, token.clone())?;
        if let (Some(id), Some(token)) = (ask_id, token) {
            self.remote_mut()
                .answering_asks
                .insert(id, (token, receipt));
            self.changed.mark(Changed::ASK);
        }
        Ok(())
    }
    pub(super) fn pending_input(&self, owner: Option<&str>) -> bool {
        self.remote().is_some_and(|r| {
            r.queue_receipts
                .values()
                .any(|(id, _)| Some(id.as_str()) == owner)
                || r.pending
                    .values()
                    .any(|p| p.owner.as_deref() == owner && !p.acknowledged)
        })
    }
    fn send_input(
        &mut self,
        action: Action,
        owner: Option<String>,
        from_draft: bool,
    ) -> io::Result<String> {
        let id = self.dispatch_input(action)?;
        let draft = if from_draft {
            self.remote_mut()
                .unconfirmed
                .retain(|u| u.owner != owner || u.queued.is_some());
            self.drafts.remove(&owner)
        } else {
            None
        };
        let (seen, after) = self.send_mark(owner.as_deref(), draft.as_ref());
        self.remote_mut().pending.insert(
            id.clone(),
            PendingInput {
                owner,
                draft,
                seen,
                after,
                acknowledged: false,
            },
        );
        Ok(id)
    }
    /// Where `owner`'s transcript stands before `draft` is sent to it: how often
    /// it already holds the same message, and its last item.
    fn send_mark(
        &self,
        owner: Option<&str>,
        draft: Option<&compose::Draft>,
    ) -> (usize, Option<crate::transcript::ItemKey>) {
        let held = owner.and_then(|o| self.transcripts.get(o));
        let seen = draft.zip(held).map_or(0, |(d, t)| {
            let (text, attachments) = d.signature();
            t.user_messages(&text, &attachments)
        });
        (seen, held.and_then(Transcript::last_key))
    }

    pub fn set_outbox_dedupe(&mut self, enabled: bool) {
        self.remote_mut().dedupe = enabled;
    }
    fn outbox_prefix(&self, owner: Option<&str>) -> Option<String> {
        let remote = self.remote()?;
        if !remote.dedupe || !self.has_owner_capability(owner, crate::host_protocol::OUTBOX_DEDUPE)
        {
            return None;
        }
        Some(format!("outbox-{}-", remote.resume.applied.as_ref()?.epoch))
    }
    pub fn prepare_outbox(
        &mut self,
        owner: Option<&str>,
        nonce: u64,
        queue: Option<crate::mentions::QueuedPrompt>,
    ) -> Option<UnconfirmedSend> {
        let mut record = if let Some(prompt) = &queue {
            let draft = queued_draft(prompt);
            let (seen, after) = self.send_mark(owner, Some(&draft));
            UnconfirmedSend {
                thread: owner.map(str::to_owned),
                text: draft.rendered(),
                attachments: draft.images.len(),
                seen,
                after,
                outbox: None,
            }
        } else {
            self.send_record(owner)?
        };
        let prefix = self
            .outbox_prefix(owner)
            .unwrap_or_else(|| "uncertain-".into());
        let request = format!("{prefix}{nonce:016x}");
        let prompt = match queue {
            Some(p) => p,
            None => self.drafts.get(&record.thread)?.payload(),
        };
        record.outbox = Some(Outbox {
            rejection: None,
            request: request.clone(),
            prompt,
        });
        self.remote_mut().prepared = Some(request);
        Some(record)
    }
    pub fn offline_prompt(&self, id: &str) -> Option<crate::mentions::QueuedPrompt> {
        let mut prompt = self.drafts.get(&Some(id.into()))?.payload();
        prompt.created_at = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .ok()?
            .as_secs();
        Some(prompt)
    }
    pub fn can_save_offline(&self, owner: Option<&str>) -> bool {
        matches!(self.state, Connection::Closed(_))
            && self.outbox_prefix(owner).is_some()
            && !self.pending_input(owner)
            && !self.holds_unconfirmed(owner)
    }

    /// The durable record was written, but this connection closed before dispatch.
    pub fn hold_offline(
        &mut self,
        owner: Option<&str>,
        queue: Option<crate::mentions::QueuedPrompt>,
    ) {
        let Some(request) = self.remote_mut().prepared.take() else {
            return;
        };
        let key = owner.map(str::to_owned);
        let (seen, after) = self.send_mark(owner, self.drafts.get(&key));
        if let (Some(thread), Some(prompt)) = (owner, queue) {
            self.remote_mut().queue_receipts.insert(
                request,
                (
                    thread.into(),
                    QueueReceipt::Enqueue {
                        prompt,
                        seen,
                        after,
                    },
                ),
            );
        } else {
            let draft = self.drafts.remove(&key);
            self.remote_mut().pending.insert(
                request,
                PendingInput {
                    owner: key,
                    draft,
                    seen,
                    after,
                    acknowledged: false,
                },
            );
        }
        self.changed.mark(Changed::DRAFT);
    }
    pub fn cancel_offline(&mut self, owner: Option<&str>) {
        if !matches!(self.state, Connection::Closed(_)) {
            return;
        }
        let key = owner.map(str::to_owned);
        let r = self.remote_mut();
        let drafts: Vec<_> = r
            .pending
            .extract_if(|_, p| p.owner == key && !p.acknowledged)
            .filter_map(|(_, p)| p.draft)
            .collect();
        r.queue_receipts.retain(|_, (o, q)| {
            Some(o.as_str()) != owner || !matches!(q, QueueReceipt::Enqueue { .. })
        });
        for d in drafts {
            d.restore_before(self.drafts.entry(key.clone()).or_default());
        }
        self.changed.mark(Changed::DRAFT);
    }
    pub fn clear_prepared(&mut self) {
        self.remote_mut().prepared = None;
    }
    fn dispatch_input(&mut self, action: Action) -> io::Result<String> {
        let r = self.remote_mut();
        if let (Some(id), Some(write)) = (r.prepared.take(), &r.outbox_writer) {
            write(id.clone(), action)?;
            return Ok(id);
        }
        (r.writer)(action, None)
    }
    /// The record to keep on disk before the composer of `owner` is sent, so a
    /// process that dies before the host answers can still show the message.
    pub fn send_record(&self, owner: Option<&str>) -> Option<UnconfirmedSend> {
        self.remote()?;
        let draft = self.drafts.get(&owner.map(str::to_owned))?;
        let (seen, after) = self.send_mark(owner, Some(draft));
        Some(UnconfirmedSend {
            outbox: None,
            thread: owner.map(str::to_owned),
            text: draft.rendered(),
            attachments: draft.images.len(),
            seen,
            after,
        })
    }

    pub(super) fn pending_queue_copy(&self, owner: Option<&str>, draft: &compose::Draft) -> bool {
        self.remote().is_some_and(|r| {
            r.queue_receipts.values().any(|(o, q)| {
                Some(o.as_str()) == owner
                    && matches!(q, QueueReceipt::Enqueue { prompt, .. }
                    if prompt.text == draft.text && prompt.attachments == draft.images
                        && prompt.contexts == draft.contexts)
            })
        })
    }
    /// Whether the composer of `owner` still holds a send that came back with
    /// unknown delivery. Once edited it is an ordinary draft.
    pub(super) fn holds_unconfirmed(&self, owner: Option<&str>) -> bool {
        self.remote().is_some_and(|remote| {
            remote
                .unconfirmed
                .iter()
                .any(|sent| sent.owner.as_deref() == owner && sent.composer_copy(self).is_some())
        })
    }

    /// Every send the host has not confirmed: in flight, or back in the composer
    /// after its connection closed. Sorted, so a caller can compare two reads.
    pub fn unconfirmed_sends(&self) -> Vec<UnconfirmedSend> {
        let Some(remote) = self.remote() else {
            return vec![];
        };
        let queued = remote
            .queue_receipts
            .iter()
            .filter_map(|(request, (owner, receipt))| {
                if !request.starts_with("outbox-") && !request.starts_with("uncertain-") {
                    return None;
                }
                let QueueReceipt::Enqueue {
                    prompt,
                    seen,
                    after,
                } = receipt
                else {
                    return None;
                };
                Some(UnconfirmedSend {
                    thread: Some(owner.clone()),
                    text: crate::mentions::attributed(&prompt.text, &prompt.contexts),
                    attachments: prompt.attachments.len(),
                    seen: *seen,
                    after: after.clone(),
                    outbox: Some(Outbox {
                        rejection: None,
                        request: request.clone(),
                        prompt: prompt.clone(),
                    }),
                })
            });
        let in_flight = remote.pending.iter().filter_map(|(request, input)| {
            let draft = input.draft.as_ref().filter(|_| !input.acknowledged)?;
            Some(UnconfirmedSend {
                outbox: Outbox::record(request, draft.payload()),
                thread: input.owner.clone(),
                text: draft.rendered(),
                attachments: draft.images.len(),
                seen: input.seen,
                after: input.after.clone(),
            })
        });
        let returned = remote
            .unconfirmed
            .iter()
            .filter(|sent| sent.queued.is_some() || sent.composer_copy(self).is_some())
            .map(|sent| UnconfirmedSend {
                outbox: sent
                    .queued
                    .clone()
                    .or_else(|| sent.composer_copy(self).map(|d| d.payload()))
                    .and_then(|p| Outbox::record(&sent.request, p))
                    .map(|mut record| {
                        record.rejection.clone_from(&sent.rejection);
                        record
                    }),
                thread: sent.owner.clone(),
                text: sent.text.clone(),
                attachments: sent.images.len(),
                seen: sent.seen,
                after: sent.after.clone(),
            });
        let mut sends: Vec<_> = in_flight.chain(queued).chain(returned).collect();
        sends.sort_by(|a, b| (&a.thread, a.seen, &a.text).cmp(&(&b.thread, b.seen, &b.text)));
        sends
    }

    /// Put sends kept by an earlier process back in their composers, before this
    /// connection's first snapshot. The transcript clears one it does show.
    pub fn restore_unconfirmed_sends(&mut self, kept: Vec<UnconfirmedSend>) {
        if self.remote().is_none() || kept.is_empty() {
            return;
        }
        let notice = if kept
            .iter()
            .any(|send| send.attachments > 0 && send.outbox.is_none())
        {
            UNCONFIRMED_ATTACHMENT
        } else if kept.iter().all(|send| send.thread.is_none()) {
            UNCONFIRMED_OPENING
        } else {
            UNCONFIRMED_SEND
        };
        for (index, send) in kept.into_iter().enumerate() {
            let complete = send.outbox.is_some();
            let Outbox {
                request,
                prompt,
                rejection,
            } = send.outbox.unwrap_or_else(|| Outbox {
                rejection: None,
                request: format!("restored-{index}"),
                prompt: crate::mentions::QueuedPrompt {
                    text: send.text.clone(),
                    ..Default::default()
                },
            });
            if rejection.is_none()
                && (prompt.id.is_empty() || !self.drafts.contains_key(&send.thread))
            {
                let mut draft =
                    compose::Draft::with_input(prompt.text.clone(), prompt.attachments.clone());
                draft.contexts = prompt.contexts.clone();
                draft.restore_before(self.drafts.entry(send.thread.clone()).or_default());
            }
            // Without its attachments the composer copy is another message. It
            // is an ordinary draft, which no transcript can confirm.
            if complete || send.attachments == 0 {
                self.remote_mut().unconfirmed.push(Unconfirmed {
                    request,
                    owner: send.thread,
                    text: send.text,
                    images: prompt.attachments.clone(),
                    seen: send.seen,
                    after: send.after,
                    rejection,
                    queued: (!prompt.id.is_empty()).then_some(prompt),
                });
            }
        }
        if let Some(error) = self
            .remote()
            .unwrap()
            .unconfirmed
            .iter()
            .find_map(|u| u.rejection.clone())
        {
            self.notice = Some(error);
            self.changed.mark(Changed::NOTICE);
        } else {
            self.returned_unconfirmed(notice);
        }
        self.changed.mark(Changed::DRAFT);
    }

    fn returned_unconfirmed(&mut self, notice: &'static str) {
        self.remote_mut().restored_notice = Some(notice);
        self.notice = Some(notice.into());
        self.changed.mark(Changed::NOTICE);
    }

    /// Ask the host to stop the turn running in `id` and follow the request, so
    /// a Stop that a dead connection swallowed does not look like it worked.
    pub(super) fn stop_replica(&mut self, id: String) -> io::Result<()> {
        let request = self.forward_id(Action::Stop(id.clone()))?;
        if let Some(turn) = self
            .transcripts
            .get(&id)
            .and_then(|t| t.active_turn().map(str::to_owned))
        {
            self.remote_mut().stopping.insert(
                id.clone(),
                StopRequest {
                    turn,
                    request,
                    lost: false,
                },
            );
            self.changed.transcript(&id);
        }
        Ok(())
    }

    /// Whether the turn running in `id` was asked to stop.
    pub fn stop_state(&self, id: &str) -> Option<StopState> {
        let stop = self.remote()?.stopping.get(id)?;
        let running = self.transcripts.get(id)?.active_turn()?;
        (self.state == Connection::Ready && running == stop.turn).then_some(if stop.lost {
            StopState::Lost
        } else {
            StopState::Sent
        })
    }

    /// Open a fresh session and follow its receipt while leaving any saved
    /// composer draft and the host's starting permissions alone.
    pub fn start_error_report(&mut self, prompt: String) -> io::Result<()> {
        if self.remote().is_none() || !self.can_send(None) || self.sending(None) {
            return Err(io::Error::other("Wait for the new session to be ready"));
        }
        let id = self.send_input(Action::SendText(None, prompt), None, false)?;
        self.reset_composer_layers();
        self.selected = None;
        self.remote_mut().await_new = Some(id);
        self.changed.mark(Changed::DRAFT);
        Ok(())
    }

    /// Ask the source host to cancel an existing session move.
    pub fn cancel_replica_move(&self, operation: String) -> io::Result<String> {
        self.forward_id(Action::CancelMove(operation))
    }

    /// Ask the source host to check an existing session move.
    pub fn check_replica_move(&self, operation: String) -> io::Result<String> {
        self.forward_id(Action::CheckMove(operation))
    }

    /// Ask the source host to retry an existing session move.
    pub fn retry_replica_move(&self, operation: String) -> io::Result<String> {
        self.forward_id(Action::RetryMove(operation))
    }

    /// Send an action that has no approval token and return its request id.
    /// Start a handoff on this replica's scoped connection and return the id
    /// of the signed reply. Other notices on the connection are unrelated.
    pub fn start_replica_handoff(&self, start: crate::handoff::HandoffStart) -> io::Result<String> {
        start.validate().map_err(io::Error::other)?;
        self.forward_id(Action::StartHandoff(start))
    }

    /// Send a session move on this replica's scoped connection and return the
    /// id of the host's signed reply. The reply says whether the source host
    /// took the action; its progress then says what the move is doing.
    pub fn start_replica_move(&self, session: crate::actions::MoveSession) -> io::Result<String> {
        self.forward_id(Action::MoveSession(session))
    }

    /// Send one validated worker launch and return its signed reply's request ID.
    pub fn start_replica_worker(&self, start: crate::origin::WorkerStart) -> io::Result<String> {
        start.validate().map_err(io::Error::other)?;
        self.forward_id(Action::StartWorker(start))
    }

    fn forward_id(&self, action: Action) -> io::Result<String> {
        let r = self
            .remote()
            .ok_or_else(|| io::Error::other("No host connection"))?;
        (r.writer)(action, None)
    }
    fn remote_command(
        &mut self,
        owner: Option<String>,
        text: String,
        from_draft: bool,
    ) -> io::Result<Effect> {
        use crate::slash::Action as Command;
        match self.parse_command(owner.as_deref(), &text) {
            Some(Command::New) => {
                self.dispatch_remote(Action::NewDraft)?;
                if from_draft {
                    self.edit(owner.as_deref(), String::new());
                }
            }
            Some(Command::Resume) => {
                if from_draft {
                    self.edit(owner.as_deref(), String::new());
                }
                return Ok(Effect::FocusSearch);
            }
            Some(Command::Terminal) => self.forward(Action::TerminalText(owner, text))?,
            Some(Command::Hint(message)) => return Err(io::Error::other(message)),
            command => {
                let opens = owner.is_none() && command.is_some_and(|c| c.starts_thread());
                let id = self.send_input(
                    Action::PaletteCommand(owner.clone(), text),
                    owner,
                    from_draft,
                )?;
                if opens {
                    self.remote_mut().await_new = Some(id);
                }
            }
        }
        Ok(Effect::Applied)
    }
    fn select_replica(&mut self, id: &str) {
        if self.selected() != Some(id) {
            self.reset_composer_layers();
        }
        self.selected = Some(id.to_owned());
        {
            let t = self.transcripts.entry(id.to_owned()).or_default();
            if !t.is_ready() {
                t.loading = true;
            }
        }
        self.read_items(id);
        self.changed.transcript(id);
    }
    /// Ask the host for the thread's last items, unless they came already. The host
    /// sends a thread's timeline to everyone only when it loads or replaces it.
    fn read_items(&mut self, id: &str) {
        if self.transcripts.get(id).is_some_and(|t| t.host_based) {
            return;
        }
        // A thread whose state came without its items shows as loading until they do.
        self.transcripts.entry(id.to_owned()).or_default().loading = true;
        self.changed.transcript(id);
        if let Err(error) = self.forward(Action::ReadItems(id.to_owned(), None)) {
            self.notice = Some(error.to_string());
            self.changed.mark(Changed::NOTICE);
        }
    }
    /// Release cached transcript items and reviews for unselected, idle replica
    /// threads not listed in `keep_recent`, preserving lightweight thread state
    /// (`host_detail`, unread/error/model badges) so reselecting a thread
    /// transparently reloads its tail from the host via `Action::ReadItems`.
    pub fn trim_replica_transcripts(&mut self, keep_recent: &[String]) -> usize {
        let Some(remote) = self.remote() else {
            return 0;
        };
        let mut protected: HashSet<&str> = HashSet::new();
        if let Some(selected) = self.selected.as_deref() {
            protected.insert(selected);
        }
        for id in keep_recent {
            protected.insert(id.as_str());
        }
        for ask in &self.asks {
            if let Some(thread) = ask.thread.as_deref() {
                protected.insert(thread);
            }
        }
        for unconfirmed in &remote.unconfirmed {
            if let Some(thread) = unconfirmed.owner.as_deref() {
                protected.insert(thread);
            }
        }
        for pending in remote.pending.values() {
            if let Some(thread) = pending.owner.as_deref() {
                protected.insert(thread);
            }
        }
        for thread in remote.paging.values() {
            protected.insert(thread.as_str());
        }
        let evict: Vec<String> = self
            .transcripts
            .iter()
            .filter(|(id, t)| {
                t.host_based
                    && !t.host_paging
                    && t.active_turn().is_none()
                    && !protected.contains(id.as_str())
            })
            .map(|(id, _)| id.clone())
            .collect();
        for id in &evict {
            if let Some(t) = self.transcripts.get_mut(id) {
                let detail = std::mem::take(&mut t.host_detail);
                *t = Transcript::default();
                apply_meta(t, detail);
                t.ready = false;
                t.verified = false;
                t.host_based = false;
            }
        }
        evict.len()
    }
    /// Put a page of older items in front of a thread's. A user message on it was
    /// sent before any send this client still waits on, so it is not that send
    /// arriving: each waiting send counts it among the copies it saw at send time.
    fn prepend_older(&mut self, thread: &str, items: Vec<TimelineItem>) -> io::Result<()> {
        let owner = Some(thread.to_owned());
        let remote = self.remote();
        let signatures: Vec<_> = remote
            .into_iter()
            .flat_map(|r| {
                let waiting = r
                    .unconfirmed
                    .iter()
                    .filter(|u| u.owner == owner)
                    .map(|u| compose::signature(&u.text, &u.images));
                let sending = r
                    .pending
                    .values()
                    .filter(|p| p.owner == owner)
                    .filter_map(|p| p.draft.as_ref().map(compose::Draft::signature));
                waiting.chain(sending).collect::<Vec<_>>()
            })
            .collect();
        let Some(t) = self.transcripts.get_mut(thread) else {
            return Ok(());
        };
        let count = |t: &Transcript| -> Vec<usize> {
            signatures
                .iter()
                .map(|(text, attachments)| t.user_messages(text, attachments))
                .collect()
        };
        let before = count(t);
        prepend_items(t, items)?;
        let mut added = count(t).into_iter().zip(before).map(|(a, b)| a - b);
        let remote = self.remote_mut();
        for u in remote.unconfirmed.iter_mut().filter(|u| u.owner == owner) {
            u.seen += added.next().unwrap_or_default();
        }
        for p in remote.pending.values_mut().filter(|p| p.owner == owner) {
            if p.draft.is_some() {
                p.seen += added.next().unwrap_or_default();
            }
        }
        Ok(())
    }
    /// A new connection resumed this replica's subscription without a snapshot. Requests
    /// for items sent on the old connection get no answer: ask again for the open
    /// thread's items, and let page requests be made again.
    pub fn resumed(&mut self) {
        if self.remote().is_none() {
            return;
        }
        let paging: Vec<_> = self
            .remote_mut()
            .paging
            .drain()
            .map(|(_, thread)| thread)
            .collect();
        for thread in paging {
            if let Some(t) = self.transcripts.get_mut(&thread) {
                t.host_paging = false;
                self.changed.transcript(&thread);
            }
        }
        if let Some(id) = self.selected.clone()
            && !self.transcripts.get(&id).is_some_and(|t| t.host_based)
        {
            self.read_items(&id);
        }
        let retry_diff = self
            .remote()
            .and_then(|r| r.git_diff.as_ref())
            .filter(|s| s.loading)
            .map(|s| (s.thread.clone(), s.request.clone()));
        if let Some((thread, request)) = retry_diff {
            let _ = self.request_git_diff(thread, request);
        }
    }
    /// The host answered a page request: with the page, which came before this, or
    /// without one (it no longer holds the thread's items, or refused). Either way
    /// the next request may ask again.
    fn page_answered(&mut self, request: &str) {
        let Some(thread) = self.remote_mut().paging.remove(request) else {
            return;
        };
        if let Some(t) = self.transcripts.get_mut(&thread)
            && t.host_paging
        {
            t.host_paging = false;
            self.changed.transcript(&thread);
        }
    }
    /// A thread's state from the host: its whole detail, or a patch of the one held.
    /// A thread whose items have not come keeps no history, and the one on screen
    /// keeps waiting for them.
    fn apply_thread_state(&mut self, thread: &str, detail: Value, whole: bool) {
        let waiting = self.selected.as_deref() == Some(thread);
        let t = self.transcripts.entry(thread.to_owned()).or_default();
        if whole {
            apply_meta(t, detail);
        } else {
            merge_meta(t, detail);
        }
        if !t.host_based {
            // Not ready to show or send to until its items come.
            t.ready = false;
            t.verified = false;
            t.loading |= waiting;
        }
        self.changed.transcript(thread);
    }
    /// The thread's transcript, once the host sent its timeline.
    fn based(&mut self, thread: &str) -> Option<&mut Transcript> {
        self.transcripts.get_mut(thread).filter(|t| t.host_based)
    }
    /// Ask the host for the page before the first item held, when it has items
    /// this replica was not sent. `false` when the runtime has to load them.
    pub(super) fn read_older_items(&mut self, id: &str) -> io::Result<bool> {
        let Some(t) = self.transcripts.get_mut(id).filter(|t| t.host_hidden > 0) else {
            return Ok(false);
        };
        if t.host_paging {
            return Ok(true);
        }
        let before = t
            .first_key()
            .map(|key| (key.turn.clone(), key.item.clone()));
        t.host_paging = true;
        match self.forward_id(Action::ReadItems(id.to_owned(), before)) {
            Ok(request) => {
                self.remote_mut().paging.insert(request, id.to_owned());
                Ok(true)
            }
            Err(error) => {
                // Nothing was sent: the next request asks again.
                if let Some(t) = self.transcripts.get_mut(id) {
                    t.host_paging = false;
                }
                Err(error)
            }
        }
    }
    pub(crate) fn dispatch_remote(&mut self, action: Action) -> io::Result<Effect> {
        match action {
            Action::Checkpoint(ref owner, ref turn, _) => {
                if !self.checkpoints(owner).iter().any(|(id, _)| id == turn) {
                    return Err(io::Error::other("Checkpoint unavailable on this host"));
                }
                let request = self.forward_id(action)?;
                self.remote_mut().shared_restore_refused = false;
                self.notice = None;
                self.changed.mark(Changed::NOTICE);
                self.remote_mut().await_new = Some(request);
            }
            Action::DraftEdit(id, text) => self.edit(id.as_deref(), text),
            Action::ForkThread(_) => {
                let id = self.forward_id(action)?;
                self.remote_mut().await_new = Some(id);
            }
            Action::NewDraft => {
                self.reset_composer_layers();
                self.selected = None;
                self.remote_mut().await_new = None;
                self.forward(Action::NewDraft)?;
            }
            Action::SelectThread(ref id) => {
                let row = self.catalog_row(id).ok_or_else(|| {
                    io::Error::new(io::ErrorKind::NotFound, "Thread is outside this catalog")
                })?;
                self.check_route(row)?;
                let id = id.clone();
                self.forward(action)?;
                self.select_replica(&id);
                self.remote_mut().await_new = None;
            }
            Action::OpenCatalogRow(ref row) | Action::ConfirmAliasAndResume(ref row) => {
                if !row.worker {
                    self.check_route(row)?;
                }
                let id = row.id.clone();
                self.forward(action)?;
                self.select_replica(&id);
                self.remote_mut().await_new = None;
            }
            Action::EditQueuedPrompt(thread, id, text) => {
                let key =
                    self.forward_id(Action::EditQueuedPrompt(thread.clone(), id, text.clone()))?;
                // Edit sends text only; retain any local chips/attachments added during editing.
                self.remote_mut()
                    .queue_receipts
                    .insert(key, (thread, QueueReceipt::Edit { text }));
            }
            Action::QueuePrompt(thread, ref prompt) => {
                if !self.can_queue(&thread) || !prompt.valid() {
                    return Err(io::Error::other(
                        "Check the follow-up size and session availability.",
                    ));
                }
                let copy = prompt.clone();
                let key = self.dispatch_input(Action::QueuePrompt(thread.clone(), copy.clone()))?;
                let owner = Some(thread.clone());
                self.remote_mut().unconfirmed.retain(|u| {
                    u.owner != owner || u.queued.as_ref().is_some_and(|p| p.id != copy.id)
                });
                let (seen, after) = self.send_mark(Some(&thread), Some(&queued_draft(&copy)));
                self.remote_mut().queue_receipts.insert(
                    key,
                    (
                        thread,
                        QueueReceipt::Enqueue {
                            prompt: copy,
                            seen,
                            after,
                        },
                    ),
                );
            }
            Action::Submit(owner) => {
                if !self.can_send(owner.as_deref()) || self.sending(owner.as_deref()) {
                    return Err(io::Error::other("Wait for the thread to be ready"));
                }
                if self.draft(owner.as_deref()).trim().is_empty()
                    && self.contexts(owner.as_deref()).is_empty()
                    && self.draft_images(owner.as_deref()).is_empty()
                {
                    return Err(io::Error::other("Enter a message"));
                }
                if let Some(warning) = self.image_model_warning(owner.as_deref()) {
                    return Err(io::Error::other(warning));
                }

                let text = crate::mentions::attributed(
                    self.draft(owner.as_deref()),
                    self.contexts(owner.as_deref()),
                );
                let images = self.draft_images(owner.as_deref());
                if images
                    .iter()
                    .any(|input| matches!(input, crate::mentions::ImageInput::Document { .. }))
                    && !self.replica_can_attach_file(owner.as_deref())
                {
                    return Err(io::Error::other(
                        "This host cannot receive file uploads for this conversation.",
                    ));
                }
                let request = if images.is_empty() {
                    Action::SendText(owner.clone(), text)
                } else {
                    Action::SendImages(owner.clone(), text, images.to_vec())
                };
                let opens = owner.is_none();
                let id = self.send_input(request, owner, true)?;
                if opens {
                    self.remote_mut().await_new = Some(id);
                }
            }
            Action::Stop(id) => self.stop_replica(id)?,
            Action::ExecuteCommand(owner) => {
                let text = self.draft(owner.as_deref()).to_owned();
                return self.remote_command(owner, text, true);
            }
            Action::PaletteCommand(owner, text) => return self.remote_command(owner, text, false),
            Action::ModelOptions(_, routes_thread::Choice::Model(ref model))
                if !self.same_model_route(model) =>
            {
                return Err(io::Error::other(
                    "Open a new session on this model’s billing route.",
                ));
            }
            Action::ModelOptions(Some(ref id), _) => {
                let id = id.clone();
                let receipt = (self.remote().unwrap().writer)(action, None)?;
                self.remote_mut().unconfirmed_options.insert(receipt, id);
            }
            Action::Terminal(owner) => {
                let text = self.draft(owner.as_deref()).to_owned();
                self.forward(Action::TerminalText(owner, text))?;
            }
            Action::DismissNotice => self.dismiss_notice(),
            Action::DismissError(id) => self.dismiss_error(&id),
            // Items the host holds come from it; only the rest from the runtime.
            Action::LoadOlder(ref id) if self.read_older_items(id)? => {}
            Action::InjectHandoff(..) => {
                let id = self.forward_id(action)?;
                self.remote_mut().await_new = Some(id);
            }
            action => self.forward(action)?,
        }
        Ok(Effect::Applied)
    }
    pub(super) fn apply_host(&mut self, frame: Server) -> io::Result<()> {
        if self.remote().is_none() {
            return Err(io::Error::other("Unexpected client frame on runtime store"));
        }
        if !self.admit_host_frame(&frame)? {
            return Ok(());
        }
        match frame {
            Server::Handoff {
                argv,
                scope,
                thread,
                command,
                id,
            } if scope.project == self.profile.project && scope.route == self.profile.route => {
                if self.remote().unwrap().await_new.as_deref() == Some(&id) {
                    self.remote_mut().await_new = None;
                }
                self.handoff_ready = Some(commands::Handoff {
                    thread,
                    command,
                    argv,
                });
                self.changed.mark(Changed::NOTICE);
            }
            Server::Opened { id, scope, thread }
                if scope.project == self.profile.project && scope.route == self.profile.route =>
            {
                if self.remote().unwrap().await_new.as_deref() == Some(id.as_str()) {
                    if self.profile.route.runtime == crate::runtime::Runtime::Antigravity
                        && let Some(pending) = self.remote_mut().pending.get_mut(&id)
                        && pending
                            .draft
                            .as_ref()
                            .is_some_and(compose::Draft::has_inline_image)
                    {
                        pending.owner = Some(thread.clone());
                    }
                    self.select_replica(&thread);
                    self.remote_mut().await_new = None;
                    self.changed.mark(Changed::THREADS);
                }
                self.remote_mut().sending.remove("");
            }
            Server::WorkerReply {
                id, result, error, ..
            } => {
                if self.remote().unwrap().await_new.as_ref() == Some(&id) {
                    self.remote_mut().shared_restore_refused = error
                        .as_ref()
                        .is_some_and(|e| e.contains(crate::host_protocol::SHARED_CHECKOUT_WARNING));
                    self.remote_mut().await_new = None;
                }
                let handoff = result
                    .as_ref()
                    .filter(|r| r["relation"] == "handoff" && error.is_none())
                    .cloned();
                if let Some(r) = handoff {
                    let scope: Option<crate::host_protocol::Scope> =
                        serde_json::from_value(r["scope"].clone()).ok();
                    let session = r["session"].as_str().unwrap_or_default().to_owned();
                    let label = scope
                        .as_ref()
                        .map_or("another route".into(), |s| s.route.label());
                    self.notice = Some(format!("Continued in {label}."));
                    let here = scope.as_ref().is_some_and(|s| {
                        s.project == self.profile.project && s.route == self.profile.route
                    });
                    if here && self.catalog_row(&session).is_some() {
                        self.select_replica(&session);
                    } else if let Some(scope) = scope.filter(|_| !session.is_empty()) {
                        // Another route's window shows the target. This store only
                        // knows where it is.
                        self.continued = Some((scope, session));
                    }
                    self.changed.mark(Changed::NOTICE | Changed::THREADS);
                    return Ok(());
                }
                // A worker waiting for YOLO is already an ask on this store; the
                // notice would only repeat it. Keep it when the ask has not arrived.
                if let Some(status) = result
                    .as_ref()
                    .filter(|s| error.is_none() && s["status"] == "waiting_for_operator")
                {
                    let ask_id = RequestId::Text(format!(
                        "{}{}",
                        crate::asks::YOLO_REQUEST_PREFIX,
                        status["job_id"].to_string().trim_matches('"')
                    ));
                    if self.asks.iter().any(|a| a.id == ask_id) {
                        self.notice = None;
                        self.changed.mark(Changed::NOTICE);
                        return Ok(());
                    }
                }
                self.notice = Some(match (result, error) {
                    (_, Some(error)) => error,
                    (Some(status), None) if status["checkpoint_notice"].is_string() => {
                        status["checkpoint_notice"].as_str().unwrap().into()
                    }
                    (Some(status), None) if status["status"] == "preparing" => format!(
                        "Preparing worker {} on {}.",
                        status["job_id"],
                        status["worker_host"]["name"]
                            .as_str()
                            .unwrap_or("the linked host")
                    ),
                    (Some(status), None) if status["status"] == "waiting_for_operator" => format!(
                        "OX worker {} waits for you to accept YOLO on its parent session.",
                        status["job_id"]
                    ),
                    (Some(status), None) => format!(
                        "Started OX worker {} on {}.",
                        status["job_id"],
                        status["model"].as_str().unwrap_or("its route")
                    ),
                    (None, None) => "The worker request finished.".into(),
                });
                self.changed.mark(Changed::NOTICE);
            }
            Server::Snapshot { scopes, .. } => {
                for scope in scopes {
                    self.apply_scope(scope)?;
                }
                self.continue_restore();
                self.reconcile_unconfirmed();
                if let Some(notice) = self.remote_mut().restored_notice.take()
                    && self.notice.is_none()
                {
                    self.notice = Some(notice.into());
                    self.changed.mark(Changed::NOTICE);
                }
            }
            Server::Delta { changes, .. } => {
                for change in changes {
                    self.apply_change(change)?;
                }
                self.continue_restore();
                self.reconcile_unconfirmed();
            }
            Server::Ack { id } => {
                if let Some((thread, receipt)) = self.remote_mut().queue_receipts.remove(&id) {
                    let owner = Some(thread);
                    match receipt {
                        QueueReceipt::Enqueue { prompt: p, .. } => {
                            if self.drafts.get(&owner).is_some_and(|d| {
                                d.text == p.text
                                    && d.images == p.attachments
                                    && d.contexts == p.contexts
                            }) {
                                self.drafts.remove(&owner);
                            }
                        }
                        QueueReceipt::Edit { text } => {
                            let remove = self.drafts.get_mut(&owner).is_some_and(|d| {
                                if d.text == text {
                                    d.text.clear();
                                }
                                d.text.is_empty() && d.images.is_empty() && d.contexts.is_empty()
                            });
                            if remove {
                                self.drafts.remove(&owner);
                            }
                        }
                    }
                    self.changed.mark(Changed::NOTICE | Changed::DRAFT);
                }
                self.page_answered(&id);
                if let Some(thread) = self.remote_mut().unconfirmed_options.remove(&id) {
                    self.changed.transcript(&thread);
                }
                // Antigravity acknowledges queueing before ACP checks the image.
                // Keep the sending device's draft until the scoped runtime result.
                let antigravity =
                    self.profile.route.runtime == crate::runtime::Runtime::Antigravity;
                if let Some(pending) = self.remote_mut().pending.get_mut(&id) {
                    if antigravity
                        && pending
                            .draft
                            .as_ref()
                            .is_some_and(compose::Draft::has_inline_image)
                    {
                        pending.acknowledged = true;
                    } else {
                        self.remote_mut().pending.remove(&id);
                    }
                    self.changed.mark(Changed::NOTICE);
                }
            }
            Server::ReviewResult {
                id,
                scope,
                thread,
                result,
            } if scope.project == self.profile.project && scope.route == self.profile.route => {
                if let Some(t) = self.remote_mut().reviews.get_mut(&thread) {
                    t.receive(&id, *result);
                    self.check_guide(&thread);
                    self.changed.mark(Changed::GIT_DIFF)
                }
            }
            Server::GitDiff {
                id,
                scope,
                thread,
                request,
                view,
            } if scope.project == self.profile.project && scope.route == self.profile.route => {
                let matches_pending = self
                    .remote()
                    .and_then(|r| r.git_diff.as_ref())
                    .and_then(|s| s.request_id.as_deref())
                    == Some(id.as_str());
                if matches_pending {
                    let changes = view
                        .files
                        .iter()
                        .map(|file| {
                            crate::transcript::item::FileChange::new(&file.path, file.diff.clone())
                        })
                        .collect();
                    self.remote_mut().git_diff = Some(GitDiffState {
                        request_id: None,
                        loading: false,
                        thread: thread.clone(),
                        request,
                        view: Some(view),
                        changes,
                    });
                    if let Some(thread) = thread {
                        self.check_guide(&thread)
                    }
                    self.changed.mark(Changed::GIT_DIFF);
                }
            }
            Server::ExecutionPlan { id, scope, plan }
                if scope.project == self.profile.project && scope.route == self.profile.route =>
            {
                let matches_pending = self
                    .remote()
                    .and_then(|r| r.execution_plan.as_ref())
                    .and_then(|s| s.request_id.as_deref())
                    == Some(id.as_str());
                if matches_pending {
                    let thread = self
                        .remote()
                        .and_then(|r| r.execution_plan.as_ref())
                        .and_then(|s| s.thread.clone());
                    self.remote_mut().execution_plan = Some(ExecutionPlanState {
                        request_id: None,
                        loading: false,
                        thread,
                        plan: Some(*plan),
                        error: None,
                    });
                    self.changed.mark(Changed::PLANNER);
                }
            }
            Server::PortableTaskPreflight {
                id,
                scope,
                preflight,
            } if scope.project == self.profile.project && scope.route == self.profile.route => {
                let matches_pending = self
                    .remote()
                    .and_then(|r| r.portable_preflight.as_ref())
                    .and_then(|s| s.request_id.as_deref())
                    == Some(id.as_str());
                if matches_pending {
                    let (prev_status, prev_requested_dest, prev_target_route, prev_last_request) =
                        self.remote()
                            .and_then(|r| r.portable_preflight.as_ref())
                            .map(|s| {
                                (
                                    s.last_memory_status.clone(),
                                    s.requested_destination.clone(),
                                    s.target_route.clone(),
                                    s.last_request.clone(),
                                )
                            })
                            .unwrap_or((None, None, None, None));
                    let known_destinations = preflight.destinations.clone();
                    self.remote_mut().portable_preflight = Some(PortablePreflightState {
                        request_id: None,
                        loading: false,
                        thread: preflight.thread.clone(),
                        requested_destination: prev_requested_dest,
                        destination_host: preflight.destination_host.clone(),
                        target_route: prev_target_route,
                        known_destinations,
                        last_request: prev_last_request,
                        preflight: Some(*preflight),
                        error: None,
                        last_memory_status: prev_status,
                    });
                    self.changed.mark(Changed::PORTABLE_TASK);
                }
            }
            Server::MemoryLifecycle {
                scope,
                entry_id,
                status,
                stale_reason,
                ..
            } if scope.project == self.profile.project && scope.route == self.profile.route => {
                let mut refresh_req = None;
                if let Some(state) = self.remote_mut().portable_preflight.as_mut() {
                    let status_msg = match (status.as_str(), stale_reason.as_ref()) {
                        ("still_stale", Some(r)) => r.clone(),
                        ("verified", _) => "Memory reverified on this host.".into(),
                        ("kept", _) => "Memory kept and marked fresh.".into(),
                        ("updated", _) => "Memory updated and marked fresh.".into(),
                        ("deleted", _) => "Memory forgotten.".into(),
                        _ => format!("Memory status: {status}"),
                    };
                    state.last_memory_status = Some(status_msg);
                    if matches!(status.as_str(), "verified" | "kept" | "updated" | "deleted") {
                        // Invalidate cached preflight & export bundle immediately and re-request
                        // an authoritative snapshot so `included_memories`, `checks`, `can_continue`,
                        // and `bundle` reflect the mutated memory store.
                        state.preflight = None;
                        refresh_req = state.last_request.clone();
                    } else if status == "still_stale"
                        && let Some(reason) = &stale_reason
                        && let Some(pf) = state.preflight.as_mut()
                    {
                        if let Some(m) = pf.stale_memories.iter_mut().find(|m| m.id == entry_id) {
                            m.stale_reason = reason.clone();
                        }
                        pf.bundle = None;
                        refresh_req = state.last_request.clone();
                    }
                }
                if let Some(req) = refresh_req {
                    let _ = self.request_portable_preflight(req);
                }
                self.changed.mark(Changed::PORTABLE_TASK);
            }
            Server::Error { id, message } => {
                if let Some(ref err_id) = id
                    && self
                        .remote()
                        .and_then(|r| r.execution_plan.as_ref())
                        .and_then(|s| s.request_id.as_deref())
                        == Some(err_id.as_str())
                {
                    if let Some(state) = self.remote_mut().execution_plan.as_mut() {
                        state.request_id = None;
                        state.loading = false;
                        state.error = Some(message);
                    }
                    self.changed.mark(Changed::PLANNER);
                    return Ok(());
                }
                if let Some(ref err_id) = id
                    && self
                        .remote()
                        .and_then(|r| r.portable_preflight.as_ref())
                        .and_then(|s| s.request_id.as_deref())
                        == Some(err_id.as_str())
                {
                    if let Some(state) = self.remote_mut().portable_preflight.as_mut() {
                        state.request_id = None;
                        state.loading = false;
                        state.error = Some(message);
                    }
                    self.changed.mark(Changed::PORTABLE_TASK);
                    return Ok(());
                }
                if let Some(id) = &id {
                    for t in self.remote_mut().reviews.values_mut() {
                        t.fail(id, &message)
                    }
                }
                if let Some(ref err_id) = id
                    && self
                        .remote()
                        .and_then(|r| r.git_diff.as_ref())
                        .and_then(|s| s.request_id.as_deref())
                        == Some(err_id.as_str())
                {
                    if let Some(state) = self.remote_mut().git_diff.as_mut() {
                        state.request_id = None;
                        state.loading = false;
                        state.changes.clear();
                        state.view = Some(crate::host_protocol::GitDiffView {
                            error: Some(message),
                            ..Default::default()
                        });
                    }
                    self.changed.mark(Changed::GIT_DIFF);
                    return Ok(());
                }
                if let Some(key) = &id
                    && let Some((
                        thread,
                        QueueReceipt::Enqueue {
                            prompt,
                            seen,
                            after,
                        },
                    )) = self.remote_mut().queue_receipts.remove(key)
                    && (key.starts_with("outbox-") || key.starts_with("uncertain-"))
                    && !self.drafts.get(&Some(thread.clone())).is_some_and(|d| {
                        d.text == prompt.text
                            && d.images == prompt.attachments
                            && d.contexts == prompt.contexts
                    })
                {
                    self.remote_mut().unconfirmed.push(Unconfirmed {
                        request: key.clone(),
                        owner: Some(thread),
                        text: crate::mentions::attributed(&prompt.text, &prompt.contexts),
                        images: prompt.attachments.clone(),
                        seen,
                        after,
                        queued: Some(prompt),
                        rejection: Some(message.clone()),
                    });
                    self.changed.mark(Changed::DRAFT);
                }
                if let Some(id) = &id {
                    self.page_answered(id);
                }
                let error_id = id.clone();
                if let Some(ref error_id) = error_id {
                    let remote = self.remote_mut();
                    let before = remote.answering_asks.len();
                    remote
                        .answering_asks
                        .retain(|_, (_, receipt)| receipt != error_id);
                    remote.stopping.retain(|_, stop| &stop.request != error_id);
                    if remote.answering_asks.len() != before {
                        self.changed.mark(Changed::ASK);
                    }
                }
                if let Some(thread) = id
                    .as_ref()
                    .and_then(|id| self.remote_mut().unconfirmed_options.remove(id))
                {
                    self.changed.transcript(&thread);
                }
                if let Some(PendingInput {
                    owner,
                    draft: Some(draft),
                    ..
                }) = id.and_then(|id| self.remote_mut().pending.remove(&id))
                {
                    draft.restore_before(self.drafts.entry(owner).or_default());
                    self.changed.mark(Changed::DRAFT);
                }
                self.notice = Some(message);
                // An unrelated host error must not cancel the auto-select of the
                // session being opened. Only the opening request's own error does.
                if error_id.is_some() && self.remote().unwrap().await_new == error_id {
                    self.remote_mut().shared_restore_refused = self
                        .notice()
                        .is_some_and(|e| e.contains(crate::host_protocol::SHARED_CHECKOUT_WARNING));
                    self.remote_mut().await_new = None;
                }
                self.changed.mark(Changed::NOTICE);
            }
            _ => (),
        }
        Ok(())
    }
    /// The replacement of a dead replica carries what the old one had not finished:
    /// the paging target, and input the host never acknowledged (the connection closed
    /// before or after the host took it, so delivery is unknown).
    pub(super) fn recover_replica(&mut self, previous: &mut Self) {
        let kept = previous
            .remote()
            .and_then(|r| r.restore)
            .map_or(0, |(t, _)| t);
        let loaded = previous.threads().len().max(kept);
        if loaded > 0 {
            self.remote_mut().restore = Some((loaded, None));
        }
        if let Link::Host(remote) = &mut previous.link {
            for tools in remote.reviews.values_mut() {
                tools.disconnected();
            }
            self.remote_mut().reviews = std::mem::take(&mut remote.reviews);
            self.remote_mut().stopping = lost_stops(std::mem::take(&mut remote.stopping));
        }
        if let Some(drafts) = previous.take_replica_drafts() {
            self.restore_replica_drafts(drafts);
        } else {
            self.drafts.clear();
            let remote = self.remote_mut();
            remote.restored_seen.clear();
            remote.unconfirmed.clear();
        }
    }

    pub fn take_replica_drafts(&mut self) -> Option<ReplicaDrafts> {
        let Link::Host(old) = &mut self.link else {
            return None;
        };
        let mut drafts = std::mem::take(&mut self.drafts);
        // An acknowledged Antigravity upload is already queued. Keep its request
        // ID and payload off-screen so a later rejection can still restore it.
        let mut awaiting_image_results = std::mem::take(&mut old.pending);
        let mut unsent: Vec<_> = awaiting_image_results
            .extract_if(|_, input| !input.acknowledged)
            .collect();
        let mut unconfirmed = std::mem::take(&mut old.unconfirmed);
        let restored_seen = std::mem::take(&mut old.restored_seen);
        unsent.sort_by_key(|(_, p)| p.seen);
        let mut restored_pending = None;
        for (request, input) in unsent {
            let Some(draft) = input.draft else { continue };
            let owner = input.owner;
            restored_pending = Some(if owner.is_none() {
                UNCONFIRMED_OPENING
            } else {
                UNCONFIRMED_SEND
            });
            let text = draft.rendered();
            let images = draft.images.clone();
            draft.restore_before(drafts.entry(owner.clone()).or_default());
            unconfirmed.push(Unconfirmed {
                request,
                owner,
                text,
                images,
                seen: input.seen,
                after: input.after,
                rejection: None,
                queued: None,
            });
        }
        let mut unacked_queues: Vec<_> = std::mem::take(&mut old.queue_receipts)
            .into_iter()
            .filter_map(|(request, (thread, receipt))| match receipt {
                QueueReceipt::Enqueue {
                    prompt,
                    seen,
                    after,
                } => Some((request, thread, prompt, seen, after)),
                QueueReceipt::Edit { .. } => None,
            })
            .collect();
        unacked_queues.sort_by_key(|(_, _, _, seen, _)| *seen);
        for (request, thread, prompt, seen, after) in unacked_queues {
            restored_pending = Some(UNCONFIRMED_SEND);
            let text = crate::mentions::attributed(&prompt.text, &prompt.contexts);
            unconfirmed.push(Unconfirmed {
                request,
                owner: Some(thread),
                text,
                images: prompt.attachments.clone(),
                seen,
                after,
                rejection: None,
                queued: Some(prompt),
            });
        }
        if drafts.is_empty()
            && self.stashes.is_empty()
            && unconfirmed.is_empty()
            && restored_seen.is_empty()
            && awaiting_image_results.is_empty()
        {
            return None;
        }
        Some(ReplicaDrafts {
            stashes: std::mem::take(&mut self.stashes),
            awaiting_image_results,
            drafts,
            unconfirmed,
            restored_seen,
            restored_pending,
        })
    }

    /// Restore a saved composer into a fresh replica for the same scope before
    /// applying host events that may reconcile an unconfirmed send.
    pub fn restore_replica_drafts(&mut self, saved: ReplicaDrafts) {
        self.stashes = saved.stashes;
        self.drafts = saved.drafts;
        let remote = self.remote_mut();
        remote.pending = saved.awaiting_image_results;
        remote.unconfirmed = saved.unconfirmed;
        remote.restored_seen = saved.restored_seen;
        if let Some(notice) = saved.restored_pending {
            self.returned_unconfirmed(notice);
        }
    }
    /// Number awaiting acknowledgement, whether the current draft is uncertain and whether it was a follow-up.
    pub fn outbox_status(&self, owner: Option<&str>) -> Option<(usize, bool, bool)> {
        let r = self.remote()?;
        let returned = r.unconfirmed.iter().find(|u| {
            u.owner.as_deref() == owner && (u.queued.is_some() || u.composer_copy(self).is_some())
        });
        let count = r
            .pending
            .values()
            .filter(|i| !i.acknowledged && i.draft.is_some())
            .count()
            + r.queue_receipts
                .values()
                .filter(|(_, q)| matches!(q, QueueReceipt::Enqueue { .. }))
                .count()
            + r.unconfirmed.len();
        (count > 0).then_some((
            count,
            returned.is_some(),
            returned.is_some_and(|u| u.queued.is_some()),
        ))
    }
    pub fn queue_rejection(&self, owner: Option<&str>) -> Option<&str> {
        self.remote()?
            .unconfirmed
            .iter()
            .find(|u| u.owner.as_deref() == owner && u.queued.is_some())?
            .rejection
            .as_deref()
    }
    pub fn returned_queue(&self, owner: &str) -> Option<Action> {
        self.remote()?
            .unconfirmed
            .iter()
            .find(|u| u.owner.as_deref() == Some(owner) && u.queued.is_some())
            .and_then(|u| u.queued.clone())
            .map(|p| Action::QueuePrompt(owner.into(), p))
    }

    pub fn dismiss_returned(&mut self, owner: Option<&str>) {
        self.remote_mut()
            .unconfirmed
            .retain(|u| u.owner.as_deref() != owner);
        self.notice = None;
        self.changed.mark(Changed::DRAFT | Changed::NOTICE);
    }
    fn replay_outbox(&mut self, u: &Unconfirmed) -> bool {
        let owner = u.owner.as_deref();
        if !self.outbox_prefix(owner).is_some_and(|prefix| {
            u.request
                .strip_prefix(&prefix)
                .is_some_and(|suffix| suffix.len() == 16)
        }) || self.remote().unwrap().outbox_writer.is_none()
        {
            return false;
        }
        let action = if let (Some(id), Some(q)) = (owner, &u.queued) {
            Action::QueuePrompt(id.into(), q.clone())
        } else {
            Action::Submit(u.owner.clone())
        };
        self.remote_mut().prepared = Some(u.request.clone());
        let sent = self.dispatch_remote(action).is_ok();
        self.clear_prepared();
        if sent {
            self.remote_mut().restored_notice = None;
            self.notice = None;
        }
        sent
    }
    fn reconcile_unconfirmed(&mut self) {
        let waiting = std::mem::take(&mut self.remote_mut().unconfirmed);
        for u in waiting {
            // A rejected send cannot be confirmed by a later, identical message.
            if u.rejection.is_some() {
                self.remote_mut().unconfirmed.push(u);
                continue;
            }
            let queued_draft = u.queued.as_ref().map(queued_draft);
            let Some(draft) = queued_draft.as_ref().or_else(|| u.composer_copy(self)) else {
                continue;
            };
            // A pasted image cannot be told from another one of the same kind in the
            // transcript: that is not proof this message arrived, so it stays.
            let (text, attachments) = draft.signature();
            let delivered =
                attachments.iter().all(Option::is_some)
                    && u.owner
                        .as_deref()
                        .and_then(|o| self.transcripts.get(o))
                        .is_some_and(|t| {
                            // Only a copy after the last item held at send time is this
                            // send arriving; the count is for a thread that held nothing.
                            t.is_ready()
                                && match u.after.as_ref().and_then(|mark| {
                                    t.user_messages_after(mark, &text, &attachments)
                                }) {
                                    Some(after) => after > 0,
                                    None => t.user_messages(&text, &attachments) > u.seen,
                                }
                        });
            let queued = u
                .queued
                .as_ref()
                .map(|q| q.id.as_str())
                .zip(u.owner.as_deref())
                .is_some_and(|(qid, owner)| {
                    self.prompt_queues
                        .get(owner)
                        .is_some_and(|q| q.iter().any(|p| p.id == qid))
                });
            if queued || delivered {
                if u.composer_copy(self).is_some() {
                    self.drafts.remove(&u.owner);
                }
                self.notice = None;
                self.remote_mut().restored_notice = None;
                self.changed.mark(Changed::NOTICE | Changed::DRAFT);
                if let Some(o) = &u.owner {
                    self.changed.transcript(o);
                }
            } else if !self.replay_outbox(&u) {
                self.remote_mut().unconfirmed.push(u);
            }
        }
    }
    /// A fresh snapshot carries only the host's own loaded catalog. When that is
    /// shorter than what this client had paged in (the host evicted a slow
    /// client past its replay window, or restarted), page back up to the old
    /// length instead of making the user scroll through every page again.
    fn continue_restore(&mut self) {
        let loaded = self.threads().len();
        let more = self.cursor.is_some();
        let Some((target, asked)) = self.remote().and_then(|r| r.restore) else {
            return;
        };
        if loaded >= target || !more {
            self.remote_mut().restore = None;
            return;
        }
        // One request per loaded length: a page in flight is not asked for twice.
        if asked == Some(loaded) {
            return;
        }
        self.remote_mut().restore = Some((target, Some(loaded)));
        if self.forward(Action::MoreThreads).is_err() {
            self.remote_mut().restore = None;
        }
    }
    fn apply_scope(&mut self, s: ScopeState) -> io::Result<()> {
        let before = self.threads().len();
        self.remote_mut().answering_asks.clear();
        for id in self.transcripts.keys() {
            self.changed.replace_transcript(id);
        }
        self.transcripts.clear();
        // A snapshot's detail is whole: it replaces the one patches were merged into.
        self.remote_mut().detail = Value::Null;
        self.apply_change(Change::State {
            connection: s.connection,
            capabilities: s.capabilities,
            detail: s.detail,
        })?;
        self.apply_change(Change::Sessions {
            sessions: s.sessions,
        })?;
        if before > self.threads().len() && self.cursor.is_some() {
            let kept = self.remote().and_then(|r| r.restore).map_or(0, |(t, _)| t);
            self.remote_mut().restore = Some((before.max(kept), None));
        }
        self.apply_change(Change::Asks { asks: s.asks })?;
        // A host's snapshot carries each thread's state but no items: ask again for
        // the items of the one on screen. A timeline with items is taken whole.
        for (thread, timeline) in s.transcripts {
            if timeline.items.is_empty() {
                self.apply_thread_state(&thread, timeline.detail, true);
            } else {
                self.apply_change(Change::Transcript { thread, timeline })?;
            }
        }
        if let Some(id) = self.selected.clone()
            && !self.transcripts.get(&id).is_some_and(|t| t.host_based)
        {
            self.mark_loading(&id);
            self.read_items(&id);
        }
        Ok(())
    }
    fn apply_change(&mut self, change: Change) -> io::Result<()> {
        match change {
            Change::State {
                connection,
                capabilities,
                detail: patch,
            } => {
                // What the host published for these two, when this patch changes them.
                let next_access = patch.get("next_access").map(bits);
                let starting_default = patch.get("starting_default").cloned();
                let mut detail = std::mem::take(&mut self.remote_mut().detail);
                let replace_all = !detail.is_object() || !patch.is_object();
                let changed_keys: HashSet<String> = if replace_all {
                    HashSet::new()
                } else {
                    patch
                        .as_object()
                        .map(|map| map.keys().cloned().collect())
                        .unwrap_or_default()
                };
                let touched = |key: &str| replace_all || changed_keys.contains(key);
                patch::merge(&mut detail, patch);
                self.state = match connection.as_str() {
                    "ready" => Connection::Ready,
                    "sign_in_required" => Connection::SignInRequired,
                    "closed" => {
                        self.remote_mut().answering_asks.clear();
                        Connection::Closed(bits(&detail["error"]).unwrap_or_default())
                    }
                    _ => Connection::Connecting,
                };
                if touched("prompt_queue") {
                    self.prompt_queues = bits(&detail["prompt_queue"]).unwrap_or_default();
                }
                if touched("provider") {
                    self.profile.provider = bits(&detail["provider"]).unwrap_or_default();
                }
                if touched("next_sending") {
                    if detail["next_sending"] == true {
                        self.remote_mut().sending.insert(String::new());
                    } else {
                        self.remote_mut().sending.remove("");
                    }
                }
                if touched("default_options") {
                    self.next_options = bits(&detail["default_options"]);
                }
                if let Some(next) = next_access {
                    self.remote_mut().next_access = Some(next);
                }
                if touched("next_access") {
                    self.next_preset = bits(&detail["next_access"]);
                }
                match starting_default {
                    // Until the host publishes the default live, keep the one its
                    // signed Hello advertised.
                    None => {}
                    Some(Value::Null) => self.host_start = None,
                    Some(value) => {
                        if let Some(level) = bits(&value) {
                            self.host_start = Some(level);
                        }
                    }
                }
                if touched("notice") {
                    self.notice = bits(&detail["notice"]);
                }
                if touched("commands") {
                    self.commands.schema = bits(&detail["commands"]);
                }
                if touched("loading_commands") {
                    self.commands.loading = detail["loading_commands"] == true;
                }
                if touched("usage") {
                    self.usage = bits(&detail["usage"]).unwrap_or_default();
                }
                if touched("mention") {
                    self.mention = bits(&detail["mention"]).unwrap_or_default();
                }
                if touched("archived") {
                    self.archived_threads = bits(&detail["archived"]).unwrap_or_default();
                    if self
                        .selected
                        .as_ref()
                        .is_some_and(|id| self.archived_threads.contains(id))
                    {
                        self.reset_composer_layers();
                        self.selected = None;
                    }
                }
                if touched("more") {
                    self.cursor = (detail["more"] == true).then(String::new);
                }
                if touched("palette_query")
                    || touched("palette_more")
                    || touched("palette_error")
                    || touched("palette_rows")
                {
                    self.palette_search.query = bits(&detail["palette_query"]).unwrap_or_default();
                    self.palette_search.cursor = (detail["palette_more"] == true).then(String::new);
                    self.palette_search.error = bits(&detail["palette_error"]);
                    self.palette_search.rows.clear();
                    for row in bits::<Vec<ThreadRow>>(&detail["palette_rows"]).unwrap_or_default() {
                        self.palette_search.rows.insert(row);
                    }
                }
                if touched("applied_draft_access") {
                    self.remote_mut().draft_access = bits(&detail["applied_draft_access"]);
                }
                if touched("schema") {
                    self.remote_mut().schema = detail["schema"] == true;
                }
                let remote = self.remote_mut();
                remote.scope_caps = capabilities;
                remote.detail = detail;
                self.changed.mark(Changed::CONNECTION | Changed::NOTICE);
            }
            Change::Sessions { sessions } => {
                self.catalog.clear();
                self.terminal_threads.clear();
                let r = self.remote_mut();
                r.caps.clear();
                r.origins.clear();
                r.marks.clear();
                r.results.clear();
                r.routes.clear();
                r.commands.clear();
                r.options.clear();
                r.access.clear();
                r.resume_access.clear();
                r.access_choices.clear();
                r.session_git_diff_scopes.clear();
                r.session_pr_watch.clear();
                r.session_quota_resume.clear();
                r.session_execution_planner.clear();
                r.session_memory_freshness.clear();
                r.session_portable_task.clear();
                for session in sessions {
                    self.apply_session(session);
                }
                self.catalog_revision += 1;
                self.changed.mark(Changed::THREADS);
            }
            Change::Session { session } => {
                self.apply_session(session);
                self.catalog_revision += 1;
                self.changed.mark(Changed::THREADS);
            }
            Change::Asks { asks } => {
                // A request can move or clear without a session-row update.
                // The sidebar caches its waiting rows and count by catalog revision.
                if self
                    .asks
                    .iter()
                    .filter_map(|ask| ask.thread.as_ref())
                    .ne(asks.iter().filter_map(|ask| ask.thread.as_ref()))
                {
                    self.catalog_revision += 1;
                }
                self.remote_mut().tokens.clear();
                self.remote_mut().ask_changes.clear();
                self.asks = asks
                    .into_iter()
                    .map(|v| {
                        let remote = self.remote_mut();
                        remote.tokens.insert(v.id.clone(), v.token);
                        if !v.changes.is_empty() {
                            remote.ask_changes.insert(v.id.clone(), v.changes);
                        }
                        let questions = v.questions;
                        let decisions = v
                            .choices
                            .into_iter()
                            .enumerate()
                            .map(|(index, label)| {
                                let mut d = Decision::new(label, Value::Null);
                                d.detail = v.choice_details.get(index).cloned().flatten();
                                d
                            })
                            .collect::<Vec<_>>();
                        let lock_screen = v
                            .lock_screen
                            .and_then(|pair| pair.validate(decisions.len(), questions.len()));
                        Ask {
                            reply_as_message: false,
                            elicit_fields: Vec::new(),
                            command: v.command,
                            id: v.id,
                            thread: v.thread,
                            turn: v.turn,
                            item: v.item,
                            title: v.title,
                            detail: v.detail,
                            questions,
                            decisions,
                            lock_screen,
                            secret: v.secret.map(Box::new),
                        }
                    })
                    .collect();
                self.clear_paused_output_rates();
                let remote = self.remote_mut();
                remote.answering_asks.retain(|id, (token, _)| {
                    remote
                        .tokens
                        .get(id)
                        .is_some_and(|current| current == token)
                });
                self.changed.mark(Changed::ASK);
            }
            Change::Transcript { thread, timeline } => {
                let t = self.transcripts.entry(thread.clone()).or_default();
                let old_len = t.len();
                *t = Transcript::default();
                for item in timeline.items {
                    apply_item(t, item)?;
                }
                t.host_history_replaced(old_len);
                t.host_based = true;
                t.host_hidden = timeline.hidden;
                apply_meta(t, timeline.detail);
                if old_len > 0 {
                    self.changed.replace_transcript(&thread);
                } else {
                    self.changed.transcript(&thread);
                }
            }
            // A thread's state (running, error, unread) is kept for every thread,
            // whether or not the host sent its items: its row shows it.
            Change::TimelineState { thread, mut detail } => {
                let rate = detail
                    .as_object_mut()
                    .and_then(|detail| detail.remove(crate::output_rate::DETAIL_KEY));
                if rate.is_none() || !detail.as_object().is_some_and(serde_json::Map::is_empty) {
                    self.apply_thread_state(&thread, detail, false);
                }
                if let Some(rate) = rate
                    && let Ok(sample) = serde_json::from_value(rate)
                    && let Some(t) = self.based(&thread)
                    && t.receive_output_sample(sample, Instant::now())
                {
                    self.changed.transcript_content(&thread);
                }
            }
            Change::Items { thread, items } => {
                if let Some(t) = self.based(&thread) {
                    for item in items {
                        apply_item(t, item)?;
                    }
                    self.changed.transcript(&thread);
                }
            }
            Change::Revised { thread, items } => {
                if let Some(t) = self.based(&thread) {
                    for item in items {
                        // An item this replica lacks lies before the tail it was sent.
                        if t.host_hidden == 0 || t.holds(&item_key(&item)) {
                            apply_item(t, item)?;
                        }
                    }
                    self.changed.transcript(&thread);
                }
            }
            Change::Append {
                thread,
                turn,
                id,
                text,
                revision,
                target,
            } => {
                if let Some(t) = self.based(&thread) {
                    let key = crate::transcript::ItemKey {
                        turn: turn.clone(),
                        item: id.clone(),
                    };
                    if t.host_hidden == 0 || t.holds(&key) {
                        t.apply_host_append(turn, id, target, text, revision);
                        self.changed.transcript(&thread);
                    }
                }
            }
            Change::Earlier { thread, items } => {
                if let Some(t) = self.based(&thread) {
                    if t.host_hidden == 0 {
                        self.prepend_older(&thread, items)?;
                        self.changed.transcript(&thread);
                    } else {
                        // They go in front of items this replica was never sent.
                        let (hidden, older) = (t.host_hidden + items.len(), t.host_older);
                        t.set_host_older(hidden, older);
                    }
                }
            }
            Change::Older {
                thread,
                items,
                hidden,
            } => {
                if self.based(&thread).is_some() {
                    self.prepend_older(&thread, items)?;
                    let t = self.based(&thread).expect("checked above");
                    let older = t.host_older;
                    t.set_host_older(hidden, older);
                    t.host_paging = false;
                    self.changed.transcript(&thread);
                }
            }
            Change::Retired { thread } => {
                self.transcripts.remove(&thread);
                self.changed.replace_transcript(&thread);
            }
            Change::Notification { .. } => (),
        }
        Ok(())
    }
    fn apply_restored_drafts(&mut self, id: &str, data: &Value) {
        let restores = data["restored_drafts"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_else(|| std::slice::from_ref(&data["restored_draft"]));
        let seen = self.remote().and_then(|r| r.restored_seen.get(id));
        let start = seen
            .and_then(|seen| {
                restores
                    .iter()
                    .position(|r| r["message"].as_str() == Some(seen))
            })
            .map_or(0, |index| index + 1);
        let new = &restores[start..];
        let Some(message) = new.last().and_then(|r| r["message"].as_str()) else {
            return;
        };
        // An ACP batch can reject several prompts between host projections. Each
        // rejection prepends its text to the host draft, newest receipt first.
        let text = new
            .iter()
            .rev()
            .filter_map(|r| r["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n");
        self.remote_mut()
            .restored_seen
            .insert(id.into(), message.into());
        self.changed.mark(Changed::DRAFT | Changed::NOTICE);
        let draft = self.drafts.entry(Some(id.into())).or_default();
        if !text.is_empty() && (restores.len() > 1 || draft.text != text) {
            compose::Draft::with_input(text, vec![]).restore_before(draft);
        }
    }

    fn apply_image_result(&mut self, thread: &str, request: &str, accepted: bool) {
        let remote = self.remote_mut();
        if remote.pending.get(request).is_some_and(|p| {
            p.owner.as_deref().is_none_or(|owner| owner == thread)
                && p.draft
                    .as_ref()
                    .is_some_and(compose::Draft::has_inline_image)
        }) {
            let pending = remote.pending.remove(request).unwrap();
            if !accepted && let Some(draft) = pending.draft {
                draft.restore_before(self.drafts.entry(Some(thread.to_owned())).or_default());
            }
            self.changed.mark(Changed::DRAFT | Changed::THREADS);
        } else if let Some(index) = remote.unconfirmed.iter().position(|u| {
            u.request == request && u.owner.as_deref().is_none_or(|owner| owner == thread)
        }) {
            // The connection dropped before the Ack. The result identifies the
            // upload even though the transcript only echoes image placeholders.
            let restored = remote.unconfirmed.remove(index);
            if remote.unconfirmed.is_empty()
                && self
                    .notice
                    .as_deref()
                    .is_some_and(|n| n == UNCONFIRMED_SEND || n == UNCONFIRMED_OPENING)
            {
                self.notice = None;
                self.changed.mark(Changed::NOTICE);
            }
            if restored.composer_copy(self).is_some() {
                let draft = self.drafts.remove(&restored.owner).unwrap();
                if !accepted {
                    draft.restore_before(self.drafts.entry(Some(thread.to_owned())).or_default());
                }
                self.changed.mark(Changed::DRAFT);
            }
        }
    }

    fn apply_session(&mut self, s: SessionView) {
        let result = s.last_result();
        let projected = row(&s);
        let id = s.id;
        let data = &s.detail;
        if self.profile.route.runtime == crate::runtime::Runtime::Antigravity {
            let results = data["image_results"]
                .as_array()
                .map(Vec::as_slice)
                .unwrap_or_else(|| std::slice::from_ref(&data["image_result"]));
            for result in results {
                if let (Some(request), Some(accepted)) =
                    (result["request"].as_str(), result["accepted"].as_bool())
                {
                    self.apply_image_result(&id, request, accepted);
                }
            }
        }
        if let Some(mut row) = projected {
            let generated = row.generated_title.take();
            self.record_lineage(&row);
            self.catalog.insert(row);
            if let Some(r) = self.catalog.get_mut(&id) {
                r.generated_title = generated;
            }
        }
        if data["terminal"] == true {
            self.terminal_threads.insert(id.clone());
        } else {
            self.terminal_threads.remove(&id);
        }
        self.apply_restored_drafts(&id, data);
        let r = self.remote_mut();
        r.checkpoints.remove(&id);
        if let Some(entries) = s.detail["turn_checkpoints"].as_array() {
            r.checkpoints.insert(
                id.clone(),
                entries
                    .iter()
                    .filter_map(|p| {
                        Some((p["turn"].as_str()?.into(), p["summary"].as_str()?.into()))
                    })
                    .collect(),
            );
        }
        r.caps.insert(id.clone(), s.capabilities);
        if let Some(result) = result {
            r.results.insert(id.clone(), result);
        } else {
            r.results.remove(&id);
        }
        if data["changing"] == true {
            r.changing.insert(id.clone());
        } else {
            r.changing.remove(&id);
        }
        if let Some(route) = bits(&data["route"]) {
            r.routes.insert(id.clone(), route);
        }
        if let Some(access) = bits(&data["access"]) {
            r.access.insert(id.clone(), access);
        } else if data.get("access").is_some_and(Value::is_null) {
            r.access.remove(&id);
        }
        if let Some(access) = bits(&data["resume_access"]) {
            r.resume_access.insert(id.clone(), access);
        } else {
            r.resume_access.remove(&id);
        }
        if let Some(choices) = bits(&data["access_choices"]) {
            r.access_choices.insert(id.clone(), choices);
        } else {
            r.access_choices.remove(&id);
        }
        if let Some(opts) = bits(&data["options"]) {
            r.options.insert(id.clone(), opts);
        } else if data.get("options").is_some_and(Value::is_null) {
            r.options.remove(&id);
        }
        if let Some(caps) = bits(&data["command_caps"]) {
            r.commands.insert(id.clone(), caps);
        }
        if data["sending"] == true {
            r.sending.insert(id.clone());
        } else {
            r.sending.remove(&id);
        }
        let marks: serde_json::Map<String, Value> = [
            "handed_off_to",
            "handoff_attempts",
            "memory_activity",
            "queued_access",
            "yolo_grant",
            "yolo_grant_expires",
            "yolo_children",
            "linked_shell_grant",
            "linked_shell_grant_expires",
            "worker_model",
            "linked_workers",
            "memory_attachment",
            "move",
            "pr_watch_state",
            "quota_resume_state",
            "cache_compaction",
        ]
        .into_iter()
        .filter_map(|k| Some((k.to_owned(), data.get(k)?.clone())))
        .collect();
        if marks.is_empty() {
            r.marks.remove(&id);
        } else {
            r.marks.insert(id.clone(), Value::Object(marks));
        }
        match bits(&data["origin"]) {
            Some(origin) => {
                r.origins.insert(id.clone(), origin);
            }
            None => {
                r.origins.remove(&id);
            }
        }
        match data.get("git_diff_scopes").and_then(Value::as_bool) {
            Some(supported) => {
                r.session_git_diff_scopes.insert(id.clone(), supported);
            }
            None => {
                r.session_git_diff_scopes.remove(&id);
            }
        }
        match data.get("pr_watch").and_then(Value::as_bool) {
            Some(supported) => {
                r.session_pr_watch.insert(id.clone(), supported);
            }
            None => {
                r.session_pr_watch.remove(&id);
            }
        }
        match data.get("quota_resume").and_then(Value::as_bool) {
            Some(supported) => {
                r.session_quota_resume.insert(id.clone(), supported);
            }
            None => {
                r.session_quota_resume.remove(&id);
            }
        }
        match data.get("execution_planner").and_then(Value::as_bool) {
            Some(supported) => {
                r.session_execution_planner.insert(id.clone(), supported);
            }
            None => {
                r.session_execution_planner.remove(&id);
            }
        }
        match data.get("memory_freshness").and_then(Value::as_bool) {
            Some(supported) => {
                r.session_memory_freshness.insert(id.clone(), supported);
            }
            None => {
                r.session_memory_freshness.remove(&id);
            }
        }
        match data.get("portable_task").and_then(Value::as_bool) {
            Some(supported) => {
                r.session_portable_task.insert(id, supported);
            }
            None => {
                r.session_portable_task.remove(&id);
            }
        }
    }
}
/// The whole detail the host sent with a thread's timeline.
pub(super) fn apply_meta(t: &mut Transcript, detail: Value) {
    t.host_detail = Value::Null;
    meta(t, detail, true);
}
/// Merge a patch of a thread's detail into the one the replica holds.
pub(super) fn merge_meta(t: &mut Transcript, patch: Value) {
    meta(t, patch, false);
}
/// The reviews, which hold every loaded turn's diffs, are kept only as the
/// transcript's own and rebuilt when the detail or patch touches them.
fn meta(t: &mut Transcript, mut patch: Value, whole: bool) {
    let reviews = match &mut patch {
        Value::Object(map) => map.remove("reviews"),
        _ => Some(Value::Null),
    };
    let mut d = std::mem::take(&mut t.host_detail);
    patch::merge(&mut d, patch);
    t.guardian_review = d["guardian_review"] == true;
    t.set_active_turn(bits(&d["active"]));
    t.last_finished = bits(&d["last_finished"]);
    t.interrupted = d["interrupted"] == true;
    t.ready = d["ready"] == true;
    t.verified = t.ready;
    t.loading = d["loading"] == true;
    t.error = bits(&d["error"]);
    let hidden = t.host_hidden;
    t.set_host_older(hidden, d["older"] == true);
    t.access = bits(&d["access"]);
    t.usage = bits(&d["usage"]);
    t.command_notice = bits(&d["command_notice"]);
    t.model = bits(&d["model"]);
    t.effort = bits(&d["effort"]);
    t.tier = bits(&d["tier"]);
    t.unread = d["unread"] == true;
    t.host_detail = d;
    match reviews {
        Some(reviews) if whole => {
            t.replace_reviews(serde_json::from_value(reviews).unwrap_or_default())
        }
        None if whole => t.replace_reviews(Default::default()),
        None => {}
        Some(patch @ Value::Object(_)) => {
            t.apply_reviews_patch(patch);
        }
        Some(_) => t.replace_reviews(Default::default()),
    }
}
/// Put a page of earlier items, oldest first, in front of what the thread holds.
pub(super) fn prepend_items(t: &mut Transcript, items: Vec<TimelineItem>) -> io::Result<()> {
    // Newest first, so each lands in front of the one after it.
    for item in items.into_iter().rev() {
        let (key, item, output, revision) = timeline_item(item)?;
        t.prepend_host_item(key, item, output, revision);
    }
    Ok(())
}
/// A host timeline item as the transcript holds it: its key, the item, the
/// output kept beside a tool's item, and the host's revision.
fn item_key(i: &TimelineItem) -> crate::transcript::ItemKey {
    crate::transcript::ItemKey {
        turn: i.turn.clone(),
        item: i.id.clone(),
    }
}
fn timeline_item(
    mut i: TimelineItem,
) -> io::Result<(crate::transcript::ItemKey, Item, Option<String>, u64)> {
    i.restore_output();
    // The item is owned: move its parts out. A long history carries every tool
    // output here, and copying each tree before reading it doubles that work.
    // Only a tool row keeps its output beside the item. Elsewhere the detail is
    // the item, and a field of that name has to stay in it.
    let output = match i.detail.get_mut("output") {
        Some(output) if i.role == "tool" => output.take(),
        Some(output) => output.clone(),
        None => Value::Null,
    };
    let output = match output {
        Value::String(output) => Some(output),
        _ => None,
    };
    let item = match i.role.as_str() {
        "assistant" => Item::AgentMessage {
            text: i.text,
            is_update: i.detail["update"] == true,
        },
        "plan" => Item::Plan { text: i.text },
        "tool" => serde_json::from_value(i.detail["item"].take())?,
        _ => serde_json::from_value(i.detail)?,
    };
    let key = crate::transcript::ItemKey {
        turn: i.turn,
        item: i.id,
    };
    Ok((key, item, output, i.revision))
}
pub(super) fn apply_item(t: &mut Transcript, i: TimelineItem) -> io::Result<()> {
    let (key, item, output, revision) = timeline_item(i)?;
    t.observe_item(key.turn.clone(), key.item.clone(), item, true, output);
    t.host_revision(&key, revision);
    Ok(())
}

/// A client's view of one thread, for tests of what the host sends.
#[cfg(test)]
pub(crate) mod tests_support {
    use super::*;
    /// The thread as a client that asked the host for it holds it.
    pub(crate) fn client(state: &ScopeState, thread: &str) -> Transcript {
        let mut t = Transcript::default();
        let timeline = crate::host_protocol::slim::tail(&state.transcripts[thread]);
        for item in timeline.items {
            apply_item(&mut t, item).unwrap();
        }
        t.host_based = true;
        t.host_hidden = timeline.hidden;
        apply_meta(&mut t, timeline.detail);
        t
    }
    /// Apply timeline changes as they go on the wire, as `Replica` does.
    pub(crate) fn apply(t: &mut Transcript, changes: Vec<Change>) {
        for mut change in changes {
            crate::host_protocol::slim::wire(&mut change);
            match change {
                Change::Items { items, .. } | Change::Revised { items, .. } => {
                    for item in items {
                        apply_item(t, item).unwrap();
                    }
                }
                Change::Append {
                    turn,
                    id,
                    text,
                    revision,
                    target,
                    ..
                } => {
                    t.apply_host_append(turn, id, target, text, revision);
                }
                Change::Earlier { items, .. } => prepend_items(t, items).unwrap(),
                Change::TimelineState { detail, .. } => merge_meta(t, detail),
                other => panic!("not a timeline change: {other:?}"),
            }
        }
    }
}

#[cfg(test)]
mod local_command_tests {
    use super::*;
    use crate::{
        asks::{CommandApproval, LockScreenDecisions, Question},
        host_protocol::{AskView, Change},
    };
    #[test]
    fn turn_review_updates_remeasure_only_file_rows_for_the_changed_turn() {
        let mut transcript = Transcript::default();
        for turn in ["first", "second"] {
            transcript.observe_item(
                turn.into(),
                "file".into(),
                Item::FileChange {
                    status: "completed".into(),
                    changes: Vec::new(),
                },
                true,
                None,
            );
        }
        transcript.take_remeasure();

        let mut reviews = crate::transcript::review::Reviews::default();
        reviews.turn("first", false).diff(
            "diff --git a/file b/file\n--- a/file\n+++ b/file\n@@ -1 +1 @@\n-old\n+new\n".into(),
        );
        let details = serde_json::json!({"reviews": reviews});
        apply_meta(&mut transcript, details.clone());
        assert_eq!(transcript.take_remeasure(), vec![0]);
        let summary = transcript
            .reviews
            .get("first")
            .and_then(|r| r.change_summary())
            .expect("review summary");
        // A patch without "reviews" keeps the reviews without remeasuring.
        merge_meta(&mut transcript, serde_json::json!({"unread": true}));
        assert!(transcript.take_remeasure().is_empty());
        assert_eq!(
            transcript
                .reviews
                .get("first")
                .and_then(|r| r.change_summary()),
            Some(summary)
        );
        assert!(transcript.unread());
        merge_meta(&mut transcript, details);
        assert!(transcript.take_remeasure().is_empty());
        merge_meta(&mut transcript, serde_json::json!({"reviews": null}));
        assert_eq!(transcript.take_remeasure(), vec![0]);
    }

    #[test]
    fn checkpoints_require_a_host_and_open_the_confirmed_worktree_once() {
        use crate::host_protocol::CheckpointOperation;
        let (tx, _rx) = std::sync::mpsc::sync_channel(2);
        let mut direct = Store::open_opencode(profile(), tx);
        let action = Action::Checkpoint("t".into(), "a".into(), CheckpointOperation::Fork);
        assert_eq!(
            direct.dispatch(action.clone()).err().unwrap().to_string(),
            "Turn checkpoints require the OX session host."
        );
        let mut store = Store::remote_client(profile(), |_, _| Ok("fork".into()));
        store.remote_mut().caps.insert(
            "t".into(),
            vec![crate::host_protocol::TURN_CHECKPOINTS.into()],
        );
        store
            .remote_mut()
            .checkpoints
            .insert("t".into(), vec![("a".into(), "summary".into())]);
        store.dispatch(action.clone()).unwrap();
        let warning = |key: &str| Server::Error {
            id: Some(key.into()),
            message: crate::host_protocol::SHARED_CHECKOUT_WARNING.into(),
        };
        store.apply_host(warning("earlier")).unwrap();
        assert!(!store.shared_restore_refused());
        store.apply_host(warning("fork")).unwrap();
        assert!(store.shared_restore_refused());
        store.dispatch(action.clone()).unwrap();
        assert!(!store.shared_restore_refused());
        store
            .apply_host(Server::Error {
                id: Some("fork".into()),
                message: "Wait for the source thread to become idle.".into(),
            })
            .unwrap();
        assert!(!store.opening_thread());
        assert!(store.notice().unwrap().contains("idle"));
        store.dispatch(action).unwrap();
        assert!(store.notice().is_none());
        let scope = crate::host_protocol::Scope {
            project: "/p/.worktrees/new".into(),
            route: profile().route,
        };
        store
            .apply_host(Server::WorkerReply {
                id: "fork".into(),
                result: Some(
                    serde_json::json!({"relation":"handoff","scope":scope,"session":"new"}),
                ),
                error: None,
            })
            .unwrap();
        assert_eq!(store.take_continued(), Some((scope, "new".into())));
        assert!(store.take_continued().is_none());
    }

    #[test]
    fn worker_replies_name_handoffs_and_yolo_waits() {
        let route = crate::runtime::Runtime::Claude.route(None);
        let mut store = Store::remote_client(
            Profile {
                project: "/p".into(),
                route: route.clone(),
                provider: "anthropic".into(),
            },
            |_, _| Ok("sent".into()),
        );
        let reply = |result: Value, error: Option<&str>| {
            LinkEvent::Host(Box::new(Server::WorkerReply {
                id: "k".into(),
                result: Some(result),
                error: error.map(Into::into),
            }))
        };
        let target = crate::runtime::Runtime::Codex.route(Some("fixture/demo".into()));
        store.apply(reply(
            serde_json::json!({"relation":"handoff","session":"t","scope":{"project":"/p","route":target}}),
            None,
        ));
        assert_eq!(store.notice(), Some("Continued in OX API · fixture/demo."));
        // The target is on another route, so the window is told where to open it, once.
        let (scope, session) = store.take_continued().expect("the target's place");
        assert_eq!((scope.route, session.as_str()), (target, "t"));
        assert!(store.take_continued().is_none());
        store.apply(reply(
            serde_json::json!({"status":"waiting_for_operator","job_id":9}),
            None,
        ));
        assert!(store.notice().unwrap().contains("accept YOLO"));
        // Once the host's YOLO ask is on the store, the reply adds no duplicate notice.
        store
            .apply_change(Change::Asks {
                asks: vec![AskView {
                    changes: Vec::new(),
                    id: RequestId::Text("ox-yolo-9".into()),
                    token: "t".into(),
                    thread: Some("t".into()),
                    turn: None,
                    item: None,
                    choices: vec![
                        "Accept YOLO".into(),
                        "Start in Auto".into(),
                        "Decline".into(),
                    ],
                    choice_details: vec![],
                    command: None,
                    title: "Start a Codex worker in YOLO?".into(),
                    detail: String::new(),
                    questions: vec![],
                    held_for_parent: false,
                    lock_screen: None,
                    secret: None,
                }],
            })
            .unwrap();
        store.apply(reply(
            serde_json::json!({"status":"waiting_for_operator","job_id":9}),
            None,
        ));
        assert_eq!(store.notice(), None);
        assert!(store.asks()[0].waits_for_yolo());
        store.apply(reply(
            serde_json::json!({}),
            Some("This session cannot be handed off yet"),
        ));
        assert_eq!(
            store.notice(),
            Some("This session cannot be handed off yet")
        );
    }
    #[test]
    fn terminal_handoff_sends_only_the_verified_stock_decline() {
        let project = PathBuf::from("/project");
        let id = RequestId::Number(7);
        let (tx, received) = std::sync::mpsc::channel();
        let mut store = Store::remote_client(
            Profile {
                project,
                route: Route::CODEX_SUBSCRIPTION,
                provider: "openai".into(),
            },
            move |action, token| {
                tx.send((action, token)).unwrap();
                Ok("my-local-receipt".into())
            },
        );
        let mut view = AskView {
            changes: Vec::new(),
            id: id.clone(),
            token: "new-ask".into(),
            thread: Some("t".into()),
            turn: None,
            item: None,
            choices: vec!["Cancel turn".into(), "Allow once".into(), "Decline".into()],
            choice_details: vec![],
            command: Some(CommandApproval {
                command: "sudo id".into(),
                cwd: Some("/tool-directory".into()),
                decline: 2,
                allow_once: None,
                codex_execution: None,
            }),
            title: "Run command".into(),
            detail: String::new(),
            questions: vec![],
            held_for_parent: false,
            lock_screen: None,
            secret: None,
        };
        store
            .apply_change(Change::Asks {
                asks: vec![view.clone()],
            })
            .unwrap();
        assert!(store.decline_reviewed_command(&id, "stale-ask").is_err());
        assert!(received.try_recv().is_err());
        assert_eq!(
            store.decline_reviewed_command(&id, "new-ask").unwrap(),
            "my-local-receipt"
        );
        let (action, token) = received.try_recv().unwrap();
        assert!(matches!(action, Action::AnswerAsk(RequestId::Number(7), 2)));
        assert_eq!(token.as_deref(), Some("new-ask"));
        view.command = None;
        store
            .apply_change(Change::Asks { asks: vec![view] })
            .unwrap();
        assert!(store.decline_reviewed_command(&id, "new-ask").is_err());
        assert!(received.try_recv().is_err());
    }

    #[test]
    fn a_paired_replica_keeps_only_a_valid_lock_screen_pair() {
        let mut store = Store::remote_client(
            Profile {
                project: "/p".into(),
                route: Route::CODEX_SUBSCRIPTION,
                provider: "openai".into(),
            },
            |_, _| Ok("sent".into()),
        );
        let pair = LockScreenDecisions {
            allow_once: 0,
            deny: 1,
        };
        let mut view = AskView {
            changes: Vec::new(),
            command: None,
            id: RequestId::Number(1),
            token: "t".into(),
            thread: Some("t".into()),
            turn: None,
            item: None,
            choice_details: vec![],
            title: "Run command".into(),
            detail: String::new(),
            choices: vec!["Allow once".into(), "Deny".into()],
            questions: vec![],
            held_for_parent: false,
            lock_screen: Some(pair),
            secret: None,
        };
        store
            .apply_change(Change::Asks {
                asks: vec![view.clone()],
            })
            .unwrap();
        assert_eq!(store.asks()[0].lock_screen, Some(pair));

        for (choices, questions, pair) in [
            (
                vec![
                    "Allow once".to_owned(),
                    "Deny".to_owned(),
                    "Cancel turn".to_owned(),
                ],
                vec![],
                pair,
            ),
            (
                vec!["Allow once".to_owned(), "Deny".to_owned()],
                vec![],
                LockScreenDecisions {
                    allow_once: 2,
                    deny: 1,
                },
            ),
            (
                vec!["Only decision".to_owned()],
                vec![],
                LockScreenDecisions {
                    allow_once: 0,
                    deny: 0,
                },
            ),
            (
                vec!["Allow once".to_owned(), "Deny".to_owned()],
                vec![Question {
                    id: "q".into(),
                    question: "Which file?".into(),
                    header: "File".into(),
                    is_other: false,
                    is_secret: false,
                    multi_select: false,
                    options: None,
                }],
                pair,
            ),
        ] {
            view.choices = choices;
            view.questions = questions;
            view.lock_screen = Some(pair);
            store
                .apply_change(Change::Asks {
                    asks: vec![view.clone()],
                })
                .unwrap();
            assert_eq!(
                store.asks()[0].lock_screen,
                None,
                "the replica validates in-bounds, distinct decisions and no questions"
            );
        }
    }

    #[test]
    fn only_the_opening_requests_own_error_cancels_the_auto_select() {
        let route = Route::CODEX_SUBSCRIPTION;
        let mut store = Store::remote_client(
            Profile {
                project: "/p".into(),
                route: route.clone(),
                provider: "openai".into(),
            },
            |_, _| Ok("opening".into()),
        );
        let scope = crate::host_protocol::Scope {
            project: "/p".into(),
            route,
        };
        store.dispatch(Action::ForkThread("source".into())).unwrap();
        assert!(store.opening_thread());
        for id in [None, Some("another-request".to_owned())] {
            store
                .apply_host(Server::Error {
                    id,
                    message: "unrelated".into(),
                })
                .unwrap();
            assert!(store.opening_thread(), "an unrelated error keeps waiting");
        }
        store
            .apply_host(Server::Opened {
                id: "another-request".into(),
                scope: scope.clone(),
                thread: "wrong".into(),
            })
            .unwrap();
        assert_eq!(
            store.selected(),
            None,
            "another request's session is not selected"
        );
        store
            .apply_host(Server::Opened {
                id: "opening".into(),
                scope: scope.clone(),
                thread: "new".into(),
            })
            .unwrap();
        assert_eq!(store.selected(), Some("new"));
        assert!(!store.opening_thread());
        store.dispatch(Action::ForkThread("source".into())).unwrap();
        store
            .apply_host(Server::Error {
                id: Some("opening".into()),
                message: "refused".into(),
            })
            .unwrap();
        assert!(!store.opening_thread(), "its own error stops the wait");
    }

    #[test]
    fn an_optional_live_output_rate_does_not_become_timeline_state() {
        use crate::host_protocol::Timeline;
        use serde_json::json;

        let mut store = Store::remote_client(profile(), |_, _| Ok("sent".into()));
        store.state = Connection::Ready;
        store
            .apply_change(Change::Transcript {
                thread: "lead".into(),
                timeline: Timeline {
                    detail: json!({"active": "turn", "ready": true}),
                    items: vec![TimelineItem {
                        turn: "turn".into(),
                        id: "reply".into(),
                        role: "assistant".into(),
                        revision: 1,
                        text: "Writing a reply".into(),
                        detail: Value::Null,
                    }],
                    ..Default::default()
                },
            })
            .unwrap();

        let now = Instant::now();
        assert!(store.output_rate("lead", now).is_none());
        let apply_rate = |store: &mut Store, turn| {
            store
                .apply_change(Change::TimelineState {
                    thread: "lead".into(),
                    detail: json!({"output_rate": {
                        "turn": turn, "item": "reply",
                        "estimate": {"tokens_per_second": 42, "levels": [2, 3, 4, 3]},
                    }}),
                })
                .unwrap()
        };
        apply_rate(&mut store, "prior");
        assert!(store.output_rate("lead", now).is_none());

        apply_rate(&mut store, "turn");
        let (rate, expires) = store.output_rate("lead", now).unwrap();
        assert_eq!(rate.label(), "~42 tok/s");
        assert!(store.output_rate("lead", expires).is_none());
        assert!(
            store
                .transcript("lead")
                .unwrap()
                .host_detail
                .get("output_rate")
                .is_none()
        );

        store
            .apply_change(Change::TimelineState {
                thread: "lead".into(),
                detail: json!({"active": null}),
            })
            .unwrap();
        assert!(store.output_rate("lead", now).is_none());
    }

    #[test]
    fn reporting_an_error_opens_its_own_session_and_keeps_the_existing_draft() {
        let (sent, received) = std::sync::mpsc::channel();
        let mut store = Store::remote_client(profile(), move |action, approval| {
            sent.send((action, approval)).unwrap();
            Ok("report".into())
        });
        let mut state = scope_state(page(0, 1));
        state.capabilities = vec!["start".into()];
        let scope = state.scope.clone();
        store
            .apply_host(Server::Snapshot {
                cursor: crate::host_protocol::Cursor {
                    epoch: "e".into(),
                    seq: 1,
                },
                scopes: vec![state],
            })
            .unwrap();
        store.select_replica("t00000");
        store.edit(None, "My unsent draft".into());
        store
            .start_error_report("Diagnostic prompt".into())
            .unwrap();
        assert!(store.start_error_report("Duplicate".into()).is_err());
        let (read, _) = received.try_recv().unwrap();
        assert!(matches!(read, Action::ReadItems(..)));
        let (action, approval) = received.try_recv().unwrap();
        assert!(matches!(action, Action::SendText(None, text) if text == "Diagnostic prompt"));
        assert!(approval.is_none());
        assert!(received.try_recv().is_err());
        assert_eq!(store.draft(None), "My unsent draft");
        assert!(store.opening_thread());
        store
            .apply_host(Server::Opened {
                id: "report".into(),
                scope,
                thread: "troubleshooting".into(),
            })
            .unwrap();
        assert_eq!(store.selected(), Some("troubleshooting"));
        assert_eq!(store.draft(None), "My unsent draft");
    }

    fn page(from: usize, to: usize) -> Vec<SessionView> {
        (from..to)
            .map(|n| SessionView {
                id: format!("t{n:05}"),
                title: format!("T{n}"),
                parent: None,
                updated_at: 0,
                status: "idle".into(),
                capabilities: vec![],
                detail: serde_json::json!({
                    "row": {"id": format!("t{n:05}"), "cwd": "/p", "modelProvider": "openai",
                        "model": null, "name": null, "preview": format!("T{n}"),
                        "updatedAt": 0, "status": null, "parentThreadId": null,
                        "agentNickname": null},
                    "order": (100_000 - n).to_string(),
                }),
            })
            .collect()
    }
    #[test]
    fn late_side_chat_reply_cannot_reopen_a_cleared_session_or_edit_the_draft() {
        use crate::side_chat::*;
        let mut store = Store::remote_client(profile(), |_, _| Ok("q".into()));
        let mut sessions = page(0, 1);
        sessions[0]
            .capabilities
            .push(crate::host_protocol::SIDE_CHAT_CAPABILITY.into());
        let scope = scope_state(vec![]).scope;
        store.apply_host(snapshot(1, sessions)).unwrap();
        let id = "t00000";
        store.edit(Some(id), "Keep this draft".into());
        store.open_side_chat(id, SideChatAnchor::General);
        assert!(store.ask_side_chat(id, "Why?".into()));
        assert!(store.review_command(id, Action::CloseSideChat(id.into())));
        store
            .apply_host(Server::ReviewResult {
                id: "q".into(),
                scope,
                thread: id.into(),
                result: Box::new(ReviewResult::Chat(SideChatSession {
                    id: "late".into(),
                    anchor: SideChatAnchor::General,
                    status: SideChatStatus::Ready,
                    messages: vec![],
                    error: None,
                })),
            })
            .unwrap();
        assert!(store.review_tools(id).unwrap().chat.is_none());
        assert_eq!(store.draft(Some(id)), "Keep this draft");
        assert!(store.contexts(Some(id)).is_empty());
    }
    fn scope_state(sessions: Vec<SessionView>) -> ScopeState {
        let route = Route::CODEX_SUBSCRIPTION;
        ScopeState {
            scope: crate::host_protocol::Scope {
                project: "/p".into(),
                route,
            },
            connection: "ready".into(),
            capabilities: vec![],
            sessions,
            asks: vec![],
            transcripts: Default::default(),
            detail: serde_json::json!({"more": true}),
            synced: Default::default(),
        }
    }
    #[test]
    fn a_fresh_snapshot_keeps_the_paged_in_catalog_length() {
        use std::sync::{Arc, Mutex};
        let asked = Arc::new(Mutex::new(0usize));
        let counter = asked.clone();
        let mut store = Store::remote_client(
            Profile {
                project: "/p".into(),
                route: Route::CODEX_SUBSCRIPTION,
                provider: "openai".into(),
            },
            move |action, _| {
                if matches!(action, Action::MoreThreads) {
                    *counter.lock().unwrap() += 1;
                }
                Ok("sent".into())
            },
        );
        let snapshot = |sessions| Server::Snapshot {
            cursor: crate::host_protocol::Cursor {
                epoch: "e".into(),
                seq: 1,
            },
            scopes: vec![scope_state(sessions)],
        };
        let delta = |changes| Server::Delta {
            cursor: crate::host_protocol::Cursor {
                epoch: "e".into(),
                seq: 2,
            },
            scope: crate::host_protocol::Scope {
                project: "/p".into(),
                route: Route::CODEX_SUBSCRIPTION,
            },
            changes,
        };
        store.apply_host(snapshot(page(0, 50))).unwrap();
        for n in 1..5 {
            let rows = page(n * 50, n * 50 + 50);
            store
                .apply_host(delta(
                    rows.into_iter()
                        .map(|session| Change::Session { session })
                        .collect(),
                ))
                .unwrap();
        }
        assert_eq!(store.threads().len(), 250);
        assert_eq!(*asked.lock().unwrap(), 0);
        // The client fell behind the replay window: the host sends a fresh snapshot.
        store.apply_host(snapshot(page(0, 50))).unwrap();
        assert_eq!(store.threads().len(), 50, "the snapshot itself is short");
        assert_eq!(*asked.lock().unwrap(), 1, "asks for the next page at once");
        // A delta that is not a page does not ask again while the page is in flight.
        store.apply_host(delta(vec![])).unwrap();
        assert_eq!(*asked.lock().unwrap(), 1);
        for n in 1..5 {
            let rows = page(n * 50, n * 50 + 50);
            store
                .apply_host(delta(
                    rows.into_iter()
                        .map(|session| Change::Session { session })
                        .collect(),
                ))
                .unwrap();
        }
        let ids: Vec<_> = store.threads().iter().map(|r| r.id.clone()).collect();
        assert_eq!(ids.len(), 250, "no row lost or duplicated");
        assert_eq!(ids[249], "t00249");
        assert_eq!(
            *asked.lock().unwrap(),
            4,
            "one request per missing page, then stop"
        );
        store.apply_host(delta(vec![])).unwrap();
        assert_eq!(*asked.lock().unwrap(), 4);
    }

    fn profile() -> Profile {
        Profile {
            project: "/p".into(),
            route: Route::CODEX_SUBSCRIPTION,
            provider: "openai".into(),
        }
    }

    #[test]
    fn custom_acp_profiles_are_excluded_from_review_choices_and_fleet_starts() {
        use crate::fleet::{BoardState, FleetAction, FleetKind};

        let (store, _) = counting_replica();
        let custom = Route::acp_profile("custom");
        let stock = crate::runtime::Runtime::Antigravity.route(None);
        let routes = vec![Route::CODEX_SUBSCRIPTION, stock.clone(), custom.clone()];
        let choices = store.review_choices("lead", routes.clone());
        assert_eq!(
            choices,
            vec![(Route::CODEX_SUBSCRIPTION, None), (stock, None)]
        );

        let mut board = BoardState::default();
        board.hosts.push(("parent".into(), "Local".into()));
        let mut targets: Vec<_> = board.choices(choices).into_iter().map(|(_, t)| t).collect();
        let valid = |targets| {
            FleetAction::Start {
                kind: FleetKind::FanOut,
                prompt: "Compare".into(),
                targets,
            }
            .valid(|route| routes.contains(route))
        };
        assert!(valid(targets.clone()));
        targets[1].route = custom;
        assert!(!valid(targets));
    }

    #[test]
    fn a_document_stays_in_the_draft_when_the_host_only_accepts_images() {
        let (mut store, _) = counting_replica();
        store
            .apply_change(Change::State {
                connection: "ready".into(),
                capabilities: vec!["start".into(), "attach_image".into()],
                detail: serde_json::json!({}),
            })
            .unwrap();
        assert!(store.replica_can_attach_image(None));
        assert!(!store.replica_can_attach_file(None));
        store.attach_image(
            None,
            crate::mentions::ImageInput::Document {
                name: "Plan.pdf".into(),
                data: "YQ==".into(),
            },
        );
        assert!(
            store
                .submit(None)
                .unwrap_err()
                .to_string()
                .contains("file uploads")
        );
        assert_eq!(store.draft_images(None)[0].label(), "Plan.pdf");
    }

    #[test]
    fn composer_panels_follow_selection_and_queue_uses_attachment_capabilities() {
        use crate::mentions::{ComposerTool, ImageInput};
        let mut s = Store::remote_client(profile(), |_, _| Ok("receipt".into()));
        s.apply_host(snapshot(1, page(0, 30))).unwrap();
        let id = "t00000";
        s.select_replica(id);
        s.use_tool(Some(id), ComposerTool::ShowStash);
        s.use_tool(Some(id), ComposerTool::Preview(0));
        assert!(s.dismiss_composer_layer(Some(id)));
        assert!(s.composer_layer_open(Some(id)));
        s.select_replica("t00001");
        assert!(!s.composer_layer_open(Some("t00001")));
        s.use_tool(Some("t00001"), ComposerTool::ShowStash);
        s.new_session();
        assert!(!s.composer_layer_open(None));
        s.remote_mut().caps.insert(
            id.into(),
            vec![crate::host_protocol::PROMPT_QUEUE_CAPABILITY.into()],
        );
        s.transcripts.entry(id.into()).or_default().active_turn = Some("turn".into());
        s.attach_image(
            Some(id),
            ImageInput::Document {
                name: "file.txt".into(),
                data: "YQ==".into(),
            },
        );
        assert!(s.can_queue(id));
        assert!(s.queue_action(id).is_none());
        s.remote_mut()
            .caps
            .get_mut(id)
            .unwrap()
            .push("attach_file".into());
        assert!(s.queue_action(id).is_some());
        assert!(s.references(Some(id), "session", []).len() <= 24);
    }
    #[test]
    fn editing_an_attachment_only_prompt_keeps_the_label_out_of_the_draft() {
        use crate::mentions::{ComposerContext, ComposerTool};
        let mut s = Store::remote_client(profile(), |_, _| Ok("edit".into()));
        s.apply_change(Change::State {
            connection: "ready".into(),
            capabilities: vec![],
            detail: serde_json::json!({"prompt_queue":{"t":[{"id":"q","text":"","preview":"notes.txt"}]}}),
        })
        .unwrap();
        let owner = Some("t");
        assert_eq!(
            s.tools(owner, false)[0].preview.as_deref(),
            Some("#1  notes.txt")
        );
        s.use_tool(owner, ComposerTool::Edit("q".into()));
        assert_eq!(s.draft(owner), "");
        s.edit(owner, "cancelled".into());
        assert!(s.dismiss_composer_layer(owner));
        assert!(s.draft(owner).is_empty());
        s.use_tool(owner, ComposerTool::Edit("q".into()));
        s.edit(owner, "saved".into());
        s.contexts_mut(owner).push(ComposerContext::MessageQuote {
            role: "user".into(),
            excerpt: "note".into(),
        });
        let action = s.use_tool(owner, ComposerTool::Save("q".into())).unwrap();
        s.dispatch(action).unwrap();
        s.apply_host(Server::Ack { id: "edit".into() }).unwrap();
        assert!(s.draft(owner).is_empty() && s.contexts(owner).len() == 1);
    }
    fn outbox_replica(
        epoch: &str,
        enabled: bool,
    ) -> (Store, std::sync::mpsc::Receiver<(String, Action)>) {
        use crate::host_protocol::{Cursor, OUTBOX_DEDUPE, PROMPT_QUEUE_CAPABILITY};

        let mut s = Store::remote_client(profile(), |_, _| panic!("fresh ID"));
        s.set_outbox_dedupe(enabled);
        s.remote_mut().resume.applied = Some(Cursor {
            epoch: epoch.into(),
            seq: 1,
        });
        s.state = Connection::Ready;
        s.remote_mut().caps.insert(
            "t".into(),
            vec![PROMPT_QUEUE_CAPABILITY.into(), OUTBOX_DEDUPE.into()],
        );
        s.transcripts.entry("t".into()).or_default().active_turn = Some("running".into());
        let (tx, rx) = std::sync::mpsc::channel();
        s.remote_mut().outbox_writer = Some(Box::new(move |id, action| {
            tx.send((id, action)).unwrap();
            Ok(())
        }));
        (s, rx)
    }
    fn follow_up(s: &mut Store) -> crate::mentions::QueuedPrompt {
        s.edit(Some("t"), "follow up".into());
        let d = s.drafts.get_mut(&Some("t".into())).unwrap();
        d.contexts
            .push(crate::mentions::ComposerContext::MessageQuote {
                role: "User".into(),
                excerpt: "quote".into(),
            });
        d.images.push(crate::mentions::ImageInput::Document {
            name: "note.txt".into(),
            data: "YWJj".into(),
        });
        let q = d.payload();
        crate::mentions::QueuedPrompt {
            id: "q1".into(),
            created_at: 123,
            ..q
        }
    }

    #[test]
    fn rejected_queue_replay_keeps_payload_and_newer_draft() {
        // The running turn ends between local replay and host processing.
        let (mut offline, _) = outbox_replica("a", true);
        offline.state = Connection::Closed("offline".into());
        let q = follow_up(&mut offline);
        let before = offline
            .prepare_outbox(Some("t"), 42, Some(q.clone()))
            .unwrap();
        offline.hold_offline(Some("t"), Some(q.clone()));
        offline.drafts.insert(
            Some("t".into()),
            compose::Draft::with_input("new draft".into(), vec![]),
        );
        let (mut next, rx) = outbox_replica("a", true);
        next.recover_replica(&mut offline);
        next.reconcile_unconfirmed();
        let (key, Action::QueuePrompt(_, sent)) = rx.try_recv().unwrap() else {
            panic!()
        };
        assert_eq!(sent, q);
        assert_eq!(key, before.outbox.as_ref().unwrap().request);
        next.transcripts.get_mut("t").unwrap().active_turn = None;
        next.apply_host(Server::Error {
            id: Some(key),
            message: "Turn ended".into(),
        })
        .unwrap();
        next.reconcile_unconfirmed();
        assert_eq!(next.notice(), Some("Turn ended"));
        assert_eq!(next.draft(Some("t")), "new draft");
        assert_eq!(next.outbox_status(Some("t")), Some((1, true, true)));
        assert!(matches!(next.returned_queue("t"), Some(Action::QueuePrompt(_, p)) if p == q));
        let mut rejected = before;
        rejected.outbox.as_mut().unwrap().rejection = Some("Turn ended".into());
        assert_eq!(next.unconfirmed_sends(), [rejected.clone()]);
        let (mut restarted, rx) = outbox_replica("a", true);
        restarted.restore_unconfirmed_sends(vec![rejected]);
        restarted.reconcile_unconfirmed();
        assert!(rx.try_recv().is_err());
        assert_eq!(restarted.queue_rejection(Some("t")), Some("Turn ended"));
        assert!(matches!(restarted.returned_queue("t"), Some(Action::QueuePrompt(_, p)) if p == q));
        restarted.dismiss_returned(Some("t"));
        assert!(restarted.unconfirmed_sends().is_empty());
    }

    #[test]
    fn mobile_outbox_relaunch_preserves_queue_payload_and_reuses_only_negotiated_ids() {
        let (mut s, rx) = outbox_replica("a", true);
        let q = follow_up(&mut s);
        let before = s.prepare_outbox(Some("t"), 42, Some(q.clone())).unwrap();
        s.dispatch(Action::QueuePrompt("t".into(), q.clone()))
            .unwrap();
        let (id, _) = rx.try_recv().unwrap();
        assert_eq!(s.unconfirmed_sends(), std::slice::from_ref(&before));
        assert!(s.unsent_drafts().is_empty());
        for edit in ["", "different draft"] {
            let (mut old, _) = outbox_replica("a", true);
            old.edit(Some("t"), "follow up".into());
            old.prepare_outbox(Some("t"), 42, Some(q.clone())).unwrap();
            old.hold_offline(Some("t"), Some(q.clone()));
            old.edit(Some("t"), edit.into());
            let (mut next, rx) = outbox_replica("a", true);
            next.recover_replica(&mut old);
            assert_eq!(next.unconfirmed_sends(), std::slice::from_ref(&before));
            assert!(matches!(next.returned_queue("t"),Some(Action::QueuePrompt(_,p)) if p==q));
            if !edit.is_empty() {
                assert_eq!(next.unsent_drafts(), [(Some("t".into()), edit.to_owned())]);
            }
            next.reconcile_unconfirmed();
            let (key, Action::QueuePrompt(_, sent)) = rx.try_recv().unwrap() else {
                panic!()
            };
            assert_eq!(key, id);
            assert_eq!(sent, q);
            next.apply_host(Server::Ack { id: key }).unwrap();
            assert_eq!(next.draft(Some("t")), edit);
            assert!(next.unconfirmed_sends().is_empty());
        }
        for (epoch, enabled) in [("a", false), ("b", true), ("a", true)] {
            let (mut next, rx) = outbox_replica(epoch, enabled);
            next.restore_unconfirmed_sends(
                serde_json::from_slice(&serde_json::to_vec(&[&before]).unwrap()).unwrap(),
            );
            next.reconcile_unconfirmed();
            if enabled && epoch == "a" {
                let (key, Action::QueuePrompt(_, p)) = rx.try_recv().unwrap() else {
                    panic!()
                };
                assert_eq!(p, q);
                assert_eq!(key, id);
                next.apply_host(Server::Ack { id: key }).unwrap();
                assert!(next.unconfirmed_sends().is_empty());
            } else {
                assert!(rx.try_recv().is_err());
                assert_eq!(next.outbox_status(Some("t")), Some((1, true, true)));
                assert_eq!(next.unconfirmed_sends(), std::slice::from_ref(&before));
            }
        }
    }

    #[test]
    fn a_queue_receipt_cannot_consume_a_newer_private_draft() {
        let mut store = Store::remote_client(profile(), |_, _| Ok("receipt".into()));
        store
            .apply_change(Change::State {
                connection: "ready".into(),
                capabilities: vec![],
                detail: serde_json::json!({}),
            })
            .unwrap();
        store.transcripts.entry("t".into()).or_default().active_turn = Some("turn".into());
        store
            .remote_mut()
            .caps
            .insert("t".into(), vec!["steer".into()]);
        store.edit(Some("t"), "private".into());
        assert!(store.queue_action("t").is_none());
        assert!(store.can_steer("t"));
        store
            .remote_mut()
            .caps
            .get_mut("t")
            .unwrap()
            .push(crate::host_protocol::PROMPT_QUEUE_CAPABILITY.into());
        assert!(!store.prefers_queue(Some("t"), false));
        store.remote_mut().caps.get_mut("t").unwrap().remove(0);
        assert!(store.prefers_queue(Some("t"), false));
        for newer in [true, false] {
            let action = store.queue_action("t").unwrap();
            store.dispatch(action).unwrap();
            assert!(store.queue_action("t").is_none());
            assert!(store.unconfirmed_sends().is_empty());
            if newer {
                store.edit(Some("t"), "newer".into());
            }
            store
                .apply_host(Server::Ack {
                    id: "receipt".into(),
                })
                .unwrap();
            assert_eq!(store.draft(Some("t")), if newer { "newer" } else { "" });
        }
    }

    #[test]
    fn only_a_scope_that_advertises_access_offers_the_next_mode() {
        let mut store = Store::remote_client(profile(), |_, _| Ok("id".into()));
        let state = |capabilities: Vec<String>| Change::State {
            connection: "ready".into(),
            capabilities,
            detail: serde_json::json!({}),
        };
        store.apply_change(state(vec!["start".into()])).unwrap();
        assert!(!store.can_change_next_access());
        store
            .apply_change(state(vec!["start".into(), "access".into()]))
            .unwrap();
        assert!(store.can_change_next_access());
    }

    #[test]
    fn draft_access_never_supplies_an_existing_threads_mode() {
        use crate::runtime::{Access, Runtime};
        use serde_json::json;

        for runtime in [
            Runtime::Codex,
            Runtime::Claude,
            Runtime::Antigravity,
            Runtime::OpenCode,
        ] {
            let mut store = Store::remote_client(
                Profile {
                    route: runtime.route(None),
                    ..profile()
                },
                |_, _| Ok("id".into()),
            );
            let yolo = crate::modes::Level::Yolo.preset(runtime);
            let read = crate::modes::Level::Read.preset(runtime);
            store
                .apply_change(Change::State {
                    connection: "ready".into(),
                    capabilities: vec!["start".into(), "access".into()],
                    detail: json!({"next_access": yolo}),
                })
                .unwrap();
            assert!(store.can_change_next_access());
            assert_eq!(store.displayed_access(None), Some(yolo));

            let mut session = page(0, 1).remove(0);
            session.status = "needs_input".into();
            session.capabilities = vec!["open".into(), "stop".into()];
            session.detail["access"] = json!(read);
            store
                .apply_change(Change::Session {
                    session: session.clone(),
                })
                .unwrap();
            assert!(!store.can_change_access(&session.id));
            assert_eq!(store.displayed_access(Some(&session.id)), Some(read));

            session.detail["access"] = Value::Null;
            store
                .apply_change(Change::Session {
                    session: session.clone(),
                })
                .unwrap();
            assert_eq!(store.displayed_access(Some(&session.id)), None);

            if runtime == Runtime::Claude {
                session.detail["resume_access"] = json!(Access::Plan);
                let id = session.id.clone();
                store.apply_change(Change::Session { session }).unwrap();
                assert_eq!(store.displayed_access(Some(&id)), Some(Access::Plan));
            }
        }
    }

    #[test]
    fn an_unopened_thread_uses_its_saved_model_and_no_draft_options() {
        use serde_json::json;
        let mut store = Store::remote_client(profile(), |_, _| Ok("id".into()));
        let mut session = page(0, 1).remove(0);
        session.detail["row"]["model"] = json!("saved-model");
        session.detail["options"] = json!({"model": "live-model", "effort": "low", "tier": null});
        store.apply_change(Change::State {
            connection: "ready".into(),
            capabilities: vec![],
            detail: json!({"default_options": {"model": "draft-model", "effort": "high", "tier": "fast"}}),
        }).unwrap();
        store
            .apply_change(Change::Session {
                session: session.clone(),
            })
            .unwrap();
        assert_eq!(store.options(Some(&session.id)).model, "live-model");

        session.detail["options"] = Value::Null;
        store
            .apply_change(Change::Session {
                session: session.clone(),
            })
            .unwrap();
        let options = store.options(Some(&session.id));
        assert_eq!(options.model, "saved-model");
        assert_eq!(options.effort, None);
        assert_eq!(options.tier, None);
        assert!(store.options(Some("unreported")).model.is_empty());
        assert_eq!(store.options(None).model, "draft-model");
    }

    #[test]
    fn a_host_session_projects_its_planned_resume_mode_and_session_choices() {
        let mut store = Store::remote_client(profile(), |_, _| Ok("id".into()));
        let mut sessions = page(0, 1);
        sessions[0].detail["access"] = serde_json::json!("yolo");
        store.apply_host(snapshot(1, sessions.clone())).unwrap();
        assert_eq!(
            store.applied_access(Some("t00000")),
            Some(crate::runtime::Access::Yolo)
        );

        sessions[0].detail["access"] = serde_json::Value::Null;
        sessions[0].detail["resume_access"] = serde_json::json!("plan");
        store
            .apply_change(Change::Session {
                session: sessions.remove(0),
            })
            .unwrap();
        assert_eq!(store.applied_access(Some("t00000")), None);
        assert_eq!(
            store.claude_resume_access("t00000"),
            Some(crate::runtime::Access::Plan)
        );

        let mut sessions = page(0, 1);
        sessions[0].detail["access_choices"] = serde_json::json!(["default", "plan"]);
        store.apply_host(snapshot(2, sessions.clone())).unwrap();
        assert_eq!(
            store.host_access_choices("t00000"),
            Some(
                &[
                    crate::runtime::Access::Default,
                    crate::runtime::Access::Plan
                ][..]
            )
        );

        // The host withdrew the negotiated list; it must not leave stale choices.
        sessions[0].detail = serde_json::json!({});
        store.apply_host(snapshot(3, sessions)).unwrap();
        assert_eq!(store.host_access_choices("t00000"), None);
        assert_eq!(store.claude_resume_access("t00000"), None);
    }

    #[test]
    fn a_host_start_sets_the_default_without_clamping_an_explicit_mode() {
        let mut store = Store::remote_client(profile(), |_, _| Ok("id".into()));
        assert_eq!(store.starting_default(), None);
        assert_eq!(store.starting_ceiling(), None);
        store.set_host_start(Some(crate::modes::Level::Write));
        assert_eq!(store.starting_default(), Some(crate::modes::Level::Write));
        assert_eq!(store.starting_ceiling(), None);
        assert_eq!(
            store.next_access(),
            Some(crate::runtime::Access::Workspace),
            "a host default applies when no mode was explicitly chosen"
        );
        // Any explicit mode the operator chooses (lower OR higher, including YOLO) wins.
        store.next_preset = Some(crate::runtime::Access::ReadOnly);
        assert_eq!(store.next_access(), Some(crate::runtime::Access::ReadOnly));
        store.next_preset = Some(crate::runtime::Access::Yolo);
        assert_eq!(store.next_access(), Some(crate::runtime::Access::Yolo));
    }

    #[test]
    fn a_live_host_start_follows_the_signed_scope_detail() {
        use crate::modes::Level;
        use crate::runtime::Access;
        let mut store = Store::remote_client(profile(), |_, _| Ok("id".into()));
        // The signed Hello published AlwaysRead before the first scope state.
        store.set_host_start(Some(Level::Read));
        let state = |default_level: Value, next: Value| Change::State {
            connection: "ready".into(),
            capabilities: vec!["start".into(), "access".into()],
            detail: serde_json::json!({
                "starting_default": default_level,
                "next_access": next
            }),
        };

        store
            .apply_change(state(
                serde_json::json!("read"),
                serde_json::json!("read_only"),
            ))
            .unwrap();
        assert_eq!(store.starting_default(), Some(Level::Read));
        assert_eq!(store.starting_ceiling(), None);
        assert_eq!(store.next_access(), Some(Access::ReadOnly));

        // AlwaysWrite updates the default while preserving an explicit draft choice.
        store
            .apply_change(state(serde_json::json!("write"), serde_json::json!("yolo")))
            .unwrap();
        assert_eq!(store.starting_default(), Some(Level::Write));
        assert_eq!(store.starting_ceiling(), None);
        assert_eq!(store.next_access(), Some(Access::Yolo));
        store
            .apply_change(state(
                serde_json::json!("write"),
                serde_json::json!("workspace"),
            ))
            .unwrap();
        assert_eq!(store.next_access(), Some(Access::Workspace));

        // Follow interface publishes an explicit null, which clears the old
        // default instead of leaving it stuck.
        store
            .apply_change(state(Value::Null, serde_json::json!("auto_review")))
            .unwrap();
        assert_eq!(store.starting_default(), None);
        assert_eq!(store.starting_ceiling(), None);
        assert_eq!(store.next_access(), Some(Access::AutoReview));

        // A patch that leaves both out keeps them.
        store
            .apply_change(state(serde_json::json!("read"), serde_json::json!("yolo")))
            .unwrap();
        store
            .apply_change(Change::State {
                connection: "ready".into(),
                capabilities: vec!["start".into()],
                detail: serde_json::json!({"notice": "saved"}),
            })
            .unwrap();
        assert_eq!(store.starting_default(), Some(Level::Read));
        assert_eq!(store.starting_ceiling(), None);
        assert_eq!(store.next_access(), Some(Access::Yolo));
        // A null clears the default; leaving it out of the next patch keeps it cleared.
        store
            .apply_change(state(Value::Null, serde_json::json!("yolo")))
            .unwrap();
        store
            .apply_change(Change::State {
                connection: "ready".into(),
                capabilities: vec!["start".into()],
                detail: serde_json::json!({"notice": null}),
            })
            .unwrap();
        assert_eq!(store.starting_default(), None);
    }

    #[test]
    fn antigravity_image_ack_waits_for_the_matching_acp_result() {
        let mut profile = profile();
        profile.route.runtime = crate::runtime::Runtime::Antigravity;
        for accepted in [false, true] {
            let mut store = Store::remote_client(profile.clone(), |_, _| Ok("from-phone".into()));
            let mut row = page(0, 1).pop().unwrap();
            row.capabilities = vec!["send".into(), "attach_image".into()];
            let owner = Some(row.id.as_str());
            store.apply_session(row.clone());
            store.edit(owner, "Review screenshot".into());
            store.attach_image(
                owner,
                crate::mentions::ImageInput::Clipboard(
                    "image/png".into(),
                    "data:image/png;base64,Zm9v".into(),
                ),
            );
            store.submit(owner).unwrap();
            store
                .apply_host(Server::Ack {
                    id: "from-phone".into(),
                })
                .unwrap();
            let mut result = row.clone();
            result.capabilities = vec!["steer".into(), "stop".into()];
            store.apply_session(result.clone());
            assert!(store.can_send(owner) && !store.sending(owner));
            store.edit(owner, "Next edit".into());
            let mut reconnected =
                Store::remote_client(profile.clone(), |_, _| panic!("unexpected resend"));
            reconnected.recover_from(&mut store);
            let mut store = reconnected;
            result.detail["image_result"] =
                serde_json::json!({"request":"another-phone", "accepted":false});
            store.apply_session(result.clone());
            assert!(store.draft_images(owner).is_empty());
            result.detail["image_result"] =
                serde_json::json!({"request":"from-phone", "accepted":accepted});
            store.apply_session(result.clone());
            store.apply_session(result);
            assert!(!store.pending_input(owner));
            assert_eq!(store.draft_images(owner).len(), usize::from(!accepted));
            assert_eq!(
                store.draft(owner),
                if accepted {
                    "Next edit"
                } else {
                    "Review screenshot\nNext edit"
                }
            );
        }
    }

    fn phone_image(bytes: &str) -> crate::mentions::ImageInput {
        crate::mentions::ImageInput::Clipboard(
            "image/png".into(),
            format!("data:image/png;base64,{bytes}").into(),
        )
    }

    #[test]
    fn antigravity_image_result_identifies_a_send_whose_ack_was_lost() {
        let mut profile = profile();
        profile.route.runtime = crate::runtime::Runtime::Antigravity;
        for accepted in [false, true] {
            for replace_image in [false, true] {
                let mut old = Store::remote_client(profile.clone(), |_, _| Ok("my-upload".into()));
                old.remote_mut().scope_caps.push("start".into());
                old.edit(None, "Screenshot".into());
                old.attach_image(None, phone_image("YQ=="));
                old.submit(None).unwrap();

                let mut fresh =
                    Store::remote_client(profile.clone(), |_, _| panic!("unexpected resend"));
                fresh.recover_from(&mut old);
                assert_eq!(fresh.draft_images(None), [phone_image("YQ==")]);
                if replace_image {
                    fresh.remove_image(None, 0);
                    fresh.attach_image(None, phone_image("Yg=="));
                }
                let mut row = page(0, 1).pop().unwrap();
                row.detail["image_result"] =
                    serde_json::json!({"request":"other-upload","accepted":true});
                fresh.apply_session(row.clone());
                assert_eq!(fresh.draft(None), "Screenshot");
                row.detail["image_result"] =
                    serde_json::json!({"request":"my-upload","accepted":accepted});
                fresh.apply_session(row.clone());
                fresh.apply_session(row.clone());
                assert!(fresh.notice().is_none());
                if replace_image {
                    assert_eq!(fresh.draft(None), "Screenshot");
                    assert_eq!(fresh.draft_images(None), [phone_image("Yg==")]);
                } else {
                    assert!(fresh.draft(None).is_empty());
                    assert!(fresh.draft_images(None).is_empty());
                }
                if !accepted && !replace_image {
                    assert_eq!(fresh.draft(Some(&row.id)), "Screenshot");
                    assert_eq!(fresh.draft_images(Some(&row.id)), [phone_image("YQ==")]);
                } else {
                    assert!(fresh.draft(Some(&row.id)).is_empty());
                    assert!(fresh.draft_images(Some(&row.id)).is_empty());
                }
            }
        }
    }

    #[test]
    fn acknowledged_prompts_stay_out_of_the_composer_across_reconnects() {
        use crate::runtime::Runtime;
        for runtime in [
            Runtime::Codex,
            Runtime::Claude,
            Runtime::OpenCode,
            Runtime::Antigravity,
        ] {
            let mut profile = profile();
            profile.route = runtime.route((runtime == Runtime::OpenCode).then(|| "test".into()));
            for with_images in [false, true] {
                for owner in [None, Some("t00000")] {
                    let mut store =
                        Store::remote_client(profile.clone(), |_, _| Ok("from-phone".into()));
                    let mut row = page(0, 1).pop().unwrap();
                    row.capabilities.push("send".into());
                    store.apply_session(row.clone());
                    store.remote_mut().scope_caps.push("start".into());
                    store.edit(owner, "Review this".into());
                    if with_images {
                        store.attach_image(owner, phone_image("YQ=="));
                        store.attach_image(owner, phone_image("Yg=="));
                    }
                    store.submit(owner).unwrap();
                    store
                        .apply_host(Server::Ack {
                            id: "from-phone".into(),
                        })
                        .unwrap();
                    if owner.is_none() {
                        store
                            .apply_host(Server::Opened {
                                id: "from-phone".into(),
                                scope: crate::host_protocol::Scope {
                                    project: profile.project.clone(),
                                    route: profile.route.clone(),
                                },
                                thread: row.id.clone(),
                            })
                            .unwrap();
                    }
                    for _ in 0..2 {
                        let mut fresh = Store::remote_client(profile.clone(), |_, _| {
                            panic!("unexpected resend")
                        });
                        fresh.recover_from(&mut store);
                        store = fresh;
                        for composer in [None, Some(row.id.as_str())] {
                            assert_eq!(store.draft(composer), "", "{runtime:?}");
                            assert!(store.draft_images(composer).is_empty());
                        }
                        assert!(store.notice().is_none());
                    }
                    store.edit(Some(&row.id), "My next prompt".into());
                    row.detail["image_result"] =
                        serde_json::json!({"request":"from-phone", "accepted":true});
                    store.apply_session(row.clone());
                    assert_eq!(store.draft(Some(&row.id)), "My next prompt");
                    assert!(store.remote().unwrap().pending.is_empty());
                }
            }
        }
    }

    #[test]
    fn an_older_page_is_not_mistaken_for_an_unconfirmed_send_arriving() {
        use crate::host_protocol::{Timeline, TimelineItem};
        let user = |id: &str, text: &str| TimelineItem {
            turn: id.into(),
            id: id.into(),
            role: "user".into(),
            text: String::new(),
            detail: serde_json::json!({"UserMessage":{"content":[{"text":text,"path":null}]}}),
            revision: 1,
        };
        // The send never reached the host: the composer holds it again.
        let mut parked = Store::remote_client(profile(), |_, _| Ok("id".into()));
        parked.edit(Some("lead"), "Run the tests".into());
        let mut drafts = parked.take_replica_drafts().unwrap();
        drafts.unconfirmed.push(Unconfirmed {
            request: "lost".into(),
            owner: Some("lead".into()),
            text: "Run the tests".into(),
            images: vec![],
            seen: 0,
            after: None,
            rejection: None,
            queued: None,
        });
        let mut store = Store::remote_client(profile(), |_, _| Ok("id".into()));
        store.restore_replica_drafts(drafts);
        let delta = |changes| Server::Delta {
            cursor: crate::host_protocol::Cursor {
                epoch: "e".into(),
                seq: 1,
            },
            scope: crate::host_protocol::Scope {
                project: profile().project,
                route: profile().route,
            },
            changes,
        };
        store
            .apply_host(delta(vec![Change::Transcript {
                thread: "lead".into(),
                timeline: Timeline {
                    items: vec![user("late", "Something else")],
                    detail: serde_json::json!({"ready":true}),
                    hidden: 1,
                    synced: Default::default(),
                },
            }]))
            .unwrap();
        assert_eq!(store.draft(Some("lead")), "Run the tests");
        // The same words, sent long before, scroll into view.
        store
            .apply_host(delta(vec![Change::Older {
                thread: "lead".into(),
                items: vec![user("early", "Run the tests")],
                hidden: 0,
            }]))
            .unwrap();
        assert_eq!(store.draft(Some("lead")), "Run the tests");
        // The send arriving now does clear it.
        store
            .apply_host(delta(vec![Change::Items {
                thread: "lead".into(),
                items: vec![user("now", "Run the tests")],
            }]))
            .unwrap();
        assert_eq!(store.draft(Some("lead")), "");
    }

    #[test]
    fn a_send_that_arrived_is_recognised_in_a_shorter_window_after_reconnecting() {
        use crate::host_protocol::{Timeline, TimelineItem};
        let user = |id: &str, text: &str| TimelineItem {
            turn: id.into(),
            id: id.into(),
            role: "user".into(),
            text: String::new(),
            detail: serde_json::json!({"UserMessage":{"content":[{"text":text,"path":null}]}}),
            revision: 1,
        };
        // Sent after "last" while the client held two earlier copies of the same words.
        let mut parked = Store::remote_client(profile(), |_, _| Ok("id".into()));
        parked.edit(Some("lead"), "continue".into());
        let mut drafts = parked.take_replica_drafts().unwrap();
        drafts.unconfirmed.push(Unconfirmed {
            request: "lost".into(),
            owner: Some("lead".into()),
            text: "continue".into(),
            images: vec![],
            seen: 2,
            after: Some(crate::transcript::ItemKey {
                turn: "last".into(),
                item: "last".into(),
            }),
            rejection: None,
            queued: None,
        });
        let mut store = Store::remote_client(profile(), |_, _| Ok("id".into()));
        store.restore_replica_drafts(drafts);
        // The new connection's tail holds one of the earlier copies, the mark, and the send.
        store
            .apply_host(Server::Delta {
                cursor: crate::host_protocol::Cursor {
                    epoch: "e".into(),
                    seq: 1,
                },
                scope: crate::host_protocol::Scope {
                    project: profile().project,
                    route: profile().route,
                },
                changes: vec![Change::Transcript {
                    thread: "lead".into(),
                    timeline: Timeline {
                        items: vec![
                            user("earlier", "continue"),
                            user("last", "Something else"),
                            user("sent", "continue"),
                        ],
                        detail: serde_json::json!({"ready":true}),
                        hidden: 40,
                        synced: Default::default(),
                    },
                }],
            })
            .unwrap();
        assert_eq!(store.draft(Some("lead")), "");
    }

    #[test]
    fn a_parked_composer_restores_new_and_existing_conversation_drafts() {
        let (mut old, _) = counting_replica();
        old.edit(None, "new conversation".into());
        old.edit(Some("existing"), "another draft".into());
        let drafts = old.take_replica_drafts().unwrap();
        assert!(old.draft(None).is_empty());

        let (mut fresh, _) = counting_replica();
        fresh.restore_replica_drafts(drafts);
        assert_eq!(fresh.draft(None), "new conversation");
        assert_eq!(fresh.draft(Some("existing")), "another draft");
        assert!(fresh.draft(Some("unrelated")).is_empty());
    }
    fn snapshot(seq: u64, sessions: Vec<SessionView>) -> Server {
        Server::Snapshot {
            cursor: crate::host_protocol::Cursor {
                epoch: "e".into(),
                seq,
            },
            scopes: vec![scope_state(sessions)],
        }
    }
    /// The outbound action was queued, then the client discovered the host had gone
    /// away. A closed peer can be observed by either half of the duplex transport.
    fn store_whose_host_closed_the_socket() -> Store {
        use std::io::{Read, Write};
        let (mut client, host) = std::os::unix::net::UnixStream::pair().unwrap();
        // macOS can reject socket options once the peer has disconnected.
        client
            .set_read_timeout(Some(std::time::Duration::from_secs(5)))
            .unwrap();
        let (tx, rx) = std::sync::mpsc::sync_channel::<(String, Action)>(16);
        let seq = std::sync::atomic::AtomicU64::new(0);
        let mut old = Store::remote_client(profile(), move |action, _| {
            let n = seq.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let id = format!("a-{n}");
            tx.try_send((id.clone(), action))
                .map_err(|e| io::Error::other(e.to_string()))?;
            Ok(id)
        });
        let mut rows = page(0, 150);
        rows[0].capabilities = vec!["send".into()];
        old.apply_host(snapshot(1, rows)).unwrap();
        old.cursor = Some("more".into());
        old.select_replica("t00000");
        // Shutdown, not just drop: a process forked by a parallel test may briefly hold a copy.
        host.shutdown(std::net::Shutdown::Both).unwrap();
        drop(host);
        old.edit(Some("t00000"), "do not lose me".into());
        old.attach_image(
            Some("t00000"),
            crate::mentions::ImageInput::File("/tmp/shot.png".into()),
        );
        old.submit(Some("t00000")).unwrap();
        assert!(old.sending(Some("t00000")));
        assert_eq!(
            old.draft(Some("t00000")),
            "",
            "pending, not in the composer"
        );
        // Selecting the thread asked the host for its items first.
        let (_, read) = rx.try_recv().expect("the items were asked for");
        assert!(matches!(read, Action::ReadItems(..)));
        let (id, action) = rx.try_recv().expect("send was queued on the transport");
        assert!(matches!(action, Action::SendImages(..)));
        let mut frame = serde_json::to_vec(&(id, action)).unwrap();
        frame.push(b'\n');
        // A write can enter a socket buffer even after the peer shuts down. The real
        // host client also reports EOF on its independent reader in that case.
        let reason = match client.write_all(&frame) {
            Err(error) => error.to_string(),
            Ok(()) => {
                assert_eq!(client.read(&mut [0]).expect("read after peer shutdown"), 0);
                "Session host disconnected".into()
            }
        };
        old.apply(LinkEvent::Closed {
            reason,
            stderr_tail: vec![],
        });
        old
    }
    fn counting_replica() -> (Store, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
        let more = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counter = more.clone();
        let store = Store::remote_client(profile(), move |action, _| {
            match action {
                Action::MoreThreads => counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst),
                // A resend of the input would be a duplicate.
                Action::SendText(..) | Action::SendImages(..) => panic!("auto-sent {action:?}"),
                _ => 0,
            };
            Ok("n".into())
        });
        (store, more)
    }
    #[test]
    fn a_replacement_replica_repages_and_keeps_input_the_host_never_acknowledged() {
        let mut old = store_whose_host_closed_the_socket();
        let (mut fresh, more) = counting_replica();
        fresh.recover_from(&mut old);
        assert_eq!(fresh.draft(Some("t00000")), "do not lose me");
        assert_eq!(fresh.draft_images(Some("t00000")).len(), 1);
        assert!(
            !fresh.sending(Some("t00000")),
            "nothing is sent for the user"
        );
        assert!(
            fresh
                .notice()
                .is_some_and(|n| n.contains("check the conversation"))
        );
        // The host's replacement snapshot is shorter than what the old store had paged in.
        fresh.apply_host(snapshot(1, page(0, 50))).unwrap();
        assert_eq!(fresh.threads().len(), 50);
        assert_eq!(more.load(std::sync::atomic::Ordering::SeqCst), 1);
        for n in 1..3 {
            let changes = page(n * 50, n * 50 + 50)
                .into_iter()
                .map(|session| Change::Session { session })
                .collect();
            fresh
                .apply_host(Server::Delta {
                    cursor: crate::host_protocol::Cursor {
                        epoch: "e".into(),
                        seq: 1 + n as u64,
                    },
                    scope: crate::host_protocol::Scope {
                        project: "/p".into(),
                        route: Route::CODEX_SUBSCRIPTION,
                    },
                    changes,
                })
                .unwrap();
        }
        assert_eq!(fresh.threads().len(), 150, "back to the old length");
        assert_eq!(more.load(std::sync::atomic::Ordering::SeqCst), 2);
        assert_eq!(fresh.draft(Some("t00000")), "do not lose me");
    }
    /// The host took the message but its acknowledgement was lost with the socket. The
    /// replacement's transcript shows it, so the restored composer copy is dropped
    /// instead of waiting to be sent twice; a transcript without it keeps the copy.
    #[test]
    fn a_message_the_host_received_is_reconciled_by_its_echo() {
        let echo = |text: &str| {
            let mut scope = scope_state(page(0, 150));
            scope.sessions[0].capabilities = vec!["send".into()];
            scope.transcripts.insert(
                "t00000".into(),
                crate::host_protocol::Timeline {
                    items: vec![TimelineItem {
                        turn: "turn-1".into(),
                        id: "item-1".into(),
                        role: "user".into(),
                        text: text.into(),
                        revision: 1,
                        detail: serde_json::to_value(Item::UserMessage {
                            source: None,
                            content: vec![
                                crate::transcript::item::Content {
                                    text: Some(text.into()),
                                    path: None,
                                },
                                crate::transcript::item::Content {
                                    text: None,
                                    path: Some("/tmp/shot.png".into()),
                                },
                            ],
                        })
                        .unwrap(),
                    }],
                    detail: serde_json::json!({"ready": true}),
                    ..Default::default()
                },
            );
            Server::Snapshot {
                cursor: crate::host_protocol::Cursor {
                    epoch: "e".into(),
                    seq: 1,
                },
                scopes: vec![scope],
            }
        };
        let mut old = store_whose_host_closed_the_socket();
        let (mut fresh, _) = counting_replica();
        fresh.recover_from(&mut old);
        fresh.apply_host(echo("something else")).unwrap();
        assert_eq!(
            fresh.draft(Some("t00000")),
            "do not lose me",
            "delivery unknown: preserved"
        );
        fresh.apply_host(echo("do not lose me")).unwrap();
        assert_eq!(fresh.draft(Some("t00000")), "");
        assert!(fresh.draft_images(Some("t00000")).is_empty());
    }
    /// The same text arrives with a different image (a second device): that is not the
    /// message this client lost, so its composer keeps text and image A.
    #[test]
    fn the_same_text_with_a_different_image_is_not_the_lost_message() {
        let echo = |path: &str| {
            let mut scope = scope_state(page(0, 150));
            scope.sessions[0].capabilities = vec!["send".into()];
            scope.transcripts.insert(
                "t00000".into(),
                crate::host_protocol::Timeline {
                    items: vec![TimelineItem {
                        turn: "turn-1".into(),
                        id: "item-1".into(),
                        role: "user".into(),
                        text: "do not lose me".into(),
                        revision: 1,
                        detail: serde_json::to_value(Item::UserMessage {
                            source: None,
                            content: vec![
                                crate::transcript::item::Content {
                                    text: Some("do not lose me".into()),
                                    path: None,
                                },
                                crate::transcript::item::Content {
                                    text: None,
                                    path: Some(path.into()),
                                },
                            ],
                        })
                        .unwrap(),
                    }],
                    detail: serde_json::json!({"ready": true}),
                    ..Default::default()
                },
            );
            Server::Snapshot {
                cursor: crate::host_protocol::Cursor {
                    epoch: "e".into(),
                    seq: 1,
                },
                scopes: vec![scope],
            }
        };
        let mut old = store_whose_host_closed_the_socket();
        let (mut fresh, _) = counting_replica();
        fresh.recover_from(&mut old);
        fresh.apply_host(echo("/tmp/other-device.png")).unwrap();
        assert_eq!(fresh.draft(Some("t00000")), "do not lose me");
        assert_eq!(fresh.draft_images(Some("t00000")).len(), 1);
        // Its own echo (same path) still reconciles.
        fresh.apply_host(echo("/tmp/shot.png")).unwrap();
        assert_eq!(fresh.draft(Some("t00000")), "");
    }

    #[test]
    fn only_parked_composer_text_is_offered_for_relaunch() {
        use std::sync::{Arc, Mutex};

        let sent = Arc::new(Mutex::new(Vec::<(String, Action)>::new()));
        let log = sent.clone();
        let mut store = Store::remote_client(profile(), move |action, _| {
            let mut sent = log.lock().unwrap();
            let id = format!("a-{}", sent.len());
            sent.push((id.clone(), action));
            Ok(id)
        });
        let mut rows = page(0, 1);
        rows[0].capabilities = vec!["send".into()];
        store.apply_host(snapshot(1, rows)).unwrap();
        store.select_replica("t00000");
        store.edit(Some("t00000"), "  keep indentation\n".into());
        store.edit(None, "new conversation".into());
        assert_eq!(
            store.unsent_drafts(),
            [
                (None, "new conversation".into()),
                (Some("t00000".into()), "  keep indentation\n".into()),
            ]
        );

        // Once submitted, the text is the transport's pending input, not a draft.
        store.submit(Some("t00000")).unwrap();
        assert!(
            store
                .unsent_drafts()
                .iter()
                .all(|(owner, _)| owner.as_deref() != Some("t00000"))
        );
        let id = sent
            .lock()
            .unwrap()
            .iter()
            .find_map(|(id, action)| matches!(action, Action::SendText(..)).then(|| id.clone()))
            .expect("a send was written");
        store.edit(Some("t00000"), "follow-up".into());
        let follow_up = [
            (None, "new conversation".into()),
            (Some("t00000".into()), "follow-up".into()),
        ];
        assert_eq!(store.unsent_drafts(), follow_up);
        store.apply_host(Server::Ack { id }).unwrap();
        assert_eq!(store.unsent_drafts(), follow_up);

        // A rejected send is a draft again and may be restored.
        store.edit(Some("t00000"), "retry".into());
        store.submit(Some("t00000")).unwrap();
        let id = sent
            .lock()
            .unwrap()
            .iter()
            .find_map(|(id, action)| {
                matches!(action, Action::SendText(Some(owner), text) if owner == "t00000" && text == "retry")
                    .then(|| id.clone())
            })
            .expect("the retry was written");
        let changed = store.drain(
            vec![LinkEvent::Host(Box::new(Server::Error {
                id: Some(id),
                message: "The host refused the message".into(),
            }))],
            Instant::now(),
        );
        assert_ne!(changed.surfaces() & Changed::DRAFT, 0);
        assert_eq!(
            store
                .unsent_drafts()
                .into_iter()
                .find(|(owner, _)| owner.as_deref() == Some("t00000")),
            Some((Some("t00000".into()), "retry".into()))
        );
    }

    #[test]
    fn an_unacknowledged_send_stays_in_memory_and_out_of_the_draft_file() {
        let mut old = store_whose_host_closed_the_socket();
        let (mut fresh, _) = counting_replica();
        fresh.recover_from(&mut old);
        assert_eq!(fresh.draft(Some("t00000")), "do not lose me");
        assert!(
            fresh.unsent_drafts().is_empty(),
            "delivery is unknown, so relaunch must not restore it"
        );
    }

    fn echo_scope(text: &str) -> Server {
        let mut scope = scope_state(page(0, 1));
        scope.sessions[0].capabilities = vec!["send".into()];
        scope.transcripts.insert(
            "t00000".into(),
            crate::host_protocol::Timeline {
                items: vec![TimelineItem {
                    turn: "turn-1".into(),
                    id: "item-1".into(),
                    role: "user".into(),
                    text: text.into(),
                    revision: 1,
                    detail: serde_json::to_value(Item::UserMessage {
                        source: None,
                        content: vec![crate::transcript::item::Content {
                            text: Some(text.into()),
                            path: None,
                        }],
                    })
                    .unwrap(),
                }],
                detail: serde_json::json!({"ready": true}),
                ..Default::default()
            },
        );
        Server::Snapshot {
            cursor: crate::host_protocol::Cursor {
                epoch: "e".into(),
                seq: 1,
            },
            scopes: vec![scope],
        }
    }

    #[test]
    fn a_send_kept_on_disk_returns_after_a_relaunch_unless_the_host_took_it() {
        let mut store = Store::remote_client(profile(), |_, _| Ok("a-0".into()));
        let mut rows = page(0, 1);
        rows[0].capabilities = vec!["send".into()];
        store.apply_host(snapshot(1, rows)).unwrap();
        store.select_replica("t00000");
        store.edit(Some("t00000"), "do not lose me".into());
        let record = store.send_record(Some("t00000")).unwrap();
        store.submit(Some("t00000")).unwrap();
        assert_eq!(store.unconfirmed_sends(), std::slice::from_ref(&record));
        let saved = serde_json::to_string(&record).unwrap();

        // The process dies here. The next one starts from the saved record.
        let relaunch = || {
            let mut next = Store::remote_client(profile(), |_, _| Ok("b-0".into()));
            next.restore_unconfirmed_sends(vec![serde_json::from_str(&saved).unwrap()]);
            next
        };
        let mut lost = relaunch();
        lost.apply_host(echo_scope("another message")).unwrap();
        assert_eq!(lost.draft(Some("t00000")), "do not lose me");
        assert_eq!(
            lost.notice(),
            Some(UNCONFIRMED_SEND),
            "a snapshot keeps the warning on screen"
        );
        assert_eq!(lost.unconfirmed_sends(), std::slice::from_ref(&record));
        assert!(lost.unsent_drafts().is_empty(), "kept once, as a send");
        // An edited message is an ordinary draft from then on. The host may
        // stay silent, so it has to be kept as one at once.
        lost.edit(Some("t00000"), "do not lose me!".into());
        assert!(lost.unconfirmed_sends().is_empty());
        assert_eq!(
            lost.unsent_drafts(),
            [(Some("t00000".into()), "do not lose me!".into())]
        );

        let mut delivered = relaunch();
        delivered.apply_host(echo_scope("do not lose me")).unwrap();
        assert_eq!(delivered.draft(Some("t00000")), "");
        assert_eq!(delivered.notice(), None);
        assert!(delivered.unconfirmed_sends().is_empty());

        store.apply_host(Server::Ack { id: "a-0".into() }).unwrap();
        assert!(store.unconfirmed_sends().is_empty());
    }

    #[test]
    fn a_kept_send_says_when_its_attachments_are_gone() {
        let mut next = Store::remote_client(profile(), |_, _| Ok("b-0".into()));
        next.restore_unconfirmed_sends(vec![UnconfirmedSend {
            outbox: None,
            thread: Some("t00000".into()),
            text: "look at this".into(),
            attachments: 1,
            seen: 0,
            after: None,
        }]);
        next.apply_host(echo_scope("look at this")).unwrap();
        assert_eq!(next.draft(Some("t00000")), "look at this");
        assert_eq!(next.notice(), Some(UNCONFIRMED_ATTACHMENT));
        // It is no longer the message that was sent, so it is a plain draft.
        assert_eq!(next.unsent_drafts().len(), 1);
    }

    #[test]
    fn a_lost_first_message_does_not_point_at_a_conversation_that_is_not_there() {
        let mut old = Store::remote_client(profile(), |_, _| Ok("a-0".into()));
        let mut scope = scope_state(vec![]);
        scope.capabilities = vec!["start".into()];
        old.apply_host(Server::Snapshot {
            cursor: crate::host_protocol::Cursor {
                epoch: "e".into(),
                seq: 1,
            },
            scopes: vec![scope],
        })
        .unwrap();
        old.edit(None, "start the work".into());
        old.submit(None).unwrap();
        let (mut fresh, _) = counting_replica();
        fresh.recover_from(&mut old);
        assert_eq!(fresh.draft(None), "start the work");
        assert_eq!(fresh.notice(), Some(UNCONFIRMED_OPENING));
    }

    #[test]
    fn a_stop_swallowed_by_a_dead_link_is_reported_only_for_the_same_turn() {
        let running = |turn: Option<&str>| {
            let mut scope = scope_state(page(0, 1));
            scope.transcripts.insert(
                "t00000".into(),
                crate::host_protocol::Timeline {
                    detail: serde_json::json!({"ready": true, "active": turn}),
                    ..Default::default()
                },
            );
            Server::Snapshot {
                cursor: crate::host_protocol::Cursor {
                    epoch: "e".into(),
                    seq: 1,
                },
                scopes: vec![scope],
            }
        };
        let stopped = || {
            let mut store = Store::remote_client(profile(), |_, _| Ok("stop-0".into()));
            store.apply_host(running(Some("turn-1"))).unwrap();
            store.select_replica("t00000");
            assert_eq!(store.stop_state("t00000"), None);
            store.dispatch(Action::Stop("t00000".into())).unwrap();
            assert_eq!(store.stop_state("t00000"), Some(StopState::Sent));
            store
        };
        let mut store = stopped();
        store
            .apply_host(Server::Ack {
                id: "stop-0".into(),
            })
            .unwrap();
        assert_eq!(
            store.stop_state("t00000"),
            Some(StopState::Sent),
            "an accepted request is not a stopped turn"
        );
        store
            .apply_host(Server::Error {
                id: Some("stop-0".into()),
                message: "refused".into(),
            })
            .unwrap();
        assert_eq!(store.stop_state("t00000"), None);

        for (turn, expected) in [
            (Some("turn-1"), Some(StopState::Lost)),
            (Some("turn-2"), None),
            (None, None),
        ] {
            let mut old = stopped();
            old.apply(LinkEvent::Closed {
                reason: "gone".into(),
                stderr_tail: vec![],
            });
            assert_eq!(old.stop_state("t00000"), None);
            let (mut fresh, _) = counting_replica();
            fresh.recover_from(&mut old);
            fresh.apply_host(running(turn)).unwrap();
            assert_eq!(fresh.stop_state("t00000"), expected);
        }
    }

    /// A snapshot whose first session carries a host draft restore.
    fn restored_snapshot(message: &str, text: &str) -> Server {
        let mut rows = page(0, 1);
        rows[0].detail["restored_draft"] = serde_json::json!({"message": message, "text": text});
        snapshot(1, rows)
    }

    fn drain_one(store: &mut Store, frame: Server) -> Changed {
        store.drain(vec![LinkEvent::Host(Box::new(frame))], Instant::now())
    }

    #[test]
    fn batched_rejections_restore_each_unseen_message_once() {
        let a = serde_json::json!({"message": "a", "text": "First"});
        let b = serde_json::json!({"message": "b", "text": "Second"});
        let batch = serde_json::json!({"restored_drafts": [a, b], "restored_draft": b});
        let id = "thread";
        for seen_first in [false, true] {
            let (mut store, _) = counting_replica();
            store.edit(Some(id), "Current draft".into());
            if seen_first {
                store.apply_restored_drafts(id, &serde_json::json!({"restored_draft": a}));
            }
            store.apply_restored_drafts(id, &batch);
            store.apply_restored_drafts(id, &batch);
            assert_eq!(store.draft(Some(id)), "Second\nFirst\nCurrent draft");
        }
    }

    #[test]
    fn an_edited_restored_draft_is_not_reapplied_after_relaunch() {
        let (mut first, _) = counting_replica();
        first
            .apply_host(restored_snapshot("restore-1", "host text"))
            .unwrap();
        assert_eq!(first.draft(Some("t00000")), "host text");
        assert_eq!(
            first.applied_restores(),
            [("t00000".into(), "restore-1".into())]
        );
        first.edit(Some("t00000"), "my edit".into());

        // The next process starts from the saved identity and the saved text.
        let mut relaunched = Store::remote_client(profile(), |_, _| Ok("n".into()));
        relaunched.edit(Some("t00000"), "my edit".into());
        relaunched.seed_applied_restores(first.applied_restores());
        let changed = drain_one(&mut relaunched, restored_snapshot("restore-1", "host text"));
        assert_eq!(changed.surfaces() & Changed::DRAFT, 0);
        assert_eq!(
            relaunched.draft(Some("t00000")),
            "my edit",
            "the same host restore is not put back over the edit"
        );
    }

    #[test]
    fn a_cleared_restored_draft_stays_clear_after_relaunch() {
        let (mut first, _) = counting_replica();
        first
            .apply_host(restored_snapshot("restore-1", "host text"))
            .unwrap();
        first.edit(Some("t00000"), String::new());
        assert!(
            first.unsent_drafts().is_empty(),
            "nothing typed means nothing to park"
        );
        assert_eq!(
            first.applied_restores(),
            [("t00000".into(), "restore-1".into())],
            "the marker alone is still state the phone keeps"
        );

        let mut relaunched = Store::remote_client(profile(), |_, _| Ok("n".into()));
        relaunched.seed_applied_restores(first.applied_restores());
        let changed = drain_one(&mut relaunched, restored_snapshot("restore-1", "host text"));
        assert_eq!(changed.surfaces() & Changed::DRAFT, 0);
        assert_eq!(
            relaunched.draft(Some("t00000")),
            "",
            "the deliberate clear survives even though no text was saved"
        );
    }

    #[test]
    fn a_parked_replica_keeps_a_restore_marker_with_no_text() {
        let (mut old, _) = counting_replica();
        old.apply_host(restored_snapshot("restore-1", "host text"))
            .unwrap();
        old.edit(Some("t00000"), String::new());
        let parked = old
            .take_replica_drafts()
            .expect("a marker alone is state worth carrying");

        let (mut fresh, _) = counting_replica();
        fresh.restore_replica_drafts(parked);
        assert_eq!(fresh.draft(Some("t00000")), "");
        assert_eq!(
            fresh.applied_restores(),
            [("t00000".into(), "restore-1".into())]
        );
    }

    #[test]
    fn a_genuinely_newer_host_recovery_still_applies() {
        let (mut first, _) = counting_replica();
        first
            .apply_host(restored_snapshot("restore-1", "old text"))
            .unwrap();
        first.edit(Some("t00000"), "my edit".into());

        let mut relaunched = Store::remote_client(profile(), |_, _| Ok("n".into()));
        relaunched.edit(Some("t00000"), "my edit".into());
        relaunched.seed_applied_restores(first.applied_restores());
        let changed = drain_one(
            &mut relaunched,
            restored_snapshot("restore-2", "new recovery"),
        );
        assert_ne!(changed.surfaces() & Changed::DRAFT, 0);
        assert_eq!(
            relaunched.draft(Some("t00000")),
            "new recovery\nmy edit",
            "a new host identity is a new recovery"
        );
        assert_eq!(
            relaunched.applied_restores(),
            [("t00000".into(), "restore-2".into())]
        );
    }

    #[test]
    fn a_restore_marker_change_is_saved_even_when_the_text_already_matches() {
        let (mut store, _) = counting_replica();
        store.edit(Some("t00000"), "same text".into());
        let changed = drain_one(&mut store, restored_snapshot("restore-1", "same text"));
        assert_ne!(
            changed.surfaces() & Changed::DRAFT,
            0,
            "the new identity needs a save even with no text change"
        );
        assert_eq!(store.draft(Some("t00000")), "same text");
        assert_eq!(
            store.applied_restores(),
            [("t00000".into(), "restore-1".into())]
        );

        // The same identity in the next snapshot is not a change.
        let again = drain_one(&mut store, restored_snapshot("restore-1", "same text"));
        assert_eq!(again.surfaces() & Changed::DRAFT, 0);
    }

    #[test]
    fn in_flight_ask_answers_deduplicate_and_clear_on_error_or_resolution() {
        let sent = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let log = sent.clone();
        let mut store = Store::remote_client(profile(), move |_action, _| {
            let mut log = log.lock().unwrap();
            let id = format!("r{}", log.len() + 1);
            log.push(id.clone());
            Ok(id)
        });
        let ask_id = RequestId::Text("ask-1".into());
        let scope = crate::host_protocol::Scope {
            project: profile().project,
            route: profile().route,
        };
        let ask_view = |token: &str| crate::host_protocol::AskView {
            changes: Vec::new(),
            id: ask_id.clone(),
            token: token.into(),
            thread: Some("t00000".into()),
            turn: None,
            item: None,
            title: "Approve".into(),
            detail: "Run".into(),
            choices: vec!["Allow".into(), "Deny".into()],
            choice_details: vec![None, None],
            command: None,
            lock_screen: None,
            questions: vec![],
            held_for_parent: false,
            secret: None,
        };
        store
            .apply_host(Server::Delta {
                cursor: crate::host_protocol::Cursor {
                    epoch: "n".into(),
                    seq: 1,
                },
                scope: scope.clone(),
                changes: vec![Change::Asks {
                    asks: vec![ask_view("tok-1")],
                }],
            })
            .unwrap();
        assert!(!store.answering_ask(&ask_id));

        // First answer sends once and marks ask in flight.
        store.answer(&ask_id, 0).unwrap();
        assert!(store.answering_ask(&ask_id));
        assert_eq!(sent.lock().unwrap().len(), 1);

        // Second answer while in flight is suppressed without error.
        store.answer(&ask_id, 0).unwrap();
        assert_eq!(sent.lock().unwrap().len(), 1);

        // An unrelated Server::Error leaves it in flight.
        store
            .apply_host(Server::Error {
                id: Some("unrelated".into()),
                message: "other".into(),
            })
            .unwrap();
        assert!(store.answering_ask(&ask_id));

        // A matching Server::Error clears in-flight state so retry succeeds.
        store
            .apply_host(Server::Error {
                id: Some("r1".into()),
                message: "temporary failure".into(),
            })
            .unwrap();
        assert!(!store.answering_ask(&ask_id));

        // Retry sends a fresh receipt ("r2").
        store.answer(&ask_id, 0).unwrap();
        assert!(store.answering_ask(&ask_id));
        assert_eq!(sent.lock().unwrap().len(), 2);

        // Change::Asks with the same ask and token keeps it in flight.
        store
            .apply_host(Server::Delta {
                cursor: crate::host_protocol::Cursor {
                    epoch: "n".into(),
                    seq: 2,
                },
                scope: scope.clone(),
                changes: vec![Change::Asks {
                    asks: vec![ask_view("tok-1")],
                }],
            })
            .unwrap();
        assert!(store.answering_ask(&ask_id));

        // Change::Asks removing the ask clears it.
        store
            .apply_host(Server::Delta {
                cursor: crate::host_protocol::Cursor {
                    epoch: "n".into(),
                    seq: 3,
                },
                scope,
                changes: vec![Change::Asks { asks: vec![] }],
            })
            .unwrap();
        assert!(!store.answering_ask(&ask_id));
    }
}

#[cfg(test)]
mod linked_shell_grant_tests {
    use super::*;
    use crate::{
        host_protocol::{Cursor, Scope, ScopeState, Server, SessionView},
        links::LinkEvent,
        runtime::Runtime,
        store::Profile,
    };
    use serde_json::json;

    fn session(id: &str, detail: Value) -> SessionView {
        SessionView {
            id: id.into(),
            title: id.into(),
            parent: None,
            status: "idle".into(),
            updated_at: 0,
            capabilities: vec!["access".into()],
            detail,
        }
    }

    #[test]
    fn the_switch_is_offered_below_yolo_and_stays_while_on() {
        let profile = Profile {
            project: "/p".into(),
            route: Runtime::Codex.route(None),
            provider: "test".into(),
        };
        let mut store = Store::remote_client(profile, |_, _| Ok("request".into()));
        store.drain(
            vec![LinkEvent::Host(Box::new(Server::Snapshot {
                cursor: Cursor {
                    epoch: "e".into(),
                    seq: 1,
                },
                scopes: vec![ScopeState {
                    scope: Scope {
                        project: "/p".into(),
                        route: Runtime::Codex.route(None),
                    },
                    connection: "ready".into(),
                    capabilities: vec!["access".into()],
                    sessions: vec![
                        session("write", json!({"access": "workspace"})),
                        session("yolo", json!({"access": "yolo"})),
                        session(
                            "granted",
                            json!({"access": "yolo", "linked_shell_grant": true}),
                        ),
                        session(
                            "ended",
                            json!({
                                "access": "workspace",
                                "linked_shell_grant": true,
                                "linked_shell_grant_expires": 1,
                            }),
                        ),
                    ],
                    asks: vec![],
                    transcripts: Default::default(),
                    detail: json!({}),
                    synced: Default::default(),
                }],
            }))],
            Instant::now(),
        );
        assert_eq!(store.linked_shell_grant("write"), Some(false));
        assert_eq!(
            store.linked_shell_grant("yolo"),
            None,
            "YOLO needs no switch"
        );
        assert_eq!(
            store.linked_shell_grant("granted"),
            Some(true),
            "a switch that is on stays shown so it can be turned off"
        );
        assert_eq!(
            store.linked_shell_grant("ended"),
            Some(false),
            "a grant past its end reads as off"
        );
    }

    #[test]
    fn palette_query_only_patch_restores_unchanged_palette_rows_after_local_reset() {
        let profile = Profile {
            project: "/p".into(),
            route: Runtime::Claude.route(None),
            provider: "test".into(),
        };
        let row = json!({
            "id": "sess-1",
            "preview": "feature branch",
            "cwd": "/p",
            "modelProvider": "test",
            "updatedAt": 2,
        });
        let mut store = Store::remote_client(profile, |_, _| Ok("request".into()));
        let scope = Scope {
            project: "/p".into(),
            route: Runtime::Claude.route(None),
        };
        store.drain(
            vec![LinkEvent::Host(Box::new(Server::Snapshot {
                cursor: Cursor {
                    epoch: "e".into(),
                    seq: 1,
                },
                scopes: vec![ScopeState {
                    scope: scope.clone(),
                    connection: "ready".into(),
                    capabilities: vec![],
                    sessions: vec![],
                    asks: vec![],
                    transcripts: Default::default(),
                    detail: json!({
                        "palette_query": "feat",
                        "palette_rows": [row],
                    }),
                    synced: Default::default(),
                }],
            }))],
            Instant::now(),
        );
        assert_eq!(store.palette_search.rows.rows.len(), 1);

        // Refining the query clears local rows until the host replies.
        store.palette_search("feature").unwrap();
        assert!(store.palette_search.rows.rows.is_empty());

        // Host returns the same rows, so its merge patch carries only `palette_query`.
        store.drain(
            vec![LinkEvent::Host(Box::new(Server::Delta {
                cursor: Cursor {
                    epoch: "e".into(),
                    seq: 2,
                },
                scope,
                changes: vec![Change::State {
                    connection: "ready".into(),
                    capabilities: vec![],
                    detail: json!({"palette_query": "feature"}),
                }],
            }))],
            Instant::now(),
        );
        assert_eq!(store.palette_search.query, "feature");
        assert_eq!(
            store.palette_search.rows.rows.len(),
            1,
            "unchanged palette_rows in merged detail must be restored when palette_query updates"
        );
    }

    #[test]
    fn trim_replica_transcripts_evicts_idle_threads_and_reloads_on_reselect() {
        let sent = std::sync::Arc::new(std::sync::Mutex::new(Vec::<Action>::new()));
        let sent_sink = sent.clone();
        let profile = Profile {
            project: "/p".into(),
            route: Runtime::Codex.route(None),
            provider: "openai".into(),
        };
        let mut store = Store::remote_client(profile, move |action, _| {
            sent_sink.lock().unwrap().push(action);
            Ok("req".into())
        });
        let scope = Scope {
            project: "/p".into(),
            route: Runtime::Codex.route(None),
        };
        let mk_timeline =
            |id: &str, active: Option<&str>, unread: bool| crate::host_protocol::Timeline {
                items: vec![TimelineItem {
                    turn: "t1".into(),
                    id: format!("i-{id}"),
                    role: "assistant".into(),
                    text: format!("body for {id}"),
                    revision: 1,
                    detail: json!({}),
                }],
                hidden: 0,
                detail: json!({
                    "ready": true,
                    "active": active,
                    "unread": unread,
                }),
                ..Default::default()
            };
        store.drain(
            vec![LinkEvent::Host(Box::new(Server::Snapshot {
                cursor: Cursor {
                    epoch: "e".into(),
                    seq: 1,
                },
                scopes: vec![ScopeState {
                    scope: scope.clone(),
                    connection: "ready".into(),
                    capabilities: vec![],
                    sessions: vec![],
                    asks: vec![],
                    transcripts: [
                        ("active".into(), mk_timeline("active", Some("t1"), false)),
                        ("recent".into(), mk_timeline("recent", None, false)),
                        ("old".into(), mk_timeline("old", None, true)),
                        ("selected".into(), mk_timeline("selected", None, false)),
                    ]
                    .into(),
                    detail: json!({}),
                    synced: Default::default(),
                }],
            }))],
            Instant::now(),
        );
        store.selected = Some("selected".into());

        let evicted = store.trim_replica_transcripts(&["recent".into()]);
        assert_eq!(evicted, 1);
        assert!(store.transcripts["selected"].host_based);
        assert!(store.transcripts["recent"].host_based);
        assert!(store.transcripts["active"].host_based);
        assert!(!store.transcripts["old"].host_based);
        assert_eq!(store.transcripts["old"].len(), 0);
        // Lightweight row metadata (unread badge) stays intact after eviction.
        assert!(store.transcripts["old"].unread);

        // Reselecting the evicted thread transparently asks the host for its items.
        sent.lock().unwrap().clear();
        store.select_replica("old");
        assert!(matches!(
            sent.lock().unwrap().as_slice(),
            [Action::ReadItems(id, None)] if id == "old"
        ));
    }

    #[test]
    fn edit_queued_prompt_ack_preserves_context_chips_added_while_editing() {
        let profile = Profile {
            project: "/p".into(),
            route: Runtime::Codex.route(None),
            provider: "openai".into(),
        };
        let mut store = Store::remote_client(profile, |_, _| Ok("edit-1".into()));
        store.edit(Some("lead"), "Updated follow-up".into());
        store
            .contexts_mut(Some("lead"))
            .push(crate::mentions::ComposerContext::MessageQuote {
                role: "Agent".into(),
                excerpt: "Keep this quote".into(),
            });
        store
            .dispatch(Action::EditQueuedPrompt(
                "lead".into(),
                "q-1".into(),
                "Updated follow-up".into(),
            ))
            .unwrap();
        store
            .apply_host(Server::Ack {
                id: "edit-1".into(),
            })
            .unwrap();
        assert_eq!(store.draft(Some("lead")), "");
        assert_eq!(store.contexts(Some("lead")).len(), 1);
    }

    #[test]
    fn unacknowledged_queue_prompt_carries_across_replica_replacement_and_reconciles() {
        use crate::host_protocol::{Cursor, Scope, ScopeState, SessionView, Timeline};
        use serde_json::json;

        let make_profile = || Profile {
            project: "/p".into(),
            route: Runtime::Codex.route(None),
            provider: "openai".into(),
        };
        let scope = Scope {
            project: "/p".into(),
            route: Runtime::Codex.route(None),
        };
        let ready_snapshot = |queue_entries: serde_json::Value| Server::Snapshot {
            cursor: Cursor {
                epoch: "e".into(),
                seq: 1,
            },
            scopes: vec![ScopeState {
                scope: scope.clone(),
                connection: "ready".into(),
                capabilities: vec![],
                sessions: vec![SessionView {
                    id: "lead".into(),
                    title: "Lead".into(),
                    parent: None,
                    status: "running".into(),
                    updated_at: 1,
                    capabilities: vec![
                        "open".into(),
                        crate::host_protocol::PROMPT_QUEUE_CAPABILITY.into(),
                    ],
                    detail: json!({}),
                }],
                asks: vec![],
                transcripts: [(
                    "lead".into(),
                    Timeline {
                        items: vec![],
                        detail: json!({"ready": true, "active": "t1"}),
                        hidden: 0,
                        synced: Default::default(),
                    },
                )]
                .into(),
                detail: json!({"prompt_queue": {"lead": queue_entries}}),
                synced: Default::default(),
            }],
        };

        let mut old = Store::remote_client(make_profile(), |_, _| Ok("q-req-1".into()));
        old.apply_host(ready_snapshot(json!([]))).unwrap();
        old.edit(Some("lead"), "Run clippy next".into());
        let prompt = crate::mentions::QueuedPrompt {
            id: "q-42".into(),
            text: "Run clippy next".into(),
            contexts: vec![],
            attachments: vec![],
            created_at: 1,
        };
        old.dispatch(Action::QueuePrompt("lead".into(), prompt))
            .unwrap();
        // Connection drops before Ack arrives.
        let saved = old.take_replica_drafts().expect("saved drafts");
        let mut fresh = Store::remote_client(make_profile(), |_, _| Ok("id".into()));
        fresh.restore_replica_drafts(saved);
        assert_eq!(fresh.draft(Some("lead")), "Run clippy next");
        assert!(fresh.notice().is_some());

        // Host snapshot confirms the follow-up was queued: local copy and warning clear.
        fresh
            .apply_host(ready_snapshot(json!([{
                "id": "q-42",
                "text": "Run clippy next",
                "preview": "Run clippy next",
                "created_at": 1
            }])))
            .unwrap();
        assert_eq!(fresh.draft(Some("lead")), "");
        assert!(fresh.notice().is_none());
    }

    #[test]
    fn portable_preflight_binds_to_thread_destination_route_and_refreshes_after_memory_mutations() {
        use crate::portable_task::{
            PORTABLE_TASK_SCHEMA_VERSION, PortablePreflightRequest, PortableStaleMemory,
            PortableTaskBundle, PortableTaskPreflight, PortableTaskSummary,
            PortableWorkspaceSnapshot,
        };
        use std::sync::{Arc, Mutex};

        let scope = Scope {
            project: PathBuf::from("/repo"),
            route: Route::CODEX_SUBSCRIPTION,
        };
        let profile = Profile {
            project: scope.project.clone(),
            route: scope.route.clone(),
            provider: "openai".into(),
        };
        let sent: Arc<Mutex<Vec<(String, Action)>>> = Arc::new(Mutex::new(Vec::new()));
        let sent_ref = Arc::clone(&sent);
        let seq = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let mut store = Store::remote_client(profile, move |action, _| {
            let n = seq.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
            let id = format!("pf-req-{n}");
            sent_ref.lock().unwrap().push((id.clone(), action));
            Ok(id)
        });
        store.set_wave4_capabilities(true, true, true);
        store
            .apply_host(Server::Snapshot {
                cursor: crate::host_protocol::Cursor {
                    epoch: "e".into(),
                    seq: 1,
                },
                scopes: vec![ScopeState {
                    scope: scope.clone(),
                    connection: "ready".into(),
                    capabilities: vec![],
                    sessions: vec![SessionView {
                        id: "lead".into(),
                        title: "Lead".into(),
                        parent: None,
                        status: "idle".into(),
                        updated_at: 1,
                        capabilities: vec!["open".into()],
                        detail: json!({}),
                    }],
                    asks: vec![],
                    transcripts: Default::default(),
                    detail: json!({}),
                    synced: Default::default(),
                }],
            })
            .unwrap();

        // 1. Request preflight for passing Host A on default route (`None`).
        let req_a_id = store
            .request_portable_preflight(PortablePreflightRequest {
                thread: "lead".into(),
                destination_host: Some("host-a".into()),
                target_route: None,
                context_chips: vec![],
                include_export_bundle: true,
            })
            .unwrap();
        store
            .apply_host(Server::PortableTaskPreflight {
                id: req_a_id,
                scope: scope.clone(),
                preflight: Box::new(PortableTaskPreflight {
                    thread: "lead".into(),
                    destination_host: Some("host-a".into()),
                    summary: PortableTaskSummary {
                        included_memories: 2,
                        ..Default::default()
                    },
                    destinations: vec![],
                    checks: vec![],
                    stale_memories: vec![PortableStaleMemory {
                        id: "mem-1".into(),
                        seq: 3,
                        scope: "project".into(),
                        kind: "fact".into(),
                        sensitivity: "private".into(),
                        text: "Old note".into(),
                        stale_reason: "Capability missing".into(),
                        stale_since: None,
                        verified_at: None,
                        verified_host: Some("host-a".into()),
                        applies_to_capability: Some("docker".into()),
                    }],
                    can_continue: true,
                    bundle: Some(Box::new(PortableTaskBundle {
                        schema_version: PORTABLE_TASK_SCHEMA_VERSION,
                        created_at: 100,
                        source_host_id: "local".into(),
                        source_host_name: "local".into(),
                        source_session: "lead".into(),
                        source_route: scope.route.clone(),
                        title: "Lead".into(),
                        objective: "Ship".into(),
                        handoff_excerpt: vec![],
                        total_items: 0,
                        omitted_items: 0,
                        context_chips: vec![],
                        queued_prompts: vec![],
                        workspace: PortableWorkspaceSnapshot::default(),
                        workers: vec![],
                        verification_summary: None,
                        memories: vec![],
                        withheld_sensitive_memories: 0,
                        ..Default::default()
                    })),
                }),
            })
            .unwrap();

        let state = store.portable_preflight_state().unwrap();
        assert!(state.matches_ready("lead", Some("host-a"), None));
        assert!(!state.matches_ready("lead", Some("host-b"), None));
        assert!(!state.matches_ready("lead", Some("host-a"), Some(&Runtime::Claude.route(None))));
        assert!(!state.matches_ready("other-thread", Some("host-a"), None));

        // 2. Successful `Server::MemoryLifecycle` invalidates stale `preflight`/`bundle` immediately
        //    and automatically dispatches a replacement `PreflightPortableTask` refresh!
        let before_count = sent.lock().unwrap().len();
        store
            .apply_host(Server::MemoryLifecycle {
                id: "mem-act-1".into(),
                scope: scope.clone(),
                entry_id: "mem-1".into(),
                status: "deleted".into(),
                stale_reason: None,
            })
            .unwrap();
        let after_mem_state = store.portable_preflight_state().unwrap();
        assert!(after_mem_state.loading);
        assert!(
            after_mem_state.preflight.is_none(),
            "stale preflight & export bundle must be invalidated after memory mutation"
        );
        assert_eq!(
            after_mem_state.last_memory_status.as_deref(),
            Some("Memory forgotten.")
        );
        assert_eq!(sent.lock().unwrap().len(), before_count + 1);

        // 3. Switching from Host A to Host B clears any stale preflight while loading.
        let refresh_id = after_mem_state.request_id.clone().unwrap();
        store
            .apply_host(Server::PortableTaskPreflight {
                id: refresh_id,
                scope: scope.clone(),
                preflight: Box::new(PortableTaskPreflight {
                    thread: "lead".into(),
                    destination_host: Some("host-a".into()),
                    summary: PortableTaskSummary {
                        included_memories: 1,
                        ..Default::default()
                    },
                    destinations: vec![],
                    checks: vec![],
                    stale_memories: vec![],
                    can_continue: true,
                    bundle: None,
                }),
            })
            .unwrap();
        assert!(store.portable_preflight_state().unwrap().matches_ready(
            "lead",
            Some("host-a"),
            None
        ));

        let _req_b_id = store
            .request_portable_preflight(PortablePreflightRequest {
                thread: "lead".into(),
                destination_host: Some("host-b".into()),
                target_route: None,
                context_chips: vec![],
                include_export_bundle: false,
            })
            .unwrap();
        let loading_b = store.portable_preflight_state().unwrap();
        assert!(loading_b.loading);
        assert!(
            loading_b.preflight.is_none(),
            "Host A's passing preflight must not remain cached while Host B's preflight is loading"
        );
        assert!(!loading_b.matches_ready("lead", Some("host-a"), None));
        assert!(!loading_b.matches_ready("lead", Some("host-b"), None));
    }
}
