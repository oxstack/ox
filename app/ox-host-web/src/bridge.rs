use crate::{
    server::{App, Proof},
    state::Purpose,
};
use axum::extract::ws::{Message, WebSocket};
use ox_desk_core::{
    actions::Action,
    host_protocol::{Client, Scope, Server, history_stream, history_stream::BLOCK_BYTES},
    mentions::{valid_queue_edit, valid_uploads},
    runtime::Route,
};
use serde::Serialize;
use std::{
    collections::HashSet,
    io,
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::{
    io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt, BufReader},
    net::UnixStream,
    time::timeout,
};

pub(crate) async fn connect(path: &Path) -> io::Result<UnixStream> {
    let stream = UnixStream::connect(path).await?;
    if stream.peer_cred()?.uid() != unsafe { libc::geteuid() } {
        return Err(io::Error::other("Invalid host peer"));
    }
    Ok(stream)
}
pub(crate) async fn write<T: Serialize>(
    w: &mut (impl AsyncWrite + Unpin),
    v: &T,
) -> io::Result<()> {
    let mut bytes = ox_desk_core::asks::ZeroizingBytes(serde_json::to_vec(v)?);
    bytes.0.push(b'\n');
    let result = w.write_all(&bytes).await;
    bytes.clear_and_zeroize();
    result
}
/// Keep the partial frame in the caller. Cancellation (including inbound WS traffic) loses no bytes.
pub(crate) async fn line(
    reader: &mut (impl AsyncBufRead + Unpin),
    buf: &mut Vec<u8>,
) -> io::Result<Vec<u8>> {
    if read_to_boundary(reader, buf, 64 * 1024 * 1024 + 1).await? {
        Ok(std::mem::take(buf))
    } else {
        Err(io::Error::other("Oversized session-host frame"))
    }
}

/// Consume through a newline (true) or up to the byte budget (false). Only
/// consume bytes already copied into the caller's cancellation-safe buffer.
async fn read_to_boundary(
    reader: &mut (impl AsyncBufRead + Unpin),
    buf: &mut Vec<u8>,
    budget: usize,
) -> io::Result<bool> {
    while buf.len() < budget {
        let part = reader.fill_buf().await?;
        if part.is_empty() {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        let part = &part[..part.len().min(budget - buf.len())];
        let end = part.iter().position(|&b| b == b'\n');
        let len = end.unwrap_or(part.len());
        buf.extend_from_slice(&part[..len]);
        reader.consume(len + usize::from(end.is_some()));
        if end.is_some() {
            return Ok(true);
        }
    }
    Ok(false)
}

/// The local host encoder writes the tagged variant first. These two updates
/// contain history and have no effect on the bridge's discovery permissions.
fn history_prefix(bytes: &[u8]) -> bool {
    bytes.starts_with(br#"{"type":"snapshot","#) || bytes.starts_with(br#"{"type":"delta","#)
}

enum HostOutputKind {
    Line,
    HistoryBlock,
}

async fn host_output(
    reader: &mut (impl AsyncBufRead + Unpin),
    buf: &mut Vec<u8>,
    can_stream: bool,
    in_history: bool,
) -> io::Result<HostOutputKind> {
    if can_stream {
        let ended = read_to_boundary(reader, buf, BLOCK_BYTES).await?;
        if in_history || (!ended && history_prefix(buf)) {
            return Ok(HostOutputKind::HistoryBlock);
        }
        if ended {
            return Ok(HostOutputKind::Line);
        }
    }
    if read_to_boundary(reader, buf, 64 * 1024 * 1024 + 1).await? {
        Ok(HostOutputKind::Line)
    } else {
        Err(io::Error::other("Oversized session-host frame"))
    }
}
/// The largest message a client may send. One attachment batch is base64, which
/// grows the decoded upload limit by a third, and the envelope around it is small.
pub(crate) const MAX_CLIENT_MESSAGE_BYTES: usize =
    ox_desk_core::mentions::MAX_UPLOAD_BYTES.div_ceil(3) * 4 + 1024 * 1024;

/// Why the bridge does not forward a project edit, for the client that sent one.
pub(crate) const EDIT_PROJECT_SIGNED: &str = "Project edits change host settings, so they need a signed settings request. Update this app, then try again.";

#[derive(Default)]
pub(crate) struct Access {
    class: crate::admin::DeviceClass,
    hello: Option<u32>,
    client_capabilities: bool,
    git_diff_scopes: bool,
    review_caps: Vec<String>,
    checkpoints: bool,
    secret_request: bool,
    pr_watch: bool,
    project_actions: bool,
    transcript_search: bool,
    quota_resume: bool,
    execution_planner: bool,
    memory_freshness: bool,
    portable_task: bool,
    ready: bool,
    projects: HashSet<PathBuf>,
    routes: HashSet<Route>,
    selected: Option<Scope>,
    discovery: Option<String>,
}
impl Access {
    /// A fresh, read-only phone surface for a lookup that is not a live session.
    ///
    /// Its reachability answer is the one a phone subscription would get; the
    /// other fields stay at their defaults because no frame is forwarded.
    pub(crate) fn for_phone(projects: HashSet<PathBuf>, routes: HashSet<Route>) -> Self {
        Self {
            class: crate::admin::DeviceClass::Phone,
            ready: true,
            projects,
            routes,
            ..Self::default()
        }
    }
    /// Track a host frame. Returns the frame the bridge itself must send the host next:
    /// the phone's surface, once a host hello lists that it negotiates one.
    fn host(&mut self, app: &App, bytes: &[u8]) -> io::Result<Option<Client>> {
        if !self.ready {
            match serde_json::from_slice::<Server>(bytes)? {
                Server::Hello {
                    version,
                    projects,
                    routes,
                    capabilities,
                    ..
                } if self.hello.is_some_and(|offer| version <= offer)
                    && ox_desk_core::host_protocol::supported(version) =>
                {
                    self.client_capabilities =
                        ox_desk_core::host_protocol::accepts_client_capabilities(
                            version,
                            &capabilities,
                        );
                    self.checkpoints = capabilities
                        .iter()
                        .any(|c| c == ox_desk_core::host_protocol::TURN_CHECKPOINTS);
                    self.review_caps = capabilities.to_vec();
                    self.git_diff_scopes = capabilities
                        .iter()
                        .any(|c| c == ox_desk_core::host_protocol::GIT_DIFF_SCOPES_CAPABILITY);
                    self.secret_request = capabilities
                        .iter()
                        .any(|c| c == ox_desk_core::host_protocol::SECRET_REQUEST_CAPABILITY);
                    self.pr_watch = capabilities
                        .iter()
                        .any(|c| c == ox_desk_core::host_protocol::PR_WATCH_CAPABILITY);
                    self.project_actions = capabilities
                        .iter()
                        .any(|c| c == ox_desk_core::host_protocol::PROJECT_ACTIONS_CAPABILITY);
                    self.transcript_search = capabilities
                        .iter()
                        .any(|c| c == ox_desk_core::host_protocol::TRANSCRIPT_SEARCH_CAPABILITY);
                    self.quota_resume = capabilities
                        .iter()
                        .any(|c| c == ox_desk_core::host_protocol::QUOTA_RESUME_CAPABILITY);
                    self.execution_planner = capabilities
                        .iter()
                        .any(|c| c == ox_desk_core::host_protocol::EXECUTION_PLANNER_CAPABILITY);
                    self.memory_freshness = capabilities
                        .iter()
                        .any(|c| c == ox_desk_core::host_protocol::MEMORY_FRESHNESS_CAPABILITY);
                    self.portable_task = capabilities
                        .iter()
                        .any(|c| c == ox_desk_core::host_protocol::PORTABLE_TASK_CAPABILITY);
                    self.ready = true;
                    self.projects = projects.into_iter().collect();
                    self.routes = routes.into_iter().collect();
                    // The bridge authenticated the device, so it states the surface. A
                    // phone's own declaration is never forwarded (see `permit`).
                    if capabilities
                        .iter()
                        .any(|c| c == ox_desk_core::surface::CAPABILITY)
                    {
                        return Ok(Some(Client::Surface {
                            surface: match self.class {
                                crate::admin::DeviceClass::Host => {
                                    return Err(io::Error::other(
                                        "Worker hosts use the worker link",
                                    ));
                                }
                                crate::admin::DeviceClass::Phone => {
                                    ox_desk_core::surface::Surface::Phone
                                }
                                crate::admin::DeviceClass::Desktop => {
                                    ox_desk_core::surface::Surface::Desktop
                                }
                            },
                        }));
                    }
                }
                // Let the client display the incompatible version. Keep the
                // connection unready, with no project or action permissions.
                Server::Hello { version, .. }
                    if !ox_desk_core::host_protocol::supported(version) => {}
                Server::Error { .. } => {}
                _ => return Err(io::Error::other("Incompatible session host")),
            }
        } else if self.discovery.is_some() {
            // Only discovery and error frames affect discovery state; parsing a narrow
            // envelope keeps mixed-release or unrelated frames from breaking the socket.
            #[derive(serde::Deserialize)]
            struct DiscoveryFrame {
                #[serde(rename = "type")]
                kind: String,
                #[serde(default)]
                id: Option<String>,
                #[serde(default)]
                scope: Option<Scope>,
            }
            let Ok(frame) = serde_json::from_slice::<DiscoveryFrame>(bytes) else {
                return Ok(None);
            };
            match frame.kind.as_str() {
                "discovered" if frame.id == self.discovery => {
                    if let Some(scope) = frame.scope {
                        app.discovered.lock().unwrap().insert(scope);
                    }
                }
                "discovered_end" | "error" if frame.id == self.discovery => {
                    self.discovery = None;
                }
                _ => {}
            }
        }
        Ok(None)
    }
    /// Whether `project` (or an enclosing host project) is known to this authenticated session.
    fn project_authorized(&self, app: &App, project: &Path) -> bool {
        self.projects
            .iter()
            .any(|p| p == project || ox_desk_core::projects::contains(p, project))
            || app.discovered.lock().unwrap().iter().any(|s| {
                s.project == project || ox_desk_core::projects::contains(&s.project, project)
            })
    }

    fn filter_outgoing_frame(&self, app: &App, bytes: &[u8]) -> Option<Vec<u8>> {
        if !bytes.starts_with(br#"{"type":"transcript_search","#) {
            return None;
        }
        let Ok(Server::TranscriptSearch {
            id,
            query,
            mut hits,
        }) = serde_json::from_slice::<Server>(bytes)
        else {
            return None;
        };
        let before = hits.len();
        hits.retain(|hit| {
            self.reachable(app, &hit.scope) || self.project_authorized(app, &hit.scope.project)
        });
        if hits.len() == before {
            return None;
        }
        serde_json::to_vec(&Server::TranscriptSearch { id, query, hits }).ok()
    }

    /// Whether a scope may be subscribed: listed in the hello, or discovered on this host.
    pub(crate) fn reachable(&self, app: &App, scope: &Scope) -> bool {
        // The Hello can predate API model discovery. The host validates the provider and
        // alias for a new API scope at launch. Subscription routes still have to be listed.
        (self.projects.contains(&scope.project)
            && (self.routes.contains(&scope.route) || scope.route.is_api()))
            || app.discovered.lock().unwrap().contains(scope)
    }
    /// A request that passed auth but was refused for its content: the request id, if it has
    /// one, and the reason. Those are answered with an error frame. Protocol and auth violations
    /// return `None` and still close the socket.
    fn invalid(&self, app: &App, req: &Client) -> Option<(Option<String>, String)> {
        if let Client::InspectHandoffTarget { id, scope }
        | Client::PrepareRemoteHandoff { id, scope, .. }
        | Client::ReceiveRemoteHandoff { id, scope, .. } = req
            && self.ready
            && !self.reachable(app, scope)
        {
            return Some((
                Some(id.clone()),
                "This checkout or route is no longer available on this host.".into(),
            ));
        }
        if let Client::SubmitSecret {
            id, scope, secret, ..
        } = req
            && self.ready
            && self.selected.as_ref() == Some(scope)
            && !id.is_empty()
            && id.len() <= 96
        {
            if !self.secret_request {
                return Some((
                    Some(id.clone()),
                    "Update OX on this host to provide secrets securely.".into(),
                ));
            }
            if secret.is_empty() || secret.len() > ox_desk_core::asks::MAX_SECRET_BYTES {
                return Some((
                    Some(id.clone()),
                    "Enter a non-empty secret of up to 64 KiB.".into(),
                ));
            }
        }
        if let Client::DeclineSecret { id, scope, .. } = req
            && self.ready
            && self.selected.as_ref() == Some(scope)
            && !id.is_empty()
            && id.len() <= 96
            && !self.secret_request
        {
            return Some((
                Some(id.clone()),
                "Update OX on this host to answer secret requests.".into(),
            ));
        }
        if let Client::EditProject { id, .. } = req
            && self.ready
            && !id.is_empty()
            && id.len() <= 96
        {
            return Some((Some(id.clone()), EDIT_PROJECT_SIGNED.into()));
        }
        if let Client::RunProjectAction { id, .. } | Client::ApproveRepoHook { id, .. } = req
            && self.ready
            && !id.is_empty()
            && id.len() <= 96
            && !self.project_actions
        {
            return Some((
                Some(id.clone()),
                "Update OX on this host to run repository actions or approve worktree hooks."
                    .into(),
            ));
        }
        if let Client::SearchTranscripts { id, query } = req
            && self.ready
            && !id.is_empty()
            && id.len() <= 96
        {
            if !self.transcript_search {
                return Some((
                    Some(id.clone()),
                    "Update OX on this host to search conversation transcripts.".into(),
                ));
            }
            if !query.is_valid() {
                return Some((
                    Some(id.clone()),
                    "Enter a valid transcript search query of up to 512 bytes.".into(),
                ));
            }
            if query
                .scope
                .as_ref()
                .is_some_and(|s| !self.reachable(app, s))
                || query
                    .project
                    .as_ref()
                    .is_some_and(|p| !self.project_authorized(app, p))
            {
                return Some((
                    Some(id.clone()),
                    "This project or billing route is not available on this host.".into(),
                ));
            }
        }
        if let Client::ReadWorkspaceFile {
            id,
            project,
            path,
            literal_path,
            ..
        } = req
            && self.ready
            && !id.is_empty()
            && id.len() <= 96
        {
            if path.as_os_str().is_empty()
                || path.as_os_str().len() > 4096
                || literal_path
                    .as_ref()
                    .is_some_and(|p| p.as_os_str().is_empty() || p.as_os_str().len() > 4096)
            {
                return Some((Some(id.clone()), "This file path is not valid.".into()));
            }
            let known = self.projects.contains(project)
                || app
                    .discovered
                    .lock()
                    .unwrap()
                    .iter()
                    .any(|s| &s.project == project);
            if !known {
                return Some((
                    Some(id.clone()),
                    "This project is not available on this host.".into(),
                ));
            }
        }
        if let Client::Subscribe {
            scope: Some(scope), ..
        } = req
        {
            if !self.ready || self.reachable(app, scope) {
                return None;
            }
            return Some((
                None,
                "This session's route is not available on this host. Check that the host can read its settings, then try again."
                    .into(),
            ));
        }
        let Client::Act {
            id,
            scope,
            action,
            approval,
        } = req
        else {
            return None;
        };
        if !self.ready
            || self.selected.as_ref() != Some(scope)
            || id.is_empty()
            || id.len() > 96
            || approval.is_some()
        {
            return None;
        }
        let message = match action {
            Action::StartWorker(start) => start.validate().err()?,
            Action::StartHandoff(start) => start.validate().err()?,
            Action::YoloGrant(grant, _) | Action::LinkedShellGrant(grant, _)
                if grant.is_empty() || grant.len() > 512 =>
            {
                "This approval target is not valid. Reopen the session and try again.".into()
            }
            Action::Mention(_, Some(query)) if query.len() > 512 => {
                "That mention search is too long. Shorten it and try again.".into()
            }
            Action::QueuePrompt(_, p) if !p.valid_from_device() => {
                "Check the follow-up's attachments, context and message length.".into()
            }
            Action::EditQueuedPrompt(_, id, text) if !valid_queue_edit(id, text) => {
                "Check the follow-up's identifier and message length.".into()
            }
            Action::SendImages(_, text, images) => {
                if text.len() > 128 * 1024 {
                    "This message is too long to send with attachments. Shorten it and try again."
                        .into()
                } else if !valid_uploads(images) {
                    format!(
                        "Choose up to {} files or images from this device, then send again.",
                        ox_desk_core::mentions::MAX_UPLOAD_FILES
                    )
                } else {
                    return None;
                }
            }
            Action::SetNextAccess(mode) | Action::SetAccess(_, mode)
                if !ox_desk_core::runtime::Access::choices(scope.route.runtime).contains(mode) =>
            {
                "That access mode is not available for this route. Choose another and try again."
                    .into()
            }
            a if a
                .review_capability()
                .is_some_and(|c| !self.review_caps.iter().any(|s| s == c)) =>
            {
                "Update this host to use review tools.".into()
            }
            Action::Fleet(..) | Action::GenerateReviewGuide(..) | Action::AskSideChat(..)
                if !action.valid_review_request(
                    |r| self.routes.contains(r),
                    self.git_diff_scopes,
                    self.checkpoints,
                ) =>
            {
                if matches!(action, Action::Fleet(..)) {
                    "Invalid Fleet selection, prompt, model or node count. Check OX_FLEET_MAX_NODES.".into()
                } else {
                    "Check the review route, model, Git scope and question size.".into()
                }
            }
            Action::Checkpoint(..)
            | Action::ReadGitDiff(
                _,
                ox_desk_core::host_protocol::GitDiffScope::Checkpoint { .. },
            ) if !self.checkpoints => "Update the host to use checkpoints.".into(),
            Action::ReadGitDiff(..) if !self.git_diff_scopes => {
                "Update OX on this host to inspect Git diff scopes.".into()
            }
            Action::ReadGitDiff(thread, request)
                if thread
                    .as_ref()
                    .is_some_and(|t| t.is_empty() || t.len() > 256)
                    || !request.is_valid() =>
            {
                "Enter a valid Git branch or worker ID without leading dashes or '..'.".into()
            }
            Action::WatchPr(..) | Action::StopWatchingPr(..) | Action::InvestigatePr(_)
                if !self.pr_watch =>
            {
                "Update OX on this host to watch GitHub pull requests.".into()
            }
            Action::WatchPr(thread, spec)
                if thread.is_empty() || thread.len() > 256 || !spec.is_valid() =>
            {
                "Provide a valid pull request identifier and poll settings.".into()
            }
            Action::ArmQuotaResume(..)
            | Action::CancelQuotaResume(_)
            | Action::CompactThread(_)
                if !self.quota_resume =>
            {
                "Update OX on this host to use quota auto-resume or idle compaction.".into()
            }
            Action::BuildExecutionPlan(_) if !self.execution_planner => {
                "Update OX on this host to use the Execution Planner.".into()
            }
            Action::BuildExecutionPlan(req) if !req.is_valid() => {
                "Check the execution planner request bounds and try again.".into()
            }
            Action::PreflightPortableTask(_) if !self.portable_task => {
                "Update OX on this host to inspect portable tasks.".into()
            }
            Action::PreflightPortableTask(req) if !req.is_valid() => {
                "Check the portable task preflight parameters and try again.".into()
            }
            Action::ManageMemoryLifecycle(..) if !self.memory_freshness => {
                "Update OX on this host to manage memory freshness.".into()
            }
            Action::ManageMemoryLifecycle(thread, op)
                if thread
                    .as_ref()
                    .is_some_and(|t| t.is_empty() || t.len() > 256)
                    || !op.is_valid() =>
            {
                "Provide a valid memory identifier and note text.".into()
            }
            _ if self.class == crate::admin::DeviceClass::Desktop => {
                "This action is unavailable over a remote desktop connection.".into()
            }
            _ => return None,
        };
        Some((Some(id.clone()), message))
    }
    fn permit(&mut self, app: &App, req: &Client) -> bool {
        match req {
            Client::Hello { version } if self.hello.is_none() => {
                self.hello = Some(*version);
                true
            }
            Client::Discover { id, .. }
                if self.ready && self.discovery.is_none() && id.len() <= 96 && !id.is_empty() =>
            {
                self.discovery = Some(id.clone());
                true
            }
            Client::Capabilities { capabilities } => {
                ox_desk_core::host_protocol::valid_client_capabilities(capabilities)
                    && std::mem::take(&mut self.client_capabilities)
            }
            Client::WatchHost if self.ready => true,
            // Reads limits the host's own stock clients report; the host bounds how often.
            Client::RefreshSubscriptionUsage { .. } if self.ready => true,
            Client::WatchCatalog if self.ready => {
                self.selected = None;
                true
            }
            Client::WatchHandoffReads { .. } | Client::FinishHandoffRead { .. } => {
                self.ready
                    && matches!(
                        self.class,
                        crate::admin::DeviceClass::Desktop | crate::admin::DeviceClass::Phone
                    )
            }
            Client::ReadHandoffPage { id, scope, .. } => {
                self.ready
                    && matches!(
                        self.class,
                        crate::admin::DeviceClass::Desktop | crate::admin::DeviceClass::Phone
                    )
                    && !id.is_empty()
                    && id.len() <= 96
                    && self.reachable(app, scope)
            }
            Client::InspectHandoffTarget { id, scope } => {
                self.ready && !id.is_empty() && id.len() <= 96 && self.reachable(app, scope)
            }
            Client::PrepareRemoteHandoff {
                id, scope, start, ..
            } => {
                self.ready
                    && !id.is_empty()
                    && id.len() <= 96
                    && self.reachable(app, scope)
                    && start.validate().is_ok()
            }
            Client::ReceiveRemoteHandoff { id, scope, packet } => {
                self.ready
                    && !id.is_empty()
                    && id.len() <= 96
                    && self.reachable(app, scope)
                    && packet.start.validate().is_ok()
            }
            Client::WorkerHosts { id, project }
                if self.ready && !id.is_empty() && id.len() <= 96 =>
            {
                self.projects.contains(project)
                    || app
                        .discovered
                        .lock()
                        .unwrap()
                        .iter()
                        .any(|s| &s.project == project)
            }
            // A read-only listing of the host's live processes, answered by `Server::Processes`.
            Client::ListProcesses { id } if self.ready && id.len() <= 96 && !id.is_empty() => true,
            // The counts, resources and usage a fleet card shows: the same reads as
            // `WatchCatalog` and `RefreshSubscriptionUsage`, without the catalog.
            Client::FleetSummary { id } if self.ready && id.len() <= 96 && !id.is_empty() => true,
            // A new empty scratch folder, like opening a session, is not configuration.
            // Project edits are, so they travel as signed settings requests
            // (`project_edits.rs`) and `invalid` answers this frame with where to send it.
            Client::NewScratch { id } if self.ready && id.len() <= 96 && !id.is_empty() => true,
            // A worktree is a session's checkout, like a scratch folder: not configuration.
            // The host records the path before it answers, so the client's next
            // connection lists it in the Hello and may subscribe to it.
            Client::NewWorktree {
                id,
                project,
                name,
                approved_hooks,
                operation_id,
                ..
            } if self.ready
                && !id.is_empty()
                && id.len() <= 96
                && name.as_ref().is_none_or(|n| n.len() <= 128)
                && approved_hooks.len() <= 32
                && approved_hooks.iter().all(|h| h.len() <= 128)
                && operation_id
                    .as_ref()
                    .is_none_or(|op| !op.is_empty() && op.len() <= 128) =>
            {
                self.project_authorized(app, project)
            }
            Client::Worktrees { id, project } if self.ready && !id.is_empty() && id.len() <= 96 => {
                self.project_authorized(app, project)
            }
            Client::RemoveWorktree {
                id,
                project,
                path,
                approved_hooks,
                operation_id,
                ..
            } if self.ready
                && !id.is_empty()
                && id.len() <= 96
                && !path.as_os_str().is_empty()
                && approved_hooks.len() <= 32
                && approved_hooks.iter().all(|h| h.len() <= 128)
                && operation_id
                    .as_ref()
                    .is_none_or(|op| !op.is_empty() && op.len() <= 128) =>
            {
                self.project_authorized(app, project)
            }
            Client::RunProjectAction {
                id,
                project,
                checkout,
                action,
                approved_sha256,
                ..
            } if self.ready
                && self.project_actions
                && matches!(
                    self.class,
                    crate::admin::DeviceClass::Desktop | crate::admin::DeviceClass::Phone
                )
                && !id.is_empty()
                && id.len() <= 96
                && !action.is_empty()
                && action.len() <= 64
                && approved_sha256.as_ref().is_none_or(|s| s.len() <= 128)
                && checkout.as_ref().is_none_or(|co| {
                    self.project_authorized(app, co)
                        || ox_desk_core::projects::contains(project, co)
                }) =>
            {
                self.project_authorized(app, project)
            }
            Client::ApproveRepoHook {
                id,
                project,
                sha256,
            } if self.ready
                && self.project_actions
                && matches!(
                    self.class,
                    crate::admin::DeviceClass::Desktop | crate::admin::DeviceClass::Phone
                )
                && !id.is_empty()
                && id.len() <= 96
                && !sha256.is_empty()
                && sha256.len() <= 32
                && sha256.iter().all(|h| h.len() <= 128) =>
            {
                self.project_authorized(app, project)
            }
            Client::SearchTranscripts { id, query }
                if self.ready
                    && self.transcript_search
                    && matches!(
                        self.class,
                        crate::admin::DeviceClass::Desktop | crate::admin::DeviceClass::Phone
                    )
                    && !id.is_empty()
                    && id.len() <= 96
                    && query.is_valid()
                    && query.scope.as_ref().is_none_or(|s| self.reachable(app, s))
                    && query
                        .project
                        .as_ref()
                        .is_none_or(|p| self.project_authorized(app, p)) =>
            {
                true
            }
            Client::ReadWorkspaceFile {
                id,
                project,
                path,
                literal_path,
                ..
            } if self.ready
                && !id.is_empty()
                && id.len() <= 96
                && !path.as_os_str().is_empty()
                && path.as_os_str().len() <= 4096
                && literal_path
                    .as_ref()
                    .is_none_or(|p| !p.as_os_str().is_empty() && p.as_os_str().len() <= 4096) =>
            {
                self.projects.contains(project)
                    || app
                        .discovered
                        .lock()
                        .unwrap()
                        .iter()
                        .any(|s| &s.project == project)
            }
            Client::Subscribe {
                scope, terminal, ..
            } if self.ready && !terminal => {
                if scope.as_ref().is_some_and(|s| !self.reachable(app, s)) {
                    return false;
                }
                self.selected = scope.clone();
                true
            }
            Client::SubmitSecret {
                id,
                scope,
                approval,
                secret,
                ..
            } if self.ready
                && self.secret_request
                && matches!(
                    self.class,
                    crate::admin::DeviceClass::Desktop | crate::admin::DeviceClass::Phone
                )
                && self.selected.as_ref() == Some(scope)
                && !id.is_empty()
                && id.len() <= 96
                && !approval.is_empty()
                && approval.len() <= 256
                && !secret.is_empty()
                && secret.len() <= ox_desk_core::asks::MAX_SECRET_BYTES =>
            {
                true
            }
            Client::DeclineSecret {
                id,
                scope,
                approval,
                ..
            } if self.ready
                && self.secret_request
                && matches!(
                    self.class,
                    crate::admin::DeviceClass::Desktop | crate::admin::DeviceClass::Phone
                )
                && self.selected.as_ref() == Some(scope)
                && !id.is_empty()
                && id.len() <= 96
                && !approval.is_empty()
                && approval.len() <= 256 =>
            {
                true
            }
            Client::Act {
                id,
                scope,
                action,
                approval,
            } if self.ready
                && self.selected.as_ref() == Some(scope)
                && id.len() <= 96
                && !id.is_empty() =>
            {
                match action {
                    Action::SelectThread(_)
                    | Action::GenerateTitle(_)
                    | Action::RenameThread(..)
                    | Action::ArchiveThread(_)
                    | Action::ForkThread(_)
                    | Action::ReadAccountLimits
                    | Action::NativeCommand(..)
                    | Action::ModelOptions(..)
                    | Action::LoadOlder(_)
                    | Action::ReadItems(..)
                    | Action::MoreThreads
                    | Action::Stop(_)
                    | Action::EndSession(_)
                    | Action::ForceEndSession(_)
                    | Action::ReorderQueuedPrompt(..)
                    | Action::PromoteQueuedPrompt(..)
                    | Action::RemoveQueuedPrompt(..)
                    | Action::SendText(..) => approval.is_none(),
                    Action::QueuePrompt(_, p) => approval.is_none() && p.valid_from_device(),
                    Action::EditQueuedPrompt(_, id, text) => {
                        approval.is_none() && valid_queue_edit(id, text)
                    }
                    Action::DismissNotice => approval.is_none(),
                    Action::NewDraft
                    | Action::PaletteMore
                    | Action::OpenCatalogRow(_)
                    | Action::ConfirmAliasAndResume(_)
                    | Action::ResumeHere(_)
                        if self.class == crate::admin::DeviceClass::Desktop =>
                    {
                        approval.is_none()
                    }
                    Action::SearchThreads(query) | Action::PaletteSearch(query)
                        if self.class == crate::admin::DeviceClass::Desktop =>
                    {
                        approval.is_none() && query.len() <= 4096
                    }
                    Action::StartWorker(start) => approval.is_none() && start.validate().is_ok(),
                    Action::StartHandoff(start) => approval.is_none() && start.validate().is_ok(),
                    Action::MoveSession(start) => {
                        approval.is_none()
                            && !start.thread.is_empty()
                            && start.thread.len() <= 256
                            && crate::paired_hosts::valid_id(&start.destination)
                            && crate::paired_hosts::valid_id(&start.operation)
                    }
                    Action::CancelMove(id) | Action::CheckMove(id) | Action::RetryMove(id) => {
                        approval.is_none() && crate::paired_hosts::valid_id(id)
                    }
                    Action::DismissError(id) => {
                        approval.is_none() && !id.is_empty() && id.len() <= 512
                    }
                    Action::Fleet(id, _)
                    | Action::Evidence(id)
                    | Action::GenerateReviewGuide(id, _)
                    | Action::CancelReviewGuide(id)
                    | Action::AskSideChat(id, _)
                    | Action::CancelSideChat(id)
                    | Action::CloseSideChat(id)
                    | Action::ClearSideChat(id) => {
                        approval.is_none()
                            && !id.is_empty()
                            && id.len() <= 256
                            && action.valid_review_request(
                                |r| self.routes.contains(r),
                                self.git_diff_scopes,
                                self.checkpoints,
                            )
                            && action
                                .review_capability()
                                .is_some_and(|c| self.review_caps.iter().any(|s| s == c))
                    }
                    Action::Checkpoint(id, turn, _) => {
                        self.checkpoints
                            && approval.is_none()
                            && !id.is_empty()
                            && id.len() <= 256
                            && !turn.is_empty()
                            && turn.len() <= 512
                    }
                    Action::ReadGitDiff(thread, request) => {
                        (!matches!(
                            request,
                            ox_desk_core::host_protocol::GitDiffScope::Checkpoint { .. }
                        ) || self.checkpoints)
                            && self.git_diff_scopes
                            && approval.is_none()
                            && thread
                                .as_ref()
                                .is_none_or(|t| !t.is_empty() && t.len() <= 256)
                            && request.is_valid()
                    }
                    Action::WatchPr(thread, spec) => {
                        self.pr_watch
                            && approval.is_none()
                            && !thread.is_empty()
                            && thread.len() <= 256
                            && spec.is_valid()
                    }
                    Action::StopWatchingPr(thread, _) | Action::InvestigatePr(thread) => {
                        self.pr_watch
                            && approval.is_none()
                            && !thread.is_empty()
                            && thread.len() <= 256
                    }
                    Action::ArmQuotaResume(thread, _)
                    | Action::CancelQuotaResume(thread)
                    | Action::CompactThread(thread) => {
                        self.quota_resume
                            && approval.is_none()
                            && !thread.is_empty()
                            && thread.len() <= 256
                    }
                    Action::BuildExecutionPlan(req) => {
                        self.execution_planner && approval.is_none() && req.is_valid()
                    }
                    Action::PreflightPortableTask(req) => {
                        self.portable_task && approval.is_none() && req.is_valid()
                    }
                    Action::ManageMemoryLifecycle(thread, op) => {
                        self.memory_freshness
                            && approval.is_none()
                            && thread
                                .as_ref()
                                .is_none_or(|t| !t.is_empty() && t.len() <= 256)
                            && op.is_valid()
                    }
                    Action::YoloGrant(id, _) | Action::LinkedShellGrant(id, _) => {
                        approval.is_none() && !id.is_empty() && id.len() <= 512
                    }
                    Action::Mention(_, query) => {
                        approval.is_none() && query.as_ref().is_none_or(|q| q.len() <= 512)
                    }
                    Action::SendImages(_, text, images) => {
                        approval.is_none() && text.len() <= 128 * 1024 && valid_uploads(images)
                    }
                    Action::SetNextAccess(mode) | Action::SetAccess(_, mode) => {
                        approval.is_none()
                            && ox_desk_core::runtime::Access::choices(scope.route.runtime)
                                .contains(mode)
                    }
                    Action::AnswerAsk(..)
                    | Action::AnswerQuestions(..)
                    | Action::AnswerOpenCodeQuestions(..) => approval
                        .as_ref()
                        .is_some_and(|s| !s.is_empty() && s.len() <= 256),
                    _ => false,
                }
            }
            _ => false,
        }
    }
}
/// What a client that does not compress its session socket is told. Every
/// client from this release asks; an older one has to be updated.
pub(crate) const UPDATE_CLIENT: &str = "This host sends compressed sessions, which this version of OX does not read. Update OX on this device, then reconnect.";

/// Every message to the device is the next piece of one zstd stream. It
/// decodes to the local adapter's stream: newline-ended JSON frames, and
/// history frames in [`history_stream`](ox_desk_core::host_protocol::history_stream) blocks.
pub(crate) async fn session(app: App, id: String, mut ws: WebSocket, compressed: bool) {
    if !compressed {
        // An older client sends its proof and then its hello, and reads this
        // as the reply. Keep the socket open until the hello, so that client
        // is still sending when the error reaches it.
        let _ = timeout(Duration::from_secs(5), ws.recv()).await;
        if let Ok(frame) = serde_json::to_string(&Server::Error {
            id: None,
            message: UPDATE_CLIENT.into(),
        }) {
            let _ = timeout(Duration::from_secs(5), ws.send(Message::Text(frame.into()))).await;
        }
        let _ = timeout(Duration::from_secs(5), ws.recv()).await;
        let _ = timeout(Duration::from_secs(1), ws.send(Message::Close(None))).await;
        return;
    }
    let Ok(mut compressor) = crate::stream_compression::Compressor::new() else {
        return;
    };
    let Ok(Some(Ok(Message::Text(frame)))) = timeout(Duration::from_secs(5), ws.recv()).await
    else {
        return;
    };
    let Ok(proof) = serde_json::from_str::<Proof>(&frame) else {
        return;
    };
    let (mut changes, class) = {
        let mut s = app.state.lock().unwrap();
        if !s.prove(&id, Purpose::Connect, &proof.nonce, &proof.signature) {
            return;
        }
        let Some(class) = s.device_class(&id) else {
            return;
        };
        (s.changed.subscribe(), class)
    };
    let Ok(host) = connect(&app.host).await else {
        return;
    };
    let (r, mut w) = host.into_split();
    let mut r = BufReader::with_capacity(64 * 1024, r);
    let mut buf = Vec::new();
    let mut access = Access {
        class,
        ..Access::default()
    };
    let mut in_history = false;
    loop {
        if !app.state.lock().unwrap().active_device(&id) {
            break;
        }
        tokio::select! {biased;
            _=changes.changed()=>{},
            msg=ws.recv(), if !in_history=>{
                let Some(Ok(msg))=msg else{break};
                match msg{
                    Message::Text(s)=>{
                        let parsed=serde_json::from_str::<Client>(&s);
                        drop(s);
                        let Ok(req)=parsed else{break};
                        if !access.permit(&app,&req) {
                            // Answer the refused request with its reason and keep the socket open.
                            let Some((request,message))=access.invalid(&app,&req) else{break};
                            if !app.state.lock().unwrap().alive(&id){break}
                            let Ok(mut frame)=serde_json::to_vec(&Server::Error{id:request,message}) else{break};
                            frame.push(b'\n');
                            let Ok(frame)=compressor.message(&frame) else{break};
                            if !matches!(timeout(Duration::from_secs(8),ws.send(Message::Binary(frame.into()))).await,Ok(Ok(()))){break}
                            continue;
                        }
                        if !app.state.lock().unwrap().alive(&id){break}
                        if !matches!(timeout(Duration::from_secs(5),write(&mut w,&req)).await,Ok(Ok(()))){break}
                    }
                    Message::Ping(_) | Message::Pong(_)=>{},
                    _=>break
                }
            },
            frame=host_output(&mut r,&mut buf,access.ready,in_history)=>{
                let Ok(kind)=frame else{break};
                let compressed = match kind {
                    HostOutputKind::HistoryBlock => {
                        let marker: &[u8] = if in_history { &[] } else { &[history_stream::MARKER] };
                        in_history = buf.len() == BLOCK_BYTES;
                        compressor.message_in_steps(&[marker, &(buf.len() as u32).to_be_bytes(), &buf]).await
                    }
                    HostOutputKind::Line => {
                        let Ok(declare)=access.host(&app,&buf) else{break};
                        if let Some(declare)=declare
                            && (!app.state.lock().unwrap().alive(&id) || !matches!(timeout(Duration::from_secs(5),write(&mut w,&declare)).await,Ok(Ok(())))){break}
                        let rewritten = access.filter_outgoing_frame(&app, &buf);
                        let payload: &[u8] = rewritten.as_deref().unwrap_or(&buf);
                        compressor.message_in_steps(&[payload, b"\n"]).await
                    }
                };
                buf.clear();
                if buf.capacity() > BLOCK_BYTES {
                    buf.shrink_to(BLOCK_BYTES);
                }
                let Ok(compressed)=compressed else{break};
                let message = Message::Binary(compressed.into());
                if !app.state.lock().unwrap().alive(&id){break}
                if !matches!(timeout(Duration::from_secs(8),ws.send(message)).await,Ok(Ok(()))){break}
            },
        }
    }
    let _ = timeout(Duration::from_secs(1), ws.send(Message::Close(None))).await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use ox_desk_core::host_protocol::VERSION;
    use ox_desk_core::runtime::Runtime;
    #[tokio::test]
    async fn only_opted_in_history_uses_binary_blocks() {
        for (prefix, history) in [
            (r#"{"type":"snapshot","#, true),
            (r#"{"type":"delta","#, true),
            (r#"{"type":"discovered","#, false),
        ] {
            let mut frame = prefix.as_bytes().to_vec();
            frame.resize(BLOCK_BYTES, b' ');
            frame.push(b'\n');
            for requested in [false, true] {
                let mut input = frame.as_slice();
                let mut partial = Vec::new();
                match host_output(&mut input, &mut partial, requested, false)
                    .await
                    .unwrap()
                {
                    HostOutputKind::Line => {
                        assert!(!requested || !history);
                        assert_eq!(partial.len(), BLOCK_BYTES);
                        partial.clear();
                    }
                    HostOutputKind::HistoryBlock => {
                        assert!(requested && history);
                        assert_eq!(partial.len(), BLOCK_BYTES);
                        partial.clear();
                        assert!(matches!(
                            host_output(&mut input, &mut partial, requested, true)
                                .await
                                .unwrap(),
                            HostOutputKind::HistoryBlock
                        ));
                        assert!(partial.is_empty());
                    }
                }
                assert!(input.is_empty());
            }
        }
    }

    #[test]
    fn the_bridge_reads_subscription_routes_from_a_grouped_hello() {
        use ox_desk_core::runtime::Billing;
        let dir = tempfile::tempdir().unwrap();
        std::fs::set_permissions(
            dir.path(),
            std::os::unix::fs::PermissionsExt::from_mode(0o700),
        )
        .unwrap();
        let app = App {
            jobs: None,
            moves: None,
            state: std::sync::Arc::new(std::sync::Mutex::new(
                crate::state::State::load(dir.path()).unwrap(),
            )),
            host: Default::default(),
            slots: std::sync::Arc::new(tokio::sync::Semaphore::new(1)),
            inventory: Default::default(),
            discovered: Default::default(),
            terminals: Default::default(),
            shells: Default::default(),
            push_relay: None,
        };
        let mut routes = vec![Route::CODEX_SUBSCRIPTION];
        routes.extend((0..50).map(|i| Route {
            runtime: Runtime::Codex,
            billing: Billing::Api(format!("provider/model-{i}")),
        }));
        routes.extend((0..50).map(|i| Route {
            runtime: Runtime::OpenCode,
            billing: Billing::Api(format!("provider/model-{i}")),
        }));
        let hello = serde_json::to_value(Server::Hello {
            version: VERSION,
            projects: vec!["/approved".into()],
            routes: routes.clone(),
            capabilities: vec![],
            host: None,
        })
        .unwrap();
        assert_eq!(hello["routes"]["aliases"].as_array().unwrap().len(), 1);
        let mut a = Access::default();
        assert!(a.permit(&app, &Client::Hello { version: VERSION }));
        a.host(&app, &serde_json::to_vec(&hello).unwrap()).unwrap();
        assert!(a.ready);
        assert_eq!(a.routes, routes.into_iter().collect());
        let scope = |route| Scope {
            project: "/approved".into(),
            route,
        };
        assert!(a.reachable(&app, &scope(Route::CODEX_SUBSCRIPTION)));
        assert!(!a.reachable(
            &app,
            &scope(Route {
                runtime: Runtime::Claude,
                billing: Billing::Subscription,
            })
        ));
    }

    #[test]
    fn the_bridge_declares_the_phone_itself_and_never_forwards_a_declaration() {
        use ox_desk_core::surface::{CAPABILITY, Surface};
        let dir = tempfile::tempdir().unwrap();
        std::fs::set_permissions(
            dir.path(),
            std::os::unix::fs::PermissionsExt::from_mode(0o700),
        )
        .unwrap();
        let app = App {
            jobs: None,
            moves: None,
            state: std::sync::Arc::new(std::sync::Mutex::new(
                crate::state::State::load(dir.path()).unwrap(),
            )),
            host: Default::default(),
            slots: std::sync::Arc::new(tokio::sync::Semaphore::new(1)),
            inventory: Default::default(),
            discovered: Default::default(),
            terminals: Default::default(),
            shells: Default::default(),
            push_relay: None,
        };
        let hello = |capabilities: Vec<String>| {
            serde_json::to_vec(&Server::Hello {
                version: VERSION,
                projects: vec![],
                routes: vec![],
                capabilities,
                host: None,
            })
            .unwrap()
        };
        // An older host: nothing to declare, so the phone gets generic guidance.
        let mut old = Access::default();
        assert!(old.permit(&app, &Client::Hello { version: VERSION }));
        assert!(old.host(&app, &hello(vec![])).unwrap().is_none());
        let capabilities = Client::Capabilities {
            capabilities: Default::default(),
        };
        assert!(!old.permit(&app, &capabilities));
        // Native clients need the selected version for the recovery card.
        // Forward that diagnostic without enabling any session requests.
        let mut mismatch = Access::default();
        assert!(mismatch.permit(&app, &Client::Hello { version: VERSION }));
        let mut reply: serde_json::Value = serde_json::from_slice(&hello(vec![
            ox_desk_core::host_protocol::CLIENT_CAPABILITIES.into(),
        ]))
        .unwrap();
        reply["version"] = serde_json::json!(ox_desk_core::host_protocol::MIN_VERSION - 1);
        assert!(
            mismatch
                .host(&app, &serde_json::to_vec(&reply).unwrap())
                .unwrap()
                .is_none()
        );
        assert!(!mismatch.permit(&app, &capabilities));
        assert!(!mismatch.permit(&app, &Client::WatchHost));
        let mut current = Access::default();
        assert!(!current.permit(&app, &capabilities));
        assert!(current.permit(&app, &Client::Hello { version: VERSION }));
        current
            .host(
                &app,
                &hello(vec![
                    ox_desk_core::host_protocol::CLIENT_CAPABILITIES.into(),
                ]),
            )
            .unwrap();
        for capabilities in [
            (0..65).map(|n| n.to_string()).collect(),
            ["é".repeat(33)].into(),
        ] {
            assert!(!current.permit(&app, &Client::Capabilities { capabilities }));
        }
        let capabilities = Client::Capabilities {
            capabilities: (0..64).map(|n| format!("{n:064}")).collect(),
        };
        assert!(current.permit(&app, &capabilities));
        assert!(!current.permit(&app, &capabilities));
        // A host that negotiates surfaces gets the phone's from the bridge.
        let mut a = Access::default();
        let declare = Client::Surface {
            surface: Surface::Desktop,
        };
        assert!(!a.permit(&app, &declare), "not before the hello either");
        assert!(a.permit(&app, &Client::Hello { version: VERSION }));
        let frame = a.host(&app, &hello(vec![CAPABILITY.into()])).unwrap();
        assert!(matches!(
            frame,
            Some(Client::Surface {
                surface: Surface::Phone
            })
        ));
        assert!(
            !a.permit(&app, &declare),
            "a browser cannot claim to be the desktop"
        );
        assert!(a.invalid(&app, &declare).is_none(), "it closes the socket");
        let mut desktop = Access {
            class: crate::admin::DeviceClass::Desktop,
            ..Default::default()
        };
        assert!(desktop.permit(
            &app,
            &Client::Hello {
                version: VERSION + 1
            }
        ));
        assert!(matches!(
            desktop.host(&app, &hello(vec![CAPABILITY.into()])).unwrap(),
            Some(Client::Surface {
                surface: Surface::Desktop
            })
        ));
        assert!(!desktop.permit(&app, &declare));
        assert!(!desktop.permit(
            &app,
            &Client::Subscribe {
                scope: None,
                after: None,
                terminal: true
            }
        ));
    }

    #[test]
    fn project_edits_need_a_signed_request_and_scratch_folders_follow_the_hello() {
        use ox_desk_core::host_protocol::{ProjectEdit, ProjectWorkers};
        let dir = tempfile::tempdir().unwrap();
        std::fs::set_permissions(
            dir.path(),
            std::os::unix::fs::PermissionsExt::from_mode(0o700),
        )
        .unwrap();
        let app = App {
            jobs: None,
            moves: None,
            state: std::sync::Arc::new(std::sync::Mutex::new(
                crate::state::State::load(dir.path()).unwrap(),
            )),
            host: Default::default(),
            slots: std::sync::Arc::new(tokio::sync::Semaphore::new(1)),
            inventory: Default::default(),
            discovered: Default::default(),
            terminals: Default::default(),
            shells: Default::default(),
            push_relay: None,
        };
        let hello = serde_json::to_vec(&Server::Hello {
            version: VERSION,
            projects: vec![],
            routes: vec![],
            capabilities: vec![],
            host: None,
        })
        .unwrap();
        let rules = |id: &str| Client::EditProject {
            id: id.into(),
            edit: ProjectEdit::Update {
                project: "p1".into(),
                name: None,
                repository: None,
                folders: None,
                workers: Some(ProjectWorkers {
                    yolo_grant: Some(true),
                    ..Default::default()
                }),
                new_session: None,
            },
            revision: None,
        };
        let pin = || Client::EditProject {
            id: "e2".into(),
            edit: ProjectEdit::Pin {
                project: "p1".into(),
                pinned: true,
            },
            revision: Some(3),
        };
        let scratch = |id: &str| Client::NewScratch { id: id.into() };
        for class in [
            crate::admin::DeviceClass::Phone,
            crate::admin::DeviceClass::Desktop,
        ] {
            let mut a = Access {
                class,
                ..Access::default()
            };
            assert!(!a.permit(&app, &scratch("s1")), "refused before the hello");
            assert!(a.permit(&app, &Client::Hello { version: VERSION }));
            a.host(&app, &hello).unwrap();
            assert!(a.permit(&app, &scratch("s1")));
            assert!(!a.permit(&app, &scratch("")));
            // No project edit is forwarded unsigned, worker rules least of all. The
            // client is told where to send it and the socket stays open.
            for edit in [rules("e1"), pin()] {
                assert!(!a.permit(&app, &edit));
                let (id, message) = a.invalid(&app, &edit).unwrap();
                assert!(id.is_some());
                assert_eq!(message, EDIT_PROJECT_SIGNED);
            }
            assert!(
                a.invalid(&app, &rules("")).is_none(),
                "a malformed request closes the socket like other protocol violations"
            );
        }
    }

    #[test]
    fn browser_actions_use_subscribed_route_and_native_permission_modes() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::set_permissions(
            dir.path(),
            std::os::unix::fs::PermissionsExt::from_mode(0o700),
        )
        .unwrap();
        let app = App {
            jobs: None,
            moves: None,
            state: std::sync::Arc::new(std::sync::Mutex::new(
                crate::state::State::load(dir.path()).unwrap(),
            )),
            host: Default::default(),
            slots: std::sync::Arc::new(tokio::sync::Semaphore::new(1)),
            inventory: Default::default(),
            discovered: Default::default(),
            terminals: Default::default(),
            shells: Default::default(),
            push_relay: None,
        };
        let mut a = Access::default();
        let route = Route::CODEX_SUBSCRIPTION;
        let scope = Scope {
            project: "/approved".into(),
            route: route.clone(),
        };
        let mut other = scope.clone();
        other.project = "/other".into();
        let readiness = Client::LocalOpenCodeAvailable {
            project: scope.project.clone(),
        };
        assert!(!a.permit(&app, &readiness));
        assert!(a.permit(&app, &Client::Hello { version: VERSION }));
        let hello = Server::Hello {
            version: VERSION,
            projects: vec![scope.project.clone()],
            routes: vec![route],
            capabilities: vec![],
            host: None,
        };
        a.host(&app, &serde_json::to_vec(&hello).unwrap()).unwrap();
        assert!(!a.permit(&app, &readiness));
        let opencode = Client::Subscribe {
            scope: Some(Scope {
                project: scope.project.clone(),
                route: Route {
                    runtime: Runtime::OpenCode,
                    billing: ox_desk_core::runtime::Billing::Api("local/model".into()),
                },
            }),
            after: None,
            terminal: false,
        };
        // OpenCode runs on an API route, which the host validates at launch like any other.
        assert!(a.permit(&app, &opencode));
        assert!(a.invalid(&app, &opencode).is_none());
        // A worktree of a listed project needs no signed request: it is a checkout.
        assert!(a.permit(
            &app,
            &Client::NewWorktree {
                id: "w1".into(),
                project: scope.project.clone(),
                name: Some("fix".into()),
                approved_hooks: Vec::new(),
                skip_hooks: false,
                operation_id: None,
            }
        ));
        assert!(a.permit(
            &app,
            &Client::Worktrees {
                id: "w2".into(),
                project: scope.project.clone(),
            }
        ));
        assert!(a.permit(
            &app,
            &Client::RemoveWorktree {
                id: "w3".into(),
                project: scope.project.clone(),
                path: scope.project.join(".worktrees/fix"),
                force: false,
                approved_hooks: Vec::new(),
                skip_hooks: false,
                operation_id: None,
            }
        ));
        assert!(!a.permit(
            &app,
            &Client::NewWorktree {
                id: "w4".into(),
                project: "/elsewhere".into(),
                name: None,
                approved_hooks: Vec::new(),
                skip_hooks: false,
                operation_id: None,
            }
        ));
        assert!(!a.permit(
            &app,
            &Client::Worktrees {
                id: "".into(),
                project: scope.project.clone(),
            }
        ));
        assert!(!a.permit(
            &app,
            &Client::Subscribe {
                scope: Some(other.clone()),
                after: None,
                terminal: false,
            }
        ));
        assert!(a.permit(
            &app,
            &Client::Subscribe {
                scope: Some(scope.clone()),
                after: None,
                terminal: false,
            }
        ));
        let act = |s: Scope, action, approval| Client::Act {
            id: "request".into(),
            scope: s,
            action,
            approval,
        };
        assert!(!a.permit(
            &app,
            &act(other.clone(), Action::Stop("thread".into()), None)
        ));
        assert!(!a.permit(&app, &act(other, Action::MoreThreads, None)));
        assert!(a.permit(&app, &act(scope.clone(), Action::MoreThreads, None)));
        assert!(a.permit(
            &app,
            &act(
                scope.clone(),
                Action::SetNextAccess(ox_desk_core::runtime::Access::Yolo),
                None
            )
        ));
        assert!(!a.permit(
            &app,
            &act(
                scope.clone(),
                Action::SetNextAccess(ox_desk_core::runtime::Access::BypassPermissions),
                None
            )
        ));
        assert!(!a.permit(
            &app,
            &act(
                scope.clone(),
                Action::PaletteCommand(None, "/terminal".into()),
                None
            )
        ));
        assert!(!a.permit(&app, &act(scope.clone(), Action::Terminal(None), None)));
        assert!(!a.permit(
            &app,
            &act(
                scope,
                Action::AnswerAsk(ox_desk_core::runtime::RequestId::Number(1), 0),
                None
            )
        ));
    }

    #[test]
    fn refused_content_answers_its_request_and_keeps_the_socket() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::set_permissions(
            dir.path(),
            std::os::unix::fs::PermissionsExt::from_mode(0o700),
        )
        .unwrap();
        let app = App {
            jobs: None,
            moves: None,
            state: std::sync::Arc::new(std::sync::Mutex::new(
                crate::state::State::load(dir.path()).unwrap(),
            )),
            host: Default::default(),
            slots: std::sync::Arc::new(tokio::sync::Semaphore::new(1)),
            inventory: Default::default(),
            discovered: Default::default(),
            terminals: Default::default(),
            shells: Default::default(),
            push_relay: None,
        };
        let route = Route::CODEX_SUBSCRIPTION;
        let scope = Scope {
            project: "/approved".into(),
            route: route.clone(),
        };
        let mut a = Access::default();
        assert!(a.permit(&app, &Client::Hello { version: VERSION }));
        let hello = Server::Hello {
            version: VERSION,
            projects: vec![scope.project.clone()],
            routes: vec![route.clone()],
            capabilities: vec![],
            host: None,
        };
        a.host(&app, &serde_json::to_vec(&hello).unwrap()).unwrap();
        assert!(a.permit(
            &app,
            &Client::Subscribe {
                scope: Some(scope.clone()),
                after: None,
                terminal: false,
            }
        ));
        let act = |action, approval: Option<String>| Client::Act {
            id: "request".into(),
            scope: scope.clone(),
            action,
            approval,
        };
        let image = || {
            ox_desk_core::mentions::ImageInput::Clipboard(
                "image/png".into(),
                "data:image/png;base64,AAAA".into(),
            )
        };
        let document = |name: &str| ox_desk_core::mentions::ImageInput::Document {
            name: name.into(),
            data: "YQ==".into(),
        };
        let refused = [
            act(
                Action::QueuePrompt(
                    "t".into(),
                    ox_desk_core::mentions::QueuedPrompt {
                        id: "q".into(),
                        attachments: vec![ox_desk_core::mentions::ImageInput::File(
                            "/host/private".into(),
                        )],
                        ..Default::default()
                    },
                ),
                None,
            ),
            act(
                Action::QueuePrompt(
                    "t".into(),
                    ox_desk_core::mentions::QueuedPrompt {
                        id: "q".into(),
                        text: "x".repeat(128 * 1024 + 1),
                        ..Default::default()
                    },
                ),
                None,
            ),
            act(
                Action::EditQueuedPrompt("t".into(), "q".into(), "x".repeat(128 * 1024 + 1)),
                None,
            ),
            act(
                Action::QueuePrompt(
                    "t".into(),
                    ox_desk_core::mentions::QueuedPrompt {
                        id: "q".into(),
                        contexts: vec![
                            ox_desk_core::mentions::ComposerContext::MessageQuote {
                                role: "user".into(),
                                excerpt: "x".into()
                            };
                            17
                        ],
                        ..Default::default()
                    },
                ),
                None,
            ),
            act(
                Action::SendImages(None, "".into(), vec![document("../notes.pdf")]),
                None,
            ),
            act(
                Action::SendImages(None, "x".repeat(128 * 1024 + 1), vec![image()]),
                None,
            ),
            act(Action::SendImages(None, "hi".into(), vec![]), None),
            act(
                Action::SendImages(
                    None,
                    "hi".into(),
                    vec![ox_desk_core::mentions::ImageInput::File(
                        "/etc/passwd".into(),
                    )],
                ),
                None,
            ),
            act(Action::Mention(None, Some("q".repeat(513))), None),
            act(Action::YoloGrant(String::new(), true), None),
            act(
                Action::SetAccess(
                    "thread".into(),
                    ox_desk_core::runtime::Access::BypassPermissions,
                ),
                None,
            ),
            act(
                Action::SetNextAccess(ox_desk_core::runtime::Access::BypassPermissions),
                None,
            ),
        ];
        for req in &refused {
            assert!(!a.permit(&app, req));
            let (id, message) = a.invalid(&app, req).expect("content refusal is answered");
            assert_eq!(id.as_deref(), Some("request"));
            assert!(!message.is_empty());
            let frame = serde_json::to_value(Server::Error { id, message }).unwrap();
            assert_eq!(frame["type"], "error");
            assert_eq!(frame["id"], "request");
        }

        // Files picked on the device use the same authenticated action as an inline image.
        let mixed = act(
            Action::SendImages(None, "hi".into(), vec![document("Trip.pdf"), image()]),
            None,
        );
        assert!(a.permit(&app, &mixed));
        assert!(a.invalid(&app, &mixed).is_none());
        // Content that passes is not answered as a refusal.
        assert!(a.permit(
            &app,
            &act(Action::SendImages(None, "hi".into(), vec![image()]), None)
        ));
        assert!(
            a.invalid(
                &app,
                &act(Action::SendImages(None, "hi".into(), vec![image()]), None)
            )
            .is_none()
        );

        // Protocol violations still close: an approval on a content refusal is not answered.
        let approved = act(
            Action::SendImages(None, "hi".into(), vec![]),
            Some("yes".into()),
        );
        assert!(!a.permit(&app, &approved));
        assert!(a.invalid(&app, &approved).is_none());
    }

    #[test]
    fn remote_attachments_follow_the_composer_limits() {
        use ox_desk_core::mentions::{ImageInput, MAX_UPLOAD_BYTES, MAX_UPLOAD_FILES};
        let document = |name: &str, data: String| ImageInput::Document {
            name: name.into(),
            data: data.into(),
        };
        let small = |count: usize| {
            (0..count)
                .map(|i| document(&format!("{i}.pdf"), "YQ==".into()))
                .collect::<Vec<_>>()
        };
        assert!(valid_uploads(&small(MAX_UPLOAD_FILES)));
        assert!(!valid_uploads(&small(MAX_UPLOAD_FILES + 1)));
        assert!(!valid_uploads(&[]));

        // A batch at the decoded cap is one message the bridge can carry, and one
        // byte more is refused here instead of being cut off by the frame limit.
        let base64 = |decoded: usize| "A".repeat(decoded.div_ceil(3) * 4);
        let half = MAX_UPLOAD_BYTES / 2;
        let at_cap = vec![
            document("a.pdf", base64(half)),
            document("b.pdf", base64(half)),
        ];
        assert!(valid_uploads(&at_cap));
        let frame = serde_json::to_vec(&Action::SendImages(None, "hi".into(), at_cap.clone()))
            .expect("a full batch serializes");
        assert!(
            frame.len() <= MAX_CLIENT_MESSAGE_BYTES,
            "a batch at the cap is {} bytes, over the {MAX_CLIENT_MESSAGE_BYTES} byte message limit",
            frame.len()
        );
        let mut over = at_cap;
        over.push(document("c.pdf", base64(1)));
        assert!(!valid_uploads(&over));
    }

    #[test]
    fn refused_start_answers_its_request_and_keeps_the_socket() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::set_permissions(
            dir.path(),
            std::os::unix::fs::PermissionsExt::from_mode(0o700),
        )
        .unwrap();
        let app = App {
            jobs: None,
            moves: None,
            state: std::sync::Arc::new(std::sync::Mutex::new(
                crate::state::State::load(dir.path()).unwrap(),
            )),
            host: Default::default(),
            slots: std::sync::Arc::new(tokio::sync::Semaphore::new(1)),
            inventory: Default::default(),
            discovered: Default::default(),
            terminals: Default::default(),
            shells: Default::default(),
            push_relay: None,
        };
        let route = Route::CODEX_SUBSCRIPTION;
        let scope = Scope {
            project: "/approved".into(),
            route: route.clone(),
        };
        let blank_handoff = || Client::Act {
            id: "handoff-1".into(),
            scope: scope.clone(),
            action: Action::StartHandoff(ox_desk_core::handoff::HandoffStart {
                host: None,
                source: "thread".into(),
                runtime: route.runtime,
                model: None,
                mode: Default::default(),
                request: "  \n".into(),
                yolo_confirmed: false,
            }),
            approval: None,
        };

        // Before the device has said hello and subscribed, nothing is answered: close.
        let mut a = Access::default();
        assert!(a.invalid(&app, &blank_handoff()).is_none());

        assert!(a.permit(&app, &Client::Hello { version: VERSION }));
        let hello = Server::Hello {
            version: VERSION,
            projects: vec![scope.project.clone()],
            routes: vec![route.clone()],
            capabilities: vec![],
            host: None,
        };
        a.host(&app, &serde_json::to_vec(&hello).unwrap()).unwrap();
        assert!(a.permit(
            &app,
            &Client::Subscribe {
                scope: Some(scope.clone()),
                after: None,
                terminal: false,
            }
        ));

        // The refused start is a validation failure: it gets the reason keyed by its id.
        let req = blank_handoff();
        assert!(!a.permit(&app, &req));
        let (id, message) = a
            .invalid(&app, &req)
            .expect("validation refusal is answered");
        assert_eq!(id.as_deref(), Some("handoff-1"));
        assert_eq!(message, "Write the request for the new session.");
        let frame = serde_json::to_value(Server::Error { id, message }).unwrap();
        assert_eq!(frame["type"], "error");
        assert_eq!(frame["id"], "handoff-1");

        // A start that carries an approval is a protocol violation: close, do not answer.
        let mut approved = blank_handoff();
        if let Client::Act { approval, .. } = &mut approved {
            *approval = Some("yes".into());
        }
        assert!(!a.permit(&app, &approved));
        assert!(a.invalid(&app, &approved).is_none());
    }

    #[test]
    fn refused_subscribe_answers_with_an_error_and_keeps_the_socket() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::set_permissions(
            dir.path(),
            std::os::unix::fs::PermissionsExt::from_mode(0o700),
        )
        .unwrap();
        let app = App {
            jobs: None,
            moves: None,
            state: std::sync::Arc::new(std::sync::Mutex::new(
                crate::state::State::load(dir.path()).unwrap(),
            )),
            host: Default::default(),
            slots: std::sync::Arc::new(tokio::sync::Semaphore::new(1)),
            inventory: Default::default(),
            discovered: Default::default(),
            terminals: Default::default(),
            shells: Default::default(),
            push_relay: None,
        };
        let route = Route::CODEX_SUBSCRIPTION;
        let scope = Scope {
            project: "/approved".into(),
            route: route.clone(),
        };
        let subscribe = |s: &Scope| Client::Subscribe {
            scope: Some(s.clone()),
            after: None,
            terminal: false,
        };
        let mut unlisted = scope.clone();
        unlisted.project = "/unlisted".into();

        // Before the hello is accepted, a subscribe is a protocol violation: close, do not answer.
        let mut a = Access::default();
        assert!(a.invalid(&app, &subscribe(&scope)).is_none());

        assert!(a.permit(&app, &Client::Hello { version: VERSION }));
        let hello = Server::Hello {
            version: VERSION,
            projects: vec![scope.project.clone()],
            routes: vec![route.clone()],
            capabilities: vec![],
            host: None,
        };
        a.host(&app, &serde_json::to_vec(&hello).unwrap()).unwrap();
        assert!(a.permit(&app, &subscribe(&scope)));
        // A resuming phone's cursor is permitted, and `session` writes the parsed
        // `Client` back out with `write`: re-serializing it keeps the cursor.
        let cursor = serde_json::json!({"epoch": "boot", "seq": 42});
        let resume: Client = serde_json::from_value(serde_json::json!({
            "type": "subscribe", "scope": scope, "after": cursor,
        }))
        .unwrap();
        assert!(a.permit(&app, &resume));
        assert_eq!(serde_json::to_value(&resume).unwrap()["after"], cursor);

        // A scope outside the hello is refused with a reason that carries no request id.
        let req = subscribe(&unlisted);
        assert!(!a.permit(&app, &req));
        let (id, message) = a
            .invalid(&app, &req)
            .expect("refused subscribe is answered");
        assert_eq!(id, None);
        assert!(message.contains("not available on this host"));
        let frame = serde_json::to_value(Server::Error { id, message }).unwrap();
        assert_eq!(frame["type"], "error");
        assert!(frame.get("id").is_none_or(|v| v.is_null()));

        // A discovered scope stays subscribable even when the hello does not list it.
        app.discovered.lock().unwrap().insert(unlisted.clone());
        assert!(a.permit(&app, &req));
    }

    #[test]
    fn end_session_follows_stop_and_process_listing_is_read_only() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::set_permissions(
            dir.path(),
            std::os::unix::fs::PermissionsExt::from_mode(0o700),
        )
        .unwrap();
        let app = App {
            jobs: None,
            moves: None,
            state: std::sync::Arc::new(std::sync::Mutex::new(
                crate::state::State::load(dir.path()).unwrap(),
            )),
            host: Default::default(),
            slots: std::sync::Arc::new(tokio::sync::Semaphore::new(1)),
            inventory: Default::default(),
            discovered: Default::default(),
            terminals: Default::default(),
            shells: Default::default(),
            push_relay: None,
        };
        let route = Route::CODEX_SUBSCRIPTION;
        let scope = Scope {
            project: "/approved".into(),
            route: route.clone(),
        };
        let mut other = scope.clone();
        other.project = "/other".into();
        let list = || Client::ListProcesses {
            id: "processes".into(),
        };
        let act = |s: Scope, action, approval| Client::Act {
            id: "request".into(),
            scope: s,
            action,
            approval,
        };

        // Nothing is allowed before the host's hello.
        let mut a = Access::default();
        assert!(!a.permit(&app, &list()));
        let fleet = || Client::FleetSummary { id: "fleet".into() };
        assert!(!a.permit(&app, &fleet()));
        assert!(a.permit(&app, &Client::Hello { version: VERSION }));
        assert!(!a.permit(&app, &list()));
        let hello = Server::Hello {
            version: VERSION,
            projects: vec![scope.project.clone()],
            routes: vec![route],
            capabilities: vec!["end".into(), "processes".into()],
            host: None,
        };
        a.host(&app, &serde_json::to_vec(&hello).unwrap()).unwrap();

        // The process listing needs no subscription, and an empty id is refused.
        assert!(a.permit(&app, &list()));
        assert!(!a.permit(&app, &Client::ListProcesses { id: String::new() }));
        // So does the fleet card's summary, any number of times on one socket.
        assert!(a.permit(&app, &fleet()));
        assert!(a.permit(&app, &fleet()));
        assert!(!a.permit(&app, &Client::FleetSummary { id: String::new() }));
        assert!(!a.permit(
            &app,
            &Client::MessageSession {
                id: "message".into(),
                thread: "thread".into(),
                text: "hello".into(),
            }
        ));

        // Ending needs the subscribed scope and no approval, as Stop does.
        assert!(!a.permit(
            &app,
            &act(scope.clone(), Action::EndSession("thread".into()), None)
        ));
        assert!(a.permit(
            &app,
            &Client::Subscribe {
                scope: Some(scope.clone()),
                after: None,
                terminal: false,
            }
        ));
        assert!(!a.permit(&app, &act(other, Action::EndSession("thread".into()), None)));
        assert!(!a.permit(
            &app,
            &act(
                scope.clone(),
                Action::EndSession("thread".into()),
                Some("yes".into())
            )
        ));
        assert!(a.permit(
            &app,
            &act(scope.clone(), Action::EndSession("thread".into()), None)
        ));
        assert!(a.permit(
            &app,
            &act(
                scope.clone(),
                Action::ForceEndSession("thread".into()),
                None
            )
        ));
        assert!(a.permit(&app, &list()));
    }

    fn cold_app() -> (tempfile::TempDir, App) {
        let dir = tempfile::tempdir().unwrap();
        std::fs::set_permissions(
            dir.path(),
            std::os::unix::fs::PermissionsExt::from_mode(0o700),
        )
        .unwrap();
        let app = App {
            jobs: None,
            moves: None,
            state: std::sync::Arc::new(std::sync::Mutex::new(
                crate::state::State::load(dir.path()).unwrap(),
            )),
            host: Default::default(),
            slots: std::sync::Arc::new(tokio::sync::Semaphore::new(1)),
            inventory: Default::default(),
            discovered: Default::default(),
            terminals: Default::default(),
            shells: Default::default(),
            push_relay: None,
        };
        (dir, app)
    }

    #[test]
    fn a_cold_hello_without_routes_still_accepts_any_catalog_alias_for_a_new_scope() {
        let (_dir, app) = cold_app();
        let mut a = Access::default();
        assert!(a.permit(&app, &Client::Hello { version: VERSION }));
        let hello = Server::Hello {
            version: VERSION,
            projects: vec!["/approved".into()],
            routes: vec![],
            capabilities: vec![],
            host: None,
        };
        a.host(&app, &serde_json::to_vec(&hello).unwrap()).unwrap();
        let subscribe = |project: &str, route: Route| Client::Subscribe {
            scope: Some(Scope {
                project: project.into(),
                route,
            }),
            after: None,
            terminal: false,
        };
        // Discovery finished after the Hello: an unstarred alias opens on both runtimes.
        for runtime in [Runtime::Codex, Runtime::Claude] {
            assert!(a.permit(
                &app,
                &subscribe("/approved", runtime.route(Some("fixture/unstarred".into())))
            ));
        }
        // A subscription route nobody listed, and a project nobody approved, stay refused.
        assert!(!a.permit(&app, &subscribe("/approved", Route::CODEX_SUBSCRIPTION)));
        assert!(!a.permit(
            &app,
            &subscribe(
                "/other",
                Runtime::Claude.route(Some("fixture/unstarred".into()))
            )
        ));
    }

    #[test]
    fn workspace_file_reads_require_a_known_project_and_bounded_path() {
        let (_dir, app) = cold_app();
        let mut a = Access::default();
        assert!(a.permit(&app, &Client::Hello { version: VERSION }));
        let hello = Server::Hello {
            version: VERSION,
            projects: vec!["/approved".into()],
            routes: vec![],
            capabilities: vec![ox_desk_core::host_protocol::WORKSPACE_FILES.into()],
            host: None,
        };
        a.host(&app, &serde_json::to_vec(&hello).unwrap()).unwrap();

        let ok = Client::ReadWorkspaceFile {
            id: "f1".into(),
            project: "/approved".into(),
            path: "/approved/docs/routines.md".into(),
            literal_path: Some("/approved/docs/routines.md:42".into()),
            include_png: false,
        };
        assert!(a.invalid(&app, &ok).is_none());
        assert!(a.permit(&app, &ok));

        let bad_literal = Client::ReadWorkspaceFile {
            id: "f1b".into(),
            project: "/approved".into(),
            path: "/approved/docs/routines.md".into(),
            literal_path: Some("".into()),
            include_png: false,
        };
        assert!(a.invalid(&app, &bad_literal).is_some());
        assert!(!a.permit(&app, &bad_literal));

        let unknown_project = Client::ReadWorkspaceFile {
            id: "f2".into(),
            project: "/elsewhere".into(),
            path: "/elsewhere/secret.txt".into(),
            literal_path: None,
            include_png: false,
        };
        assert!(a.invalid(&app, &unknown_project).is_some());
        assert!(!a.permit(&app, &unknown_project));

        let empty_path = Client::ReadWorkspaceFile {
            id: "f3".into(),
            project: "/approved".into(),
            path: "".into(),
            literal_path: None,
            include_png: false,
        };
        assert!(a.invalid(&app, &empty_path).is_some());
        assert!(!a.permit(&app, &empty_path));
    }

    #[test]
    fn opencode_question_answers_are_permitted_for_phone_and_desktop() {
        use ox_desk_core::{actions::Action, runtime::RequestId};

        let (_dir, app) = cold_app();
        let scope = Scope {
            project: "/approved".into(),
            route: Runtime::OpenCode.route(Some("demo/model".into())),
        };
        for class in [
            crate::admin::DeviceClass::Phone,
            crate::admin::DeviceClass::Desktop,
        ] {
            let mut a = Access {
                class,
                ..Access::default()
            };
            assert!(a.permit(&app, &Client::Hello { version: VERSION }));
            let hello = Server::Hello {
                version: VERSION,
                projects: vec!["/approved".into()],
                routes: vec![scope.route.clone()],
                capabilities: vec![],
                host: None,
            };
            a.host(&app, &serde_json::to_vec(&hello).unwrap()).unwrap();
            assert!(a.permit(
                &app,
                &Client::Subscribe {
                    scope: Some(scope.clone()),
                    after: None,
                    terminal: false,
                }
            ));
            let answer = Client::Act {
                id: "oc-q-1".into(),
                scope: scope.clone(),
                action: Action::AnswerOpenCodeQuestions(
                    RequestId::Text("req-1".into()),
                    vec![vec!["Option A".into()]],
                ),
                approval: Some("approval-token".into()),
            };
            assert!(a.permit(&app, &answer), "allowed for {class:?}");
            // Still requires a non-empty approval token.
            let missing_token = Client::Act {
                id: "oc-q-2".into(),
                scope: scope.clone(),
                action: Action::AnswerOpenCodeQuestions(
                    RequestId::Text("req-1".into()),
                    vec![vec!["Option A".into()]],
                ),
                approval: None,
            };
            assert!(
                !a.permit(&app, &missing_token),
                "refused without token for {class:?}"
            );
        }
    }

    #[test]
    fn handoff_history_frames_are_permitted_for_phone_and_desktop_only() {
        let (_dir, app) = cold_app();
        let scope = Scope {
            project: "/approved".into(),
            route: Runtime::Codex.route(None),
        };
        for (class, expected) in [
            (crate::admin::DeviceClass::Desktop, true),
            (crate::admin::DeviceClass::Phone, true),
            (crate::admin::DeviceClass::Host, false),
        ] {
            let mut a = Access {
                class,
                ..Access::default()
            };
            assert!(a.permit(&app, &Client::Hello { version: VERSION }));
            let hello = Server::Hello {
                version: VERSION,
                projects: vec!["/approved".into()],
                routes: vec![scope.route.clone()],
                capabilities: vec![],
                host: None,
            };
            a.host(&app, &serde_json::to_vec(&hello).unwrap()).unwrap();
            let watch = Client::WatchHandoffReads {
                proof: "a".repeat(64),
            };
            let finish = Client::FinishHandoffRead {
                token: "tok".into(),
                result: Ok(serde_json::json!({})),
            };
            let read = Client::ReadHandoffPage {
                id: "history".into(),
                broker: Some("a".repeat(64)),
                source_host: "host-a".into(),
                target_host: "host-b".into(),
                scope: scope.clone(),
                transfer: "01900000-0000-7000-8000-000000000001".into(),
                page: ox_desk_core::host_protocol::HandoffPage::default(),
            };
            assert_eq!(a.permit(&app, &watch), expected, "watch for {class:?}");
            assert_eq!(a.permit(&app, &finish), expected, "finish for {class:?}");
            assert_eq!(a.permit(&app, &read), expected, "read for {class:?}");
        }
    }

    #[test]
    fn discovery_tolerates_unknown_frames_and_clears_on_error() {
        let (_dir, app) = cold_app();
        let mut a = Access {
            class: crate::admin::DeviceClass::Phone,
            ..Access::default()
        };
        assert!(a.permit(&app, &Client::Hello { version: VERSION }));
        let hello = Server::Hello {
            version: VERSION,
            projects: vec!["/approved".into()],
            routes: vec![Runtime::Codex.route(None)],
            capabilities: vec![],
            host: None,
        };
        a.host(&app, &serde_json::to_vec(&hello).unwrap()).unwrap();
        let discover = Client::Discover {
            id: "disc-1".into(),
            projects: None,
        };
        assert!(a.permit(&app, &discover));
        // Unrecognized future Server variant must not abort the bridge.
        a.host(
            &app,
            br#"{"type":"future_notice","id":"disc-1","extra":42}"#,
        )
        .unwrap();
        // Matching error clears in-flight discovery so a subsequent Discover is permitted.
        let err = Server::Error {
            id: Some("disc-1".into()),
            message: "discovery failed".into(),
        };
        a.host(&app, &serde_json::to_vec(&err).unwrap()).unwrap();
        assert!(a.permit(
            &app,
            &Client::Discover {
                id: "disc-2".into(),
                projects: None,
            },
        ));
    }

    #[test]
    fn read_git_diff_requires_host_capability_and_returns_correlated_error_when_absent() {
        let (_dir, app) = cold_app();
        let scope = Scope {
            project: "/approved".into(),
            route: Runtime::Codex.route(None),
        };
        let req = Client::Act {
            id: "diff-req-1".into(),
            scope: scope.clone(),
            action: Action::ReadGitDiff(
                Some("thread-1".into()),
                ox_desk_core::host_protocol::GitDiffScope::Uncommitted,
            ),
            approval: None,
        };

        let mut legacy = Access {
            class: crate::admin::DeviceClass::Phone,
            ..Access::default()
        };
        assert!(legacy.permit(&app, &Client::Hello { version: VERSION }));
        let legacy_hello = Server::Hello {
            version: VERSION,
            projects: vec!["/approved".into()],
            routes: vec![scope.route.clone()],
            capabilities: vec![],
            host: None,
        };
        legacy
            .host(&app, &serde_json::to_vec(&legacy_hello).unwrap())
            .unwrap();
        assert!(legacy.permit(
            &app,
            &Client::Subscribe {
                scope: Some(scope.clone()),
                terminal: false,
                after: None,
            },
        ));
        assert!(!legacy.permit(&app, &req));
        let (err_id, msg) = legacy
            .invalid(&app, &req)
            .expect("missing git_diff_scopes must answer with correlated Server::Error");
        assert_eq!(err_id.as_deref(), Some("diff-req-1"));
        assert!(msg.contains("Git diff scopes"), "{msg}");

        let mut capable = Access {
            class: crate::admin::DeviceClass::Phone,
            ..Access::default()
        };
        assert!(capable.permit(&app, &Client::Hello { version: VERSION }));
        let capable_hello = Server::Hello {
            version: VERSION,
            projects: vec!["/approved".into()],
            routes: vec![scope.route.clone()],
            capabilities: vec![
                ox_desk_core::host_protocol::GIT_DIFF_SCOPES_CAPABILITY.into(),
                ox_desk_core::host_protocol::REVIEW_GUIDE_CAPABILITY.into(),
                ox_desk_core::host_protocol::SIDE_CHAT_CAPABILITY.into(),
                ox_desk_core::host_protocol::FLEET_CAPABILITY.into(),
                ox_desk_core::host_protocol::EVIDENCE_BOARD_CAPABILITY.into(),
            ],
            host: None,
        };
        capable
            .host(&app, &serde_json::to_vec(&capable_hello).unwrap())
            .unwrap();
        assert!(capable.permit(
            &app,
            &Client::Subscribe {
                scope: Some(scope),
                terminal: false,
                after: None,
            },
        ));
        assert!(capable.permit(&app, &req));
        for action in [
            Action::CancelReviewGuide("lead".into()),
            Action::CloseSideChat("lead".into()),
            Action::Fleet(
                "lead".into(),
                Box::new(ox_desk_core::fleet::FleetAction::List),
            ),
            Action::Evidence("lead".into()),
        ] {
            let Client::Act { scope, .. } = &req else {
                unreachable!()
            };
            let request = Client::Act {
                id: "review".into(),
                scope: scope.clone(),
                action,
                approval: None,
            };
            assert!(!legacy.permit(&app, &request));
            assert_eq!(
                legacy.invalid(&app, &request).unwrap().0.as_deref(),
                Some("review")
            );
            assert!(capable.permit(&app, &request));
        }
    }

    #[test]
    fn planner_portable_task_and_memory_freshness_enforce_capabilities_and_bounds() {
        let (_dir, app) = cold_app();
        let scope = Scope {
            project: "/approved".into(),
            route: Runtime::Codex.route(None),
        };
        let mut legacy = Access {
            class: crate::admin::DeviceClass::Phone,
            ..Access::default()
        };
        assert!(legacy.permit(&app, &Client::Hello { version: VERSION }));
        legacy
            .host(
                &app,
                &serde_json::to_vec(&Server::Hello {
                    version: VERSION,
                    projects: vec!["/approved".into()],
                    routes: vec![scope.route.clone()],
                    capabilities: vec![],
                    host: None,
                })
                .unwrap(),
            )
            .unwrap();
        assert!(legacy.permit(
            &app,
            &Client::Subscribe {
                scope: Some(scope.clone()),
                terminal: false,
                after: None,
            },
        ));

        let mut capable = Access {
            class: crate::admin::DeviceClass::Phone,
            ..Access::default()
        };
        assert!(capable.permit(&app, &Client::Hello { version: VERSION }));
        capable
            .host(
                &app,
                &serde_json::to_vec(&Server::Hello {
                    version: VERSION,
                    projects: vec!["/approved".into()],
                    routes: vec![scope.route.clone()],
                    capabilities: vec![
                        ox_desk_core::host_protocol::EXECUTION_PLANNER_CAPABILITY.into(),
                        ox_desk_core::host_protocol::MEMORY_FRESHNESS_CAPABILITY.into(),
                        ox_desk_core::host_protocol::PORTABLE_TASK_CAPABILITY.into(),
                    ],
                    host: None,
                })
                .unwrap(),
            )
            .unwrap();
        assert!(capable.permit(
            &app,
            &Client::Subscribe {
                scope: Some(scope.clone()),
                terminal: false,
                after: None,
            },
        ));

        for action in [
            Action::BuildExecutionPlan(ox_desk_core::planner::ExecutionPlanRequest {
                thread: Some("t1".into()),
                draft_hint: Some("run fast api".into()),
            }),
            Action::PreflightPortableTask(Box::new(
                ox_desk_core::portable_task::PortablePreflightRequest {
                    thread: "t1".into(),
                    destination_host: Some("peer-1".into()),
                    target_route: None,
                    context_chips: vec!["src/lib.rs".into()],
                    include_export_bundle: false,
                },
            )),
            Action::ManageMemoryLifecycle(
                Some("t1".into()),
                ox_desk_core::portable_task::MemoryLifecycleAction::Reverify { id: "mem-1".into() },
            ),
        ] {
            let req = Client::Act {
                id: "w4-req".into(),
                scope: scope.clone(),
                action,
                approval: None,
            };
            assert!(!legacy.permit(&app, &req));
            assert_eq!(
                legacy.invalid(&app, &req).unwrap().0.as_deref(),
                Some("w4-req")
            );
            assert!(capable.permit(&app, &req));
        }

        // Oversized draft_hint or invalid thread must be rejected with correlated error.
        let bad_plan = Client::Act {
            id: "bad-plan".into(),
            scope,
            action: Action::BuildExecutionPlan(ox_desk_core::planner::ExecutionPlanRequest {
                thread: None,
                draft_hint: Some("x".repeat(4096)),
            }),
            approval: None,
        };
        assert!(!capable.permit(&app, &bad_plan));
        assert_eq!(
            capable.invalid(&app, &bad_plan).unwrap().0.as_deref(),
            Some("bad-plan")
        );
    }

    #[tokio::test]
    async fn bridge_write_encodes_submit_secret_frames_with_newline_and_round_trips() {
        let scope = Scope {
            project: "/approved".into(),
            route: Route::CODEX_SUBSCRIPTION,
        };
        let frame = Client::SubmitSecret {
            id: "sec-1".into(),
            scope,
            request: ox_desk_core::runtime::RequestId::Text("ask-1".into()),
            approval: "tok-1".into(),
            secret: ox_desk_core::asks::SecretString::new("super-secret-token"),
        };
        let mut wire = ox_desk_core::asks::ZeroizingBytes::default();
        write(&mut wire.0, &frame).await.unwrap();
        assert_eq!(wire.last(), Some(&b'\n'));
        let decoded: Client = serde_json::from_slice(&wire[..wire.len() - 1]).unwrap();
        match decoded {
            Client::SubmitSecret { id, secret, .. } => {
                assert_eq!(id, "sec-1");
                assert_eq!(secret.as_str(), "super-secret-token");
            }
            other => panic!("unexpected frame: {other:?}"),
        }
        wire.clear_and_zeroize();
    }
}
