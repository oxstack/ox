//! The desktop owns only this subscription. Dropping it closes its socket and
//! leaves the daemon, native runtimes and outstanding requests alive.
pub(super) use ox_desk_core::host_protocol::{read_frame, write_frame};
use ox_desk_core::{
    actions::Action,
    host_protocol::{
        ApprovalRef, Client, ProcessView, Scope, ScopeState, Server, SessionView, VERSION,
    },
    links::LinkEvent,
    read_link::{self, ReadLink},
    runtime::Runtime,
    store::{Route, Store, ThreadRow, replica},
};
use ox_host_service::{Paths, connect_or_start, connect_running};
#[cfg(test)]
use std::io::BufRead as _;
use std::{
    collections::HashSet,
    io::{self, BufReader, Write},
    net::Shutdown,
    os::unix::net::UnixStream,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, mpsc},
    thread,
    time::Duration,
};
#[derive(Clone, Default)]
pub(crate) enum HostLink {
    #[default]
    Local,
    Remote(super::hosts::SavedHost),
}

pub(crate) enum WorktreeCreateOutcome {
    Created(PathBuf),
    ApprovalRequired(Vec<ox_desk_core::host_protocol::HookApprovalPrompt>),
}

pub(crate) enum WorktreeRemoveOutcome {
    Removed,
    ApprovalRequired(Vec<ox_desk_core::host_protocol::HookApprovalPrompt>),
}
type StreamHello = (BufReader<UnixStream>, UnixStream, Vec<String>, u32);

/// Handshake metadata retained alongside a pooled remote `ReadLink`.
#[derive(Clone)]
struct RemoteHello {
    caps: Vec<String>,
    projects: Vec<PathBuf>,
}

/// Long-lived multiplexed read links for paired remote hosts, keyed by the
/// host's local pairing id so one-shot remote reads reuse one authenticated
/// WebSocket + `Hello` instead of opening a fresh tunnel every time.
static REMOTE_READ_LINKS: read_link::Pool<RemoteHello> = read_link::Pool::new();

fn remote_request_id(prefix: &str) -> io::Result<String> {
    Ok(format!(
        "{prefix}-{:016x}",
        getrandom::u64().map_err(io::Error::other)?
    ))
}

fn open_remote_read_link(host: &super::hosts::SavedHost) -> io::Result<ReadLink<RemoteHello>> {
    let ((input, socket, caps, _), _, projects, _) =
        handshake_stream_full(host.connect()?, Some(&host.id))?;
    ReadLink::start(socket, input, RemoteHello { caps, projects })
}

fn remote_read<T>(
    host: &super::hosts::SavedHost,
    retry: bool,
    run: impl Fn(&ReadLink<RemoteHello>) -> io::Result<T>,
) -> io::Result<T> {
    REMOTE_READ_LINKS.with(
        host.pairing_id(),
        retry,
        || open_remote_read_link(host),
        run,
    )
}

/// Like [`remote_read`], ensuring `project` was listed in the link's `Hello`.
/// A newly created project or worktree not in the pooled `Hello` runs on a
/// fresh link and retires the older pooled link for future reads.
///
/// Pass `retry = false` for non-idempotent side-effectful commands (such as
/// `Client::RunProjectAction`) so a connection lost after the request was sent
/// never re-executes the command on a second connection.
fn remote_read_project<T>(
    host: &super::hosts::SavedHost,
    project: &Path,
    run: impl Fn(&ReadLink<RemoteHello>) -> io::Result<T>,
) -> io::Result<T> {
    remote_project_request(host, project, true, run)
}

fn remote_project_request<T>(
    host: &super::hosts::SavedHost,
    project: &Path,
    retry: bool,
    run: impl Fn(&ReadLink<RemoteHello>) -> io::Result<T>,
) -> io::Result<T> {
    run_remote_project_on_pool(
        &REMOTE_READ_LINKS,
        host.pairing_id(),
        project,
        retry,
        || open_remote_read_link(host),
        run,
    )
}

fn run_remote_project_on_pool<T>(
    pool: &read_link::Pool<RemoteHello>,
    pairing_id: &str,
    project: &Path,
    retry: bool,
    open: impl Fn() -> io::Result<ReadLink<RemoteHello>>,
    run: impl Fn(&ReadLink<RemoteHello>) -> io::Result<T>,
) -> io::Result<T> {
    if let Some(result) = pool.with(pairing_id, retry, &open, |link| {
        if link.hello.projects.iter().any(|known| known == project) {
            run(link).map(Some)
        } else {
            Ok(None)
        }
    })? {
        return Ok(result);
    }
    let once = open()?;
    let now_listed = once.hello.projects.iter().any(|known| known == project);
    let result = run(&once);
    once.close();
    if now_listed {
        pool.retire_if(pairing_id, |hello| {
            !hello.projects.iter().any(|known| known == project)
        });
    }
    result
}

fn map_uncertain_project_action_error(action: &str, err: io::Error) -> io::Error {
    if err.kind() != io::ErrorKind::NotConnected && is_interrupted_worktree_transport(&err) {
        io::Error::new(
            err.kind(),
            format!(
                "Connection interrupted while running project action '{action}' — its outcome on the host is uncertain. Check the project state before running it again."
            ),
        )
    } else {
        err
    }
}

#[allow(clippy::too_many_arguments)]
fn run_remote_project_action_on_pool(
    pool: &read_link::Pool<RemoteHello>,
    pairing_id: &str,
    open: impl Fn() -> io::Result<ReadLink<RemoteHello>>,
    project: PathBuf,
    checkout: Option<PathBuf>,
    action: String,
    automatic: bool,
    approved_sha256: Option<String>,
    timeout: Duration,
) -> io::Result<ox_desk_core::host_protocol::ProjectActionOutcome> {
    let action_label = action.clone();
    run_remote_project_on_pool(pool, pairing_id, &project, false, open, |link| {
        if !link
            .hello
            .caps
            .iter()
            .any(|c| c == ox_desk_core::host_protocol::PROJECT_ACTIONS_CAPABILITY)
        {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "Update OX on this host to run repository actions.",
            ));
        }
        let id = remote_request_id("desktop-project-action")?;
        let frame = Client::RunProjectAction {
            id: id.clone(),
            project: project.clone(),
            checkout: checkout.clone(),
            action: action.clone(),
            automatic,
            approved_sha256: approved_sha256.clone(),
        };
        link.request_with_timeout(&frame, &id, timeout, |frame| match frame {
            Server::ProjectActionResult { outcome, .. } => Some(Ok(outcome)),
            Server::Error { message, .. } => Some(Err(io::Error::other(message))),
            _ => None,
        })
    })
    .map_err(|err| map_uncertain_project_action_error(&action_label, err))
}

fn scope_reachable_from_hello(projects: &[PathBuf], routes: &[Route], scope: &Scope) -> bool {
    projects.iter().any(|known| known == &scope.project)
        && (routes.iter().any(|known| known == &scope.route) || scope.route.is_api())
}

impl HostLink {
    pub fn remote(&self) -> Option<&super::hosts::SavedHost> {
        match self {
            Self::Local => None,
            Self::Remote(host) => Some(host),
        }
    }
    /// Whether the host can run OpenCode and Oxa for this project.
    pub(crate) fn api_runtimes(&self, project: &Path) -> io::Result<(bool, bool)> {
        if self.remote().is_some() {
            let routes = self.check_project(project)?.routes;
            return Ok((
                routes
                    .iter()
                    .any(|route| route.runtime == Runtime::OpenCode),
                routes.iter().any(|route| route.runtime == Runtime::Oxa),
            ));
        }
        // This same-user request reads only the installed executables. The picker
        // already has the settings and discovered models for the local provider.
        let Some(mut socket) = connect_running(&Paths::discover()?)? else {
            return Ok((false, false));
        };
        socket.set_read_timeout(Some(Duration::from_secs(5)))?;
        socket.set_write_timeout(Some(Duration::from_secs(5)))?;
        write_frame(
            &mut socket,
            &Client::LocalOpenCodeAvailable {
                project: project.to_owned(),
            },
        )?;
        match read_frame(&mut BufReader::new(socket))? {
            Server::LocalOpenCodeAvailable { available, oxa } => Ok((available, oxa)),
            Server::Error { message, .. } => Err(io::Error::other(message)),
            _ => Err(io::Error::other("Could not check the local API runtimes")),
        }
    }
    pub fn open_shell(&self, project: PathBuf, cx: &mut gpui::App) -> Result<(), String> {
        match self {
            Self::Remote(host) => crate::terminal::open_remote(
                host.clone(),
                ox_host_web::terminal_protocol::OpenTerminal::Shell { project },
                cx,
            ),
            Self::Local => crate::terminal::open_host_shell(project, cx),
        }
    }
    pub fn settings(&self) -> Result<crate::settings::Settings, String> {
        self.remote()
            .map_or_else(crate::settings::load, |h| h.snapshot())
    }
    pub fn models(&self) -> Result<Vec<String>, String> {
        self.remote()
            .map_or_else(crate::settings::discover_models, |h| h.models())
    }
    pub fn request<T: serde::de::DeserializeOwned>(
        &self,
        request: crate::settings::protocol::Request,
    ) -> Result<T, String> {
        match self.remote() {
            Some(host) => serde_json::from_value(
                host.settings(serde_json::to_value(request).map_err(|e| e.to_string())?)
                    .map_err(|e| e.to_string())?,
            )
            .map_err(|e| e.to_string()),
            None => crate::settings::request(request),
        }
    }
    pub fn apply(
        &self,
        request: &crate::settings::protocol::Request,
    ) -> Result<Result<crate::settings::Settings, String>, String> {
        use crate::settings::model::Outcome;
        let Some(host) = self.remote() else {
            return crate::settings::apply(request);
        };
        let reply = host
            .settings(serde_json::to_value(request).map_err(|e| e.to_string())?)
            .map_err(|e| e.to_string())?;
        match serde_json::from_value(reply).map_err(|e| e.to_string())? {
            Outcome::Applied => self.settings().map(Ok),
            Outcome::ChangedOnDisk { revision } => Ok(Err(revision)),
        }
    }
    pub fn state_file(&self, file: &str) -> String {
        match self.remote() {
            Some(host) => format!("{}-{file}", host.id),
            None => file.to_owned(),
        }
    }
    pub(crate) fn worker_hosts(&self, project: PathBuf) -> io::Result<Option<serde_json::Value>> {
        if let Self::Remote(host) = self {
            return remote_read_project(host, &project, |link| {
                if !link.hello.caps.iter().any(|c| c == "worker_placement") {
                    return Ok(None);
                }
                let id = remote_request_id("desktop-worker-hosts")?;
                let frame = Client::WorkerHosts {
                    id: id.clone(),
                    project: project.clone(),
                };
                link.request_with_timeout(&frame, &id, Duration::from_secs(20), |frame| match frame
                {
                    Server::WorkerReply {
                        result: Some(value),
                        ..
                    } => Some(Ok(Some(value))),
                    Server::WorkerReply {
                        error: Some(error), ..
                    }
                    | Server::Error { message: error, .. } => Some(Err(io::Error::other(error))),
                    _ => None,
                })
            });
        }
        let (mut input, mut socket, caps, _) = self.handshake()?;
        if !caps.iter().any(|c| c == "worker_placement") {
            return Ok(None);
        }
        socket.set_read_timeout(Some(Duration::from_secs(20)))?;
        write_frame(
            &mut socket,
            &Client::WorkerHosts {
                id: "sheet".into(),
                project,
            },
        )?;
        match read_frame(&mut input)? {
            Server::WorkerReply {
                result: Some(value),
                ..
            } => Ok(Some(value)),
            Server::WorkerReply {
                error: Some(error), ..
            }
            | Server::Error { message: error, .. } => Err(io::Error::other(error)),
            _ => Err(io::Error::other(
                "Could not read this project's worker hosts.",
            )),
        }
    }
    /// Read or edit this machine's file-preview policy through its settings service.
    pub(crate) fn workspace_preview_setting(
        &self,
        enabled: Option<bool>,
    ) -> io::Result<ox_desk_core::settings_protocol::workspace_preview::Status> {
        use ox_desk_core::settings_protocol::{Request, workspace_preview};
        let reply = if let Some(host) = self.remote() {
            host.settings(workspace_preview::request(enabled))
                .map_err(|err| {
                    if matches!(
                        err.kind(),
                        io::ErrorKind::Unsupported | io::ErrorKind::InvalidInput
                    ) {
                        io::Error::other(
                            "Update OX on this host to change its file preview setting here.",
                        )
                    } else {
                        err
                    }
                })?
        } else {
            crate::settings::request(Request::WorkspacePreview { enabled })
                .map_err(io::Error::other)?
        };
        workspace_preview::parse_reply(reply)
    }
    /// Read or edit this machine's repository worktree-hooks policy through its settings service.
    pub(crate) fn worktree_hooks_setting(
        &self,
        enabled: Option<bool>,
    ) -> io::Result<ox_desk_core::settings_protocol::worktree_hooks::Status> {
        use ox_desk_core::settings_protocol::{Request, worktree_hooks};
        let reply = if let Some(host) = self.remote() {
            host.settings(worktree_hooks::request(enabled))
                .map_err(|err| {
                    if matches!(
                        err.kind(),
                        io::ErrorKind::Unsupported | io::ErrorKind::InvalidInput
                    ) {
                        io::Error::other(
                            "Update OX on this host to change its worktree hook policy here.",
                        )
                    } else {
                        err
                    }
                })?
        } else {
            crate::settings::request(Request::WorktreeHooks { enabled })
                .map_err(io::Error::other)?
        };
        worktree_hooks::parse_reply(reply)
    }
    pub(crate) fn read_workspace_file(
        &self,
        project: PathBuf,
        path: PathBuf,
        literal_path: Option<PathBuf>,
    ) -> io::Result<ox_desk_core::host_protocol::WorkspaceFile> {
        if let Self::Remote(host) = self {
            use ox_desk_core::host_protocol::{
                WORKSPACE_FILE_LITERALS, WORKSPACE_FILE_PNG, WORKSPACE_FILES,
            };
            return remote_read_project(host, &project, |link| {
                let supports = |name| link.hello.caps.iter().any(|cap| cap == name);
                if !supports(WORKSPACE_FILES) {
                    return Err(io::Error::new(
                        io::ErrorKind::Unsupported,
                        "This host does not support workspace file previews yet. Update OX on the host, or copy the path.",
                    ));
                }
                let id = remote_request_id("desktop-file")?;
                let frame = Client::ReadWorkspaceFile {
                    id: id.clone(),
                    project: project.clone(),
                    path: path.clone(),
                    literal_path: literal_path
                        .clone()
                        .filter(|_| supports(WORKSPACE_FILE_LITERALS)),
                    include_png: supports(WORKSPACE_FILE_PNG),
                };
                link.request_with_timeout(&frame, &id, Duration::from_secs(10), |frame| match frame
                {
                    Server::WorkspaceFile { file, .. } => Some(Ok(file)),
                    Server::Error { message, .. } => Some(Err(io::Error::other(message))),
                    _ => None,
                })
            });
        }
        let (mut input, mut socket, caps, _) = self.handshake()?;
        socket.set_read_timeout(Some(Duration::from_secs(10)))?;
        ox_desk_core::host_protocol::read_workspace_file(
            &mut input,
            &mut socket,
            &caps,
            "file-preview",
            project,
            path,
            literal_path,
        )
    }
    pub(crate) fn handoff(
        &self,
        source: Scope,
        start: ox_desk_core::handoff::HandoffStart,
        to: &crate::app::fleet::HandoffDestination,
        on_approval: impl FnMut(),
    ) -> io::Result<(Scope, String)> {
        let target = Scope {
            project: to.project.clone(),
            route: start.route(),
        };
        let key = serde_json::to_string(&(
            self.remote().map(|h| (&h.id, h.pairing_id())),
            to.link.remote().map(|h| h.pairing_id()),
            &source,
            &start,
            &to.id,
            &target,
        ))?;
        let pending = PendingTransfer::reserve(&key)?;
        let mut target_connection = to.link.handoff_connection()?;
        let target_info = handoff_call(
            &mut target_connection,
            Client::InspectHandoffTarget {
                id: pending.id.clone(),
                scope: target.clone(),
            },
            &pending.id,
            || {},
        )?;
        if target_info["host"].as_str() != Some(to.id.as_str())
            || target_info["repository"].as_str() != Some(to.repository.as_str())
        {
            return Err(io::Error::other(
                "The selected host or checkout changed. Choose the destination again.",
            ));
        }
        if let Some(session) = target_info["recovered"].as_str() {
            pending.finish()?;
            return Ok((target, session.to_owned()));
        }
        let mut source_connection = self.handoff_connection()?;
        let request = Client::PrepareRemoteHandoff {
            id: pending.id.clone(),
            scope: source,
            start,
            target_host: to.id.clone(),
            window: target_info["window"].as_u64(),
        };
        let mut packet: ox_desk_core::handoff::HandoffTransfer = serde_json::from_value(
            handoff_call(&mut source_connection, request, &pending.id, || {})?,
        )?;
        if packet.id != pending.id
            || packet.target_host != to.id
            || packet.start.route() != target.route
            || packet.repository != to.repository
        {
            return Err(io::Error::other(
                "The source or destination checkout changed. Choose the destination again.",
            ));
        }
        if !ox_desk_core::host_protocol::project_handoff_transfer(target_connection.3, &mut packet)
        {
            return Err(io::Error::other(
                "Update the destination host to use Antigravity handoffs.",
            ));
        }
        packet.source.history_broker = Some(history::binding(&to.link)?);
        let receipt = history::record(self, &to.link, &packet)?;
        let request = Client::ReceiveRemoteHandoff {
            id: "receive-handoff".into(),
            scope: target.clone(),
            packet: Box::new(packet),
        };
        let result = handoff_call(
            &mut target_connection,
            request,
            "receive-handoff",
            on_approval,
        );
        let result = match result {
            Ok(result) => result,
            Err(e) if e.kind() == io::ErrorKind::Other => {
                let _ = std::fs::remove_file(receipt);
                pending.finish()?;
                return Err(e);
            }
            Err(e) => {
                return Err(io::Error::new(
                    e.kind(),
                    format!(
                        "{} may already have started the handoff. Retry the same request to reconnect. {e}",
                        to.name
                    ),
                ));
            }
        };
        let session = result["session"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or_else(|| io::Error::other("The receiving host did not confirm a session."))?;
        pending.finish()?;
        Ok((target, session.to_owned()))
    }
    fn handoff_connection(&self) -> io::Result<StreamHello> {
        let (reader, socket, caps, version) = self.handshake()?;
        if !caps.iter().any(|c| c == "remote_handoff") {
            return Err(io::Error::other(
                "Update this host to use cross-host handoffs.",
            ));
        }
        Ok((reader, socket, caps, version))
    }
    fn handshake(&self) -> io::Result<StreamHello> {
        self.handshake_with_host().map(|(stream, _)| stream)
    }
    pub(crate) fn host_info(&self) -> io::Result<Option<ox_desk_core::host_protocol::HostInfo>> {
        self.handshake_with_host().map(|(_, host)| host)
    }
    /// The host's subscription usage overview. A host that lists the capability reads
    /// the stock clients again first when its last read is old enough (`force`: a person
    /// asked). An older host gives only the bare windows it publishes; the flag says so.
    pub(crate) fn subscription_usage(
        &self,
        force: bool,
    ) -> io::Result<(ox_desk_core::usage::overview::SubscriptionUsage, bool)> {
        use ox_desk_core::usage::overview;
        let ((mut input, mut socket, caps, _), host) = self.handshake_with_host()?;
        if !caps.iter().any(|c| c == overview::CAPABILITY) {
            let limits = host.map(|h| h.subscription_limits).unwrap_or_default();
            return Ok((overview::from_limits(&limits), true));
        }
        // A read asks each stock client in turn, which the host bounds at 25 s.
        let deadline = std::time::Instant::now() + Duration::from_secs(45);
        write_frame(&mut socket, &Client::RefreshSubscriptionUsage { force })?;
        loop {
            match read_frame_until(&mut input, deadline)? {
                Server::HostStatus { host } => {
                    return Ok((host.subscription_usage.unwrap_or_default(), false));
                }
                Server::Error { message, .. } => return Err(io::Error::other(message)),
                _ => {}
            }
        }
    }
    fn handshake_with_host(
        &self,
    ) -> io::Result<(StreamHello, Option<ox_desk_core::host_protocol::HostInfo>)> {
        match self {
            Self::Local => {
                let paths = Paths::discover()?;
                handshake_stream(connect_or_start(&paths)?, None)
            }
            Self::Remote(host) => handshake_stream(host.connect()?, Some(&host.id)),
        }
    }
}
impl HostLink {
    /// Answer the approval `approval` of `thread` in `scope` with the button the user
    /// pressed, from a connection of its own and without a window. The host takes
    /// an answer only from a connection subscribed to the scope, and only with the
    /// token it issued for that ask. The token and the index are read from the
    /// host's own snapshot, and only when the snapshot's live ask is the generation
    /// the alert showed: a request asked again under the same id is refused.
    pub(crate) fn answer_ask(
        &self,
        scope: Scope,
        approval: &ApprovalRef,
        thread: &str,
        button: crate::app::notifications::Button,
    ) -> io::Result<()> {
        let (mut input, mut socket, _, _) = self.handshake()?;
        // A host that stops answering must not hold the alert forever: the
        // caller opens the conversation when this fails. Use a cumulative
        // deadline so active scope deltas cannot reset SO_RCVTIMEO indefinitely.
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        let key = format!("alert-{:016x}", getrandom::u64().map_err(io::Error::other)?);
        answer_with_reader(
            || read_frame_until(&mut input, deadline),
            &mut socket,
            &key,
            scope,
            approval,
            thread,
            button,
        )
    }
}
/// Subscribe to the scope, read the host's snapshot of that scope to find the
/// request, then send the one answer under `key` and wait for the host's reply to
/// that key. Frames for the subscription are skipped.
#[cfg(test)]
fn answer_on(
    input: &mut impl io::BufRead,
    socket: &mut impl io::Write,
    key: &str,
    scope: Scope,
    approval: &ApprovalRef,
    thread: &str,
    button: crate::app::notifications::Button,
) -> io::Result<()> {
    answer_with_reader(
        || read_frame(input),
        socket,
        key,
        scope,
        approval,
        thread,
        button,
    )
}

fn answer_with_reader(
    mut next_frame: impl FnMut() -> io::Result<Server>,
    socket: &mut impl io::Write,
    key: &str,
    scope: Scope,
    approval: &ApprovalRef,
    thread: &str,
    button: crate::app::notifications::Button,
) -> io::Result<()> {
    write_frame(
        socket,
        &Client::Subscribe {
            scope: Some(scope.clone()),
            after: None,
            terminal: false,
        },
    )?;
    let (token, index) = loop {
        match next_frame()? {
            Server::Snapshot { scopes, .. } => {
                break pressed_answer(&scopes, &scope, approval, thread, button)?;
            }
            // A refused subscription has no id to match; it ends the exchange.
            Server::Error { id: None, message } => return Err(io::Error::other(message)),
            _ => (),
        }
    };
    write_frame(
        socket,
        &Client::Act {
            id: key.to_owned(),
            scope,
            action: Action::AnswerAsk(approval.id.clone(), index),
            approval: Some(token),
        },
    )?;
    loop {
        match next_frame()? {
            Server::Ack { id } if id == key => return Ok(()),
            Server::Error {
                id: Some(id),
                message,
            } if id == key => return Err(io::Error::other(message)),
            _ => (),
        }
    }
}
/// The token and decision index the pressed button sends, read from the host's
/// snapshot of exactly this request generation. The live ask must have the same id
/// and thread and a token that produced the alert's reference; a request asked
/// again under the same id has a new token and is not the one the alert showed.
/// Anything but a validated allow or deny pair is an error, and nothing is sent.
fn pressed_answer(
    scopes: &[ScopeState],
    scope: &Scope,
    approval: &ApprovalRef,
    thread: &str,
    button: crate::app::notifications::Button,
) -> io::Result<(String, usize)> {
    let ask = scopes
        .iter()
        .filter(|state| &state.scope == scope)
        .flat_map(|state| &state.asks)
        .find(|ask| {
            ask.id == approval.id
                && ask.thread.as_deref() == Some(thread)
                && ox_host_web::approval_ref::matches(&ask.token, &approval.reference)
        })
        .ok_or_else(|| io::Error::other("This approval is no longer waiting."))?;
    let decisions = ask
        .lock_screen
        .and_then(|pair| pair.validate(ask.choices.len(), ask.questions.len()))
        .ok_or_else(|| io::Error::other("This approval has no exact allow or deny choice."))?;
    if ask.token.is_empty() {
        return Err(io::Error::other("This approval has no token."));
    }
    let index = crate::app::notifications::answer_index(button, decisions)
        .ok_or_else(|| io::Error::other("This button does not answer an approval."))?;
    Ok((ask.token.clone(), index))
}
/// Keep only the id of an unacknowledged request across window and process restarts.
struct PendingTransfer {
    path: PathBuf,
    id: String,
    _lock: std::fs::File,
}
impl PendingTransfer {
    fn reserve(key: &str) -> io::Result<Self> {
        use sha2::{Digest, Sha256};
        use std::io::{Read, Seek};
        use std::os::unix::fs::OpenOptionsExt;
        let dir = ox_desk_core::desktop_behavior::directory()
            .ok_or_else(|| io::Error::other("Desktop state directory unavailable"))?
            .join("pending-handoffs");
        std::fs::create_dir_all(&dir)?;
        let path = dir.join(format!("{:x}", Sha256::digest(key.as_bytes())));
        let mut file = std::fs::File::options()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .mode(0o600)
            .open(&path)?;
        match file.try_lock() {
            Ok(()) => (),
            Err(std::fs::TryLockError::WouldBlock) => {
                return Err(io::Error::other("This handoff is already starting."));
            }
            Err(std::fs::TryLockError::Error(e)) => return Err(e),
        }
        let mut id = String::new();
        file.read_to_string(&mut id)?;
        if uuid::Uuid::parse_str(&id).is_err() {
            id = uuid::Uuid::new_v4().to_string();
            file.rewind()?;
            file.set_len(0)?;
            file.write_all(id.as_bytes())?;
            file.sync_all()?;
        }
        Ok(Self {
            path,
            id,
            _lock: file,
        })
    }
    fn finish(self) -> io::Result<()> {
        std::fs::remove_file(&self.path)
    }
}
fn handoff_call(
    (reader, socket, _, version): &mut StreamHello,
    request: Client,
    key: &str,
    mut on_approval: impl FnMut(),
) -> io::Result<serde_json::Value> {
    if !request.supported_by(*version) {
        return Err(io::Error::other(
            "Update this host to use Antigravity handoffs.",
        ));
    }
    let timeout = if key == "history" { 60 } else { 300 };
    socket.set_read_timeout(Some(Duration::from_secs(timeout)))?;
    write_frame(socket, &request)?;
    loop {
        match read_frame(reader)? {
            Server::WorkerReply {
                id,
                result: Some(result),
                ..
            } if id == key => {
                if key == "receive-handoff" && result["awaiting_approval"] == true {
                    socket.set_read_timeout(None)?;
                    on_approval();
                } else {
                    return Ok(result);
                }
            }
            Server::WorkerReply {
                id,
                error: Some(error),
                ..
            } if id == key => return Err(io::Error::other(error)),
            Server::Error { id, message } if id.as_deref().is_none_or(|id| id == key) => {
                return Err(io::Error::other(message));
            }
            _ => (),
        }
    }
}
pub(crate) enum IdleReservation {
    Running(UnixStream),
    Stopped(ox_host_service::HostLock),
}

pub(crate) enum IdleProbe {
    Reserved(IdleReservation),
    Busy(Option<String>),
}

/// Probe the package lock first so normal agent requests continue throughout a
/// background download. The installer rechecks it before committing the switch.
pub(crate) fn reserve_idle_update(store: &std::path::Path) -> io::Result<IdleProbe> {
    let lock = std::fs::File::options()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(store.join("update.lock"))?;
    match lock.try_lock() {
        Ok(()) => {}
        Err(std::fs::TryLockError::WouldBlock) => {
            return Ok(IdleProbe::Busy(Some(
                "another update is in progress".into(),
            )));
        }
        Err(std::fs::TryLockError::Error(e)) => return Err(e),
    }
    let paths = Paths::discover()?;
    let Some(stream) = connect_running(&paths)? else {
        return Ok(match ox_host_service::reserve_stopped_host(&paths)? {
            Some(lock) => IdleProbe::Reserved(IdleReservation::Stopped(lock)),
            None => IdleProbe::Busy(Some("session host is starting or stopping".into())),
        });
    };
    let ((mut input, mut socket, caps, _), _) = handshake_stream(stream, None)?;
    if !caps
        .iter()
        .any(|c| c == ox_desk_core::host_protocol::IDLE_UPDATE)
    {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "This session host cannot confirm when agents are idle. Choose Restart to update when you’re ready.",
        ));
    }
    socket.set_read_timeout(Some(Duration::from_secs(15)))?;
    write_frame(&mut socket, &Client::ReserveIdleUpdate)?;
    match read_frame(&mut input)? {
        Server::IdleUpdate { ready: true, .. } => {
            Ok(IdleProbe::Reserved(IdleReservation::Running(socket)))
        }
        Server::IdleUpdate { ready: false, busy } => Ok(IdleProbe::Busy(busy)),
        Server::Error { message, .. } => Err(io::Error::other(message)),
        _ => Err(io::Error::other(
            "The session host could not confirm whether agents are idle.",
        )),
    }
}
/// Shown when the host is not up. Polls treat it as a quiet state, not an error.
pub(crate) const HOST_NOT_RUNNING: &str = "Session host not running";

fn is_interrupted_worktree_transport(err: &io::Error) -> bool {
    matches!(
        err.kind(),
        io::ErrorKind::TimedOut
            | io::ErrorKind::UnexpectedEof
            | io::ErrorKind::ConnectionReset
            | io::ErrorKind::ConnectionAborted
            | io::ErrorKind::BrokenPipe
            | io::ErrorKind::Interrupted
            | io::ErrorKind::WouldBlock
    ) || {
        let lower = err.to_string().to_ascii_lowercase();
        lower.contains("timed out")
            || lower.contains("connection reset")
            || lower.contains("unexpected eof")
            || lower.contains("broken pipe")
    }
}

/// Connects to a host that is already up and never starts one, so a background poll
/// cannot revive a host the user stopped.
fn connect_existing(paths: &Paths) -> io::Result<BufReader<UnixStream>> {
    let Some(stream) = connect_running(paths)? else {
        return Err(io::Error::new(
            io::ErrorKind::NotConnected,
            HOST_NOT_RUNNING,
        ));
    };
    handshake_stream(stream, None).map(|((input, _, _, _), _)| input)
}
struct DeadlineReader<'a> {
    inner: &'a mut BufReader<UnixStream>,
    deadline: std::time::Instant,
}

impl DeadlineReader<'_> {
    fn arm_timeout(&self) -> io::Result<()> {
        let Some(remaining) = self
            .deadline
            .checked_duration_since(std::time::Instant::now())
        else {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "The session host did not answer in time.",
            ));
        };
        match self
            .inner
            .get_ref()
            .set_read_timeout(Some(remaining.max(Duration::from_millis(1))))
        {
            Ok(()) => Ok(()),
            // On macOS, setsockopt(SO_RCVTIMEO) returns EINVAL once the peer has
            // already closed; let the upcoming read observe EOF cleanly.
            Err(err) if err.kind() == io::ErrorKind::InvalidInput => Ok(()),
            Err(err) => Err(err),
        }
    }
}

impl io::Read for DeadlineReader<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.inner.buffer().is_empty() {
            self.arm_timeout()?;
        }
        self.inner.read(buf)
    }
}

impl io::BufRead for DeadlineReader<'_> {
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        if self.inner.buffer().is_empty() {
            self.arm_timeout()?;
        }
        self.inner.fill_buf()
    }

    fn consume(&mut self, amt: usize) {
        self.inner.consume(amt);
    }
}

/// Read one server frame while enforcing a cumulative wall-clock `deadline` across
/// every underlying socket read, so neither unrelated frames nor a trickled single
/// frame can reset `SO_RCVTIMEO` indefinitely.
fn read_frame_until(
    input: &mut BufReader<UnixStream>,
    deadline: std::time::Instant,
) -> io::Result<Server> {
    let mut reader = DeadlineReader {
        inner: input,
        deadline,
    };
    read_frame(&mut reader)
}
fn handshake_stream(
    socket: UnixStream,
    remote_id: Option<&str>,
) -> io::Result<(StreamHello, Option<ox_desk_core::host_protocol::HostInfo>)> {
    handshake_stream_full(socket, remote_id).map(|(stream, host, _, _)| (stream, host))
}

type FullHandshake = (
    StreamHello,
    Option<ox_desk_core::host_protocol::HostInfo>,
    Vec<PathBuf>,
    Vec<Route>,
);

fn handshake_stream_full(
    mut socket: UnixStream,
    remote_id: Option<&str>,
) -> io::Result<FullHandshake> {
    socket.set_read_timeout(Some(Duration::from_secs(15)))?;
    socket.set_write_timeout(Some(Duration::from_secs(15)))?;
    write_frame(&mut socket, &Client::Hello { version: VERSION })?;
    let mut input = BufReader::new(socket.try_clone()?);
    let (caps, host, version, projects, routes) = match read_frame(&mut input)? {
        Server::Hello {
            version,
            capabilities,
            projects,
            routes,
            host,
        } if ox_desk_core::host_protocol::supported(version) => {
            if let Some(id) = remote_id
                && host.as_ref().and_then(|h| h.id.as_deref()) != Some(id)
            {
                return Err(io::Error::other(
                    "Host identity changed. Pair this host again.",
                ));
            }
            (capabilities, host, version, projects, routes)
        }
        Server::Hello { version, .. } => {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                ox_desk_core::host_protocol::version_mismatch(version, VERSION),
            ));
        }
        Server::Error { message, .. } => return Err(io::Error::other(message)),
        _ => {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "The installed OX host uses an incompatible protocol",
            ));
        }
    };
    socket.set_read_timeout(None)?;
    ox_desk_core::host_protocol::declare_capabilities(&mut socket, version, &caps)?;
    if remote_id.is_none() {
        declare_surface(&mut socket, &caps)?;
    }
    Ok(((input, socket, caps, version), host, projects, routes))
}
/// Tell a host that negotiates it that a person on OX Desktop uses this connection. An
/// older host rejects the frame, so it is sent only when the hello lists the capability.
fn declare_surface(out: &mut impl Write, caps: &[String]) -> io::Result<()> {
    if caps.iter().any(|c| c == ox_desk_core::surface::CAPABILITY) {
        write_frame(
            out,
            &Client::Surface {
                surface: ox_desk_core::surface::Surface::Desktop,
            },
        )?;
    }
    Ok(())
}

fn canonical_with_ancestor_fallback(path: &std::path::Path) -> Option<PathBuf> {
    if !path.is_absolute() {
        return None;
    }
    if let Ok(canonical) = path.canonicalize() {
        return Some(canonical);
    }
    let mut tail = Vec::new();
    let mut cur = path;
    loop {
        match cur.canonicalize() {
            Ok(mut base) => {
                for part in tail.into_iter().rev() {
                    base.push(part);
                }
                return Some(base);
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                let name = cur.file_name()?;
                let parent = cur.parent()?;
                tail.push(name.to_os_string());
                cur = parent;
            }
            Err(_) => return None,
        }
    }
}

#[cfg(test)]
pub(crate) fn open_store(
    project: PathBuf,
    route: Route,
    receive: impl Fn(LinkEvent) + Send + Sync + 'static,
) -> io::Result<Store> {
    HostLink::Local.open_store(project, route, None, receive)
}
impl HostLink {
    /// `resume` is a closed replica's `Store::resume_point`. When it names the scope
    /// this opens, the subscription asks the host for only what that replica missed.
    pub(crate) fn open_store(
        &self,
        project: PathBuf,
        route: Route,
        resume: Option<(Scope, ox_desk_core::host_protocol::Cursor)>,
        receive: impl Fn(LinkEvent) + Send + Sync + 'static,
    ) -> io::Result<Store> {
        let (input, mut socket, caps, version, scope, routes) = match self {
            Self::Local => {
                // Keep opening an already-known scope whose directory (such as a cleaned-up
                // worker git worktree) was removed on disk; the session host still rejects
                // unknown nonexistent directories on Subscribe.
                let project = match project.canonicalize() {
                    Ok(canonical) => canonical,
                    Err(err) if err.kind() == io::ErrorKind::NotFound && project.is_absolute() => {
                        canonical_with_ancestor_fallback(&project).unwrap_or(project)
                    }
                    Err(err) => return Err(err),
                };
                let scope = Scope {
                    project,
                    route: route.clone(),
                };
                let ((input, socket, caps, version), _, _, routes) =
                    handshake_stream_full(connect_or_start(&Paths::discover()?)?, None)?;
                (input, socket, caps, version, scope, routes)
            }
            Self::Remote(host) if project.is_absolute() => {
                let ((input, socket, caps, version), _, projects, routes) =
                    handshake_stream_full(host.connect()?, Some(&host.id))?;
                let mut scope = Scope {
                    project,
                    route: route.clone(),
                };
                // Skip the extra signed `choose_project` HTTP round trip when
                // this link's `Hello` already lists the scope as reachable.
                if !scope_reachable_from_hello(&projects, &routes, &scope) {
                    scope.project = host.choose(&scope.project, &scope.route)?;
                }
                (input, socket, caps, version, scope, routes)
            }
            Self::Remote(_) => {
                return Err(io::Error::other(
                    "Select an absolute project path on the host.",
                ));
            }
        };
        if !ox_desk_core::host_protocol::supports_route(version, &scope.route) {
            return Err(io::Error::other(format!(
                "Update this OX host to open {} sessions.",
                scope.route.runtime.name()
            )));
        }
        let placement = caps.iter().any(|c| c == "worker_placement");
        let git_diff_scopes = caps
            .iter()
            .any(|c| c == ox_desk_core::host_protocol::GIT_DIFF_SCOPES_CAPABILITY);
        let pr_watch = caps
            .iter()
            .any(|c| c == ox_desk_core::host_protocol::PR_WATCH_CAPABILITY);
        let project_actions = caps
            .iter()
            .any(|c| c == ox_desk_core::host_protocol::PROJECT_ACTIONS_CAPABILITY);
        let transcript_search = caps
            .iter()
            .any(|c| c == ox_desk_core::host_protocol::TRANSCRIPT_SEARCH_CAPABILITY);
        let quota_resume = caps
            .iter()
            .any(|c| c == ox_desk_core::host_protocol::QUOTA_RESUME_CAPABILITY);
        let execution_planner = caps
            .iter()
            .any(|c| c == ox_desk_core::host_protocol::EXECUTION_PLANNER_CAPABILITY);
        let memory_freshness = caps
            .iter()
            .any(|c| c == ox_desk_core::host_protocol::MEMORY_FRESHNESS_CAPABILITY);
        let portable_task = caps
            .iter()
            .any(|c| c == ox_desk_core::host_protocol::PORTABLE_TASK_CAPABILITY);
        let after = resume
            .filter(|(at, _)| {
                *at == scope && version >= ox_desk_core::host_protocol::SUBSCRIBE_RESUME_VERSION
            })
            .map(|(_, cursor)| cursor);
        let terminal = self.remote().is_none();
        write_frame(
            &mut socket,
            &Client::Subscribe {
                scope: Some(scope.clone()),
                after: after.clone(),
                terminal,
            },
        )?;
        let client = getrandom::u64().map_err(io::Error::other)?;
        let mut store = replica::ReplicaTransport {
            request_prefix: format!("desktop-{client:016x}"),
            local: matches!(self, Self::Local),
            native_commands: self.remote().is_some(),
            worker_placement: placement,
            git_diff_scopes,
            pr_watch,
            project_actions,
            transcript_search,
            quota_resume,
            execution_planner,
            memory_freshness,
            portable_task,
            after,
            terminal,
        }
        .attach(scope, input, socket, receive)?;
        store.set_review_routes(routes);
        Ok(store)
    }
}
/// A historical session and the coordinates the host verified while reading it.
pub(crate) struct DiscoveredSession {
    pub scope: Scope,
    pub row: ThreadRow,
    pub origin: Option<Box<ox_desk_core::origin::Origin>>,
    pub available: bool,
}

impl DiscoveredSession {
    pub(crate) fn from_view(scope: &Scope, view: SessionView) -> Option<Self> {
        let row = replica::row(&view)?;
        let origin = view
            .detail
            .get("origin")
            .and_then(|stamp| serde_json::from_value(stamp.clone()).ok());
        Some(Self {
            scope: scope.clone(),
            row,
            origin,
            available: view.capabilities.iter().any(|cap| cap == "open"),
        })
    }
}

impl From<DiscoveredSession> for (Scope, ThreadRow) {
    fn from(session: DiscoveredSession) -> Self {
        (session.scope, session.row)
    }
}

pub(crate) type CatalogResult<Row = DiscoveredSession> = (Vec<Row>, Vec<String>);
impl HostLink {
    /// Re-read the target's checkouts and routes when choosing a shared project.
    pub(crate) fn check_project(
        &self,
        path: &std::path::Path,
    ) -> io::Result<ox_desk_core::host_protocol::ProjectDirectory> {
        if let Self::Remote(host) = self {
            return remote_read(host, true, |link| {
                if !link.hello.caps.iter().any(|c| c == "project_directory") {
                    return Err(io::Error::other("Update the host to use shared projects."));
                }
                let id = remote_request_id("desktop-projects")?;
                let frame = Client::Discover {
                    id: id.clone(),
                    projects: Some(ox_desk_core::host_protocol::ProjectQuery::Checkout(
                        path.into(),
                    )),
                };
                link.request_with_timeout(&frame, &id, Duration::from_secs(30), |frame| match frame
                {
                    Server::DiscoveredEnd {
                        directory: Some(dir),
                        ..
                    } => Some(Ok(dir)),
                    Server::Error { message, .. } => Some(Err(io::Error::other(message))),
                    _ => None,
                })
            });
        }
        let (mut input, mut stream, caps, _) = self.handshake()?;
        if !caps.iter().any(|c| c == "project_directory") {
            return Err(io::Error::other("Update the host to use shared projects."));
        }
        stream.set_read_timeout(Some(Duration::from_secs(30)))?;
        write_frame(
            &mut stream,
            &Client::Discover {
                id: "projects".into(),
                projects: Some(ox_desk_core::host_protocol::ProjectQuery::Checkout(
                    path.into(),
                )),
            },
        )?;
        match read_frame(&mut input)? {
            Server::DiscoveredEnd {
                id,
                directory: Some(dir),
                ..
            } if id == "projects" => Ok(dir),
            Server::Error { message, .. } => Err(io::Error::other(message)),
            _ => Err(io::Error::other(
                "The host did not return its project directory.",
            )),
        }
    }
    /// Make a Git worktree for one session of `project`, started from its committed
    /// `HEAD`. The checkout it returns is an ordinary project path from then on.
    #[allow(dead_code)]
    pub(crate) fn new_worktree(
        &self,
        project: &std::path::Path,
        name: Option<&str>,
    ) -> io::Result<std::path::PathBuf> {
        let op_id = uuid::Uuid::new_v4().to_string();
        match self.new_worktree_with_hooks(project, name, Vec::new(), false, Some(op_id))? {
            WorktreeCreateOutcome::Created(path) => Ok(path),
            WorktreeCreateOutcome::ApprovalRequired(prompts) => {
                let first = prompts
                    .first()
                    .map_or("setup hook", |p| p.command_display.as_str());
                Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    format!(
                        "Repository worktree setup hook ({first}) requires SHA-256 approval in Project Settings or HOST & FLEET → Repository hooks."
                    ),
                ))
            }
        }
    }
    pub(crate) fn new_worktree_with_hooks(
        &self,
        project: &std::path::Path,
        name: Option<&str>,
        approved_hooks: Vec<String>,
        skip_hooks: bool,
        operation_id: Option<String>,
    ) -> io::Result<WorktreeCreateOutcome> {
        let rpc_res =
            if let Self::Remote(host) = self {
                let name = name.map(str::to_owned);
                let op_id = operation_id.clone();
                remote_project_request(host, project, false, move |link| {
                    if !link
                        .hello
                        .caps
                        .iter()
                        .any(|c| c == ox_desk_core::host_protocol::WORKTREES)
                    {
                        return Err(io::Error::other(
                            "Update the host to start sessions in worktrees.",
                        ));
                    }
                    let id = remote_request_id("desktop-new-worktree")?;
                    let frame = Client::NewWorktree {
                        id: id.clone(),
                        project: project.into(),
                        name: name.clone(),
                        approved_hooks: approved_hooks.clone(),
                        skip_hooks,
                        operation_id: op_id.clone(),
                    };
                    link.request_with_timeout(&frame, &id, Duration::from_secs(300), |frame| {
                        match frame {
                            Server::Worktree { path, .. } => {
                                Some(Ok(WorktreeCreateOutcome::Created(path)))
                            }
                            Server::WorktreeHookApprovalRequired { hooks, .. } => {
                                Some(Ok(WorktreeCreateOutcome::ApprovalRequired(hooks)))
                            }
                            Server::Error { message, .. } => Some(Err(io::Error::other(message))),
                            _ => None,
                        }
                    })
                })
            } else {
                let (mut input, mut stream, caps, _) = self.handshake()?;
                if !caps
                    .iter()
                    .any(|c| c == ox_desk_core::host_protocol::WORKTREES)
                {
                    return Err(io::Error::other(
                        "Update the host to start sessions in worktrees.",
                    ));
                }
                stream.set_read_timeout(Some(Duration::from_secs(300)))?;
                write_frame(
                    &mut stream,
                    &Client::NewWorktree {
                        id: "worktree".into(),
                        project: project.into(),
                        name: name.map(str::to_owned),
                        approved_hooks,
                        skip_hooks,
                        operation_id,
                    },
                )?;
                match read_frame(&mut input) {
                    Ok(Server::Worktree { path, .. }) => Ok(WorktreeCreateOutcome::Created(path)),
                    Ok(Server::WorktreeHookApprovalRequired { hooks, .. }) => {
                        Ok(WorktreeCreateOutcome::ApprovalRequired(hooks))
                    }
                    Ok(Server::Error { message, .. }) => Err(io::Error::other(message)),
                    Ok(_) => Err(io::Error::other("The host did not make a worktree.")),
                    Err(e) => Err(e),
                }
            };
        match rpc_res {
            Ok(outcome) => Ok(outcome),
            Err(err) if is_interrupted_worktree_transport(&err) => Err(io::Error::new(
                err.kind(),
                "Connection interrupted while creating the worktree (setup hooks may still be running on the host). Check the project's Worktrees list before starting another.",
            )),
            Err(err) => Err(err),
        }
    }
    /// Every worktree of the repository `project` belongs to.
    pub(crate) fn worktrees(
        &self,
        project: &std::path::Path,
    ) -> io::Result<Vec<ox_desk_core::host_protocol::WorktreeInfo>> {
        if let Self::Remote(host) = self {
            return remote_read_project(host, project, |link| {
                if !link
                    .hello
                    .caps
                    .iter()
                    .any(|c| c == ox_desk_core::host_protocol::WORKTREES)
                {
                    return Ok(Vec::new());
                }
                let id = remote_request_id("desktop-worktrees")?;
                let frame = Client::Worktrees {
                    id: id.clone(),
                    project: project.into(),
                };
                link.request_with_timeout(&frame, &id, Duration::from_secs(60), |frame| match frame
                {
                    Server::Worktrees { worktrees, .. } => Some(Ok(worktrees)),
                    Server::Error { message, .. } => Some(Err(io::Error::other(message))),
                    _ => None,
                })
            });
        }
        let (mut input, mut stream, caps, _) = self.handshake()?;
        if !caps
            .iter()
            .any(|c| c == ox_desk_core::host_protocol::WORKTREES)
        {
            return Ok(Vec::new());
        }
        stream.set_read_timeout(Some(Duration::from_secs(60)))?;
        write_frame(
            &mut stream,
            &Client::Worktrees {
                id: "worktrees".into(),
                project: project.into(),
            },
        )?;
        match read_frame(&mut input)? {
            Server::Worktrees { worktrees, .. } => Ok(worktrees),
            Server::Error { message, .. } => Err(io::Error::other(message)),
            _ => Err(io::Error::other("The host did not list its worktrees.")),
        }
    }
    /// Remove one worktree, keeping its branch. `force` discards uncommitted and
    /// ignored files in it.
    #[allow(dead_code)]
    pub(crate) fn remove_worktree(
        &self,
        project: &std::path::Path,
        path: &std::path::Path,
        force: bool,
    ) -> io::Result<()> {
        let op_id = uuid::Uuid::new_v4().to_string();
        match self.remove_worktree_with_hooks(
            project,
            path,
            force,
            Vec::new(),
            false,
            Some(op_id),
        )? {
            WorktreeRemoveOutcome::Removed => Ok(()),
            WorktreeRemoveOutcome::ApprovalRequired(prompts) => {
                let first = prompts
                    .first()
                    .map_or("cleanup hook", |p| p.command_display.as_str());
                Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    format!(
                        "Repository worktree cleanup hook ({first}) requires SHA-256 approval."
                    ),
                ))
            }
        }
    }
    pub(crate) fn remove_worktree_with_hooks(
        &self,
        project: &std::path::Path,
        path: &std::path::Path,
        force: bool,
        approved_hooks: Vec<String>,
        skip_hooks: bool,
        operation_id: Option<String>,
    ) -> io::Result<WorktreeRemoveOutcome> {
        let rpc_res = if let Self::Remote(host) = self {
            let op_id = operation_id.clone();
            remote_project_request(host, project, false, move |link| {
                if !link
                    .hello
                    .caps
                    .iter()
                    .any(|c| c == ox_desk_core::host_protocol::WORKTREES)
                {
                    return Err(io::Error::other("Update the host to remove worktrees."));
                }
                let id = remote_request_id("desktop-remove-worktree")?;
                let frame = Client::RemoveWorktree {
                    id: id.clone(),
                    project: project.into(),
                    path: path.into(),
                    force,
                    approved_hooks: approved_hooks.clone(),
                    skip_hooks,
                    operation_id: op_id.clone(),
                };
                link.request_with_timeout(
                    &frame,
                    &id,
                    Duration::from_secs(300),
                    |frame| match frame {
                        Server::WorktreeRemoved { .. } => Some(Ok(WorktreeRemoveOutcome::Removed)),
                        Server::WorktreeHookApprovalRequired { hooks, .. } => {
                            Some(Ok(WorktreeRemoveOutcome::ApprovalRequired(hooks)))
                        }
                        Server::Error { message, .. } => Some(Err(io::Error::other(message))),
                        _ => None,
                    },
                )
            })
        } else {
            let (mut input, mut stream, caps, _) = self.handshake()?;
            if !caps
                .iter()
                .any(|c| c == ox_desk_core::host_protocol::WORKTREES)
            {
                return Err(io::Error::other("Update the host to remove worktrees."));
            }
            stream.set_read_timeout(Some(Duration::from_secs(300)))?;
            write_frame(
                &mut stream,
                &Client::RemoveWorktree {
                    id: "remove-worktree".into(),
                    project: project.into(),
                    path: path.into(),
                    force,
                    approved_hooks,
                    skip_hooks,
                    operation_id,
                },
            )?;
            match read_frame(&mut input) {
                Ok(Server::WorktreeRemoved { .. }) => Ok(WorktreeRemoveOutcome::Removed),
                Ok(Server::WorktreeHookApprovalRequired { hooks, .. }) => {
                    Ok(WorktreeRemoveOutcome::ApprovalRequired(hooks))
                }
                Ok(Server::Error { message, .. }) => Err(io::Error::other(message)),
                Ok(_) => Err(io::Error::other("The host did not remove the worktree.")),
                Err(e) => Err(e),
            }
        };
        match rpc_res {
            Ok(outcome) => Ok(outcome),
            Err(err) if is_interrupted_worktree_transport(&err) => {
                if let Ok(list) = self.worktrees(project)
                    && !list.iter().any(|w| w.path == path)
                {
                    return Ok(WorktreeRemoveOutcome::Removed);
                }
                Err(io::Error::new(
                    err.kind(),
                    "Connection interrupted while removing the worktree — its state on the host is uncertain. Refresh Worktrees before retrying.",
                ))
            }
            Err(err) => Err(err),
        }
    }
    /// Run a repository action declared in `[actions.<name>]`.
    pub(crate) fn run_project_action(
        &self,
        project: PathBuf,
        checkout: Option<PathBuf>,
        action: String,
        automatic: bool,
        approved_sha256: Option<String>,
    ) -> io::Result<ox_desk_core::host_protocol::ProjectActionOutcome> {
        if let Self::Remote(host) = self {
            return run_remote_project_action_on_pool(
                &REMOTE_READ_LINKS,
                host.pairing_id(),
                || open_remote_read_link(host),
                project,
                checkout,
                action,
                automatic,
                approved_sha256,
                Duration::from_secs(300),
            );
        }
        let (mut input, mut stream, caps, _) = self.handshake()?;
        if !caps
            .iter()
            .any(|c| c == ox_desk_core::host_protocol::PROJECT_ACTIONS_CAPABILITY)
        {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "Update OX on this host to run repository actions.",
            ));
        }
        let action_label = action.clone();
        stream.set_read_timeout(Some(Duration::from_secs(300)))?;
        write_frame(
            &mut stream,
            &Client::RunProjectAction {
                id: "run-project-action".into(),
                project,
                checkout,
                action,
                automatic,
                approved_sha256,
            },
        )?;
        match read_frame(&mut input)
            .map_err(|e| map_uncertain_project_action_error(&action_label, e))?
        {
            Server::ProjectActionResult { outcome, .. } => Ok(outcome),
            Server::Error { message, .. } => Err(io::Error::other(message)),
            _ => Err(io::Error::other(
                "The host did not report the project action result.",
            )),
        }
    }
    /// Persist operator approval for one or more repository hook/action SHA-256 digests.
    #[allow(dead_code)]
    pub(crate) fn approve_repo_hooks(
        &self,
        project: PathBuf,
        sha256: Vec<String>,
    ) -> io::Result<()> {
        if let Self::Remote(host) = self {
            return remote_read_project(host, &project, |link| {
                if !link
                    .hello
                    .caps
                    .iter()
                    .any(|c| c == ox_desk_core::host_protocol::PROJECT_ACTIONS_CAPABILITY)
                {
                    return Err(io::Error::new(
                        io::ErrorKind::Unsupported,
                        "Update OX on this host to approve repository hooks.",
                    ));
                }
                let id = remote_request_id("desktop-approve-hooks")?;
                let frame = Client::ApproveRepoHook {
                    id: id.clone(),
                    project: project.clone(),
                    sha256: sha256.clone(),
                };
                link.request_with_timeout(&frame, &id, Duration::from_secs(15), |frame| match frame
                {
                    Server::RepoHooksApproved { .. } => Some(Ok(())),
                    Server::Error { message, .. } => Some(Err(io::Error::other(message))),
                    _ => None,
                })
            });
        }
        let (mut input, mut stream, caps, _) = self.handshake()?;
        if !caps
            .iter()
            .any(|c| c == ox_desk_core::host_protocol::PROJECT_ACTIONS_CAPABILITY)
        {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "Update OX on this host to approve repository hooks.",
            ));
        }
        stream.set_read_timeout(Some(Duration::from_secs(15)))?;
        write_frame(
            &mut stream,
            &Client::ApproveRepoHook {
                id: "approve-repo-hooks".into(),
                project,
                sha256,
            },
        )?;
        match read_frame(&mut input)? {
            Server::RepoHooksApproved { .. } => Ok(()),
            Server::Error { message, .. } => Err(io::Error::other(message)),
            _ => Err(io::Error::other("The host did not record hook approval.")),
        }
    }
    /// Full-text search across native session transcripts on this host.
    pub(crate) fn search_transcripts(
        &self,
        query: ox_desk_core::transcript_search::TranscriptSearchQuery,
    ) -> io::Result<Vec<ox_desk_core::transcript_search::TranscriptSearchHit>> {
        if let Self::Remote(host) = self {
            return remote_read(host, true, move |link| {
                if !link
                    .hello
                    .caps
                    .iter()
                    .any(|c| c == ox_desk_core::host_protocol::TRANSCRIPT_SEARCH_CAPABILITY)
                {
                    return Ok(Vec::new());
                }
                let id = remote_request_id("desktop-transcript-search")?;
                let frame = Client::SearchTranscripts {
                    id: id.clone(),
                    query: query.clone(),
                };
                link.request_with_timeout(&frame, &id, Duration::from_secs(15), |frame| match frame
                {
                    Server::TranscriptSearch { hits, .. } => Some(Ok(hits)),
                    Server::Error { message, .. } => Some(Err(io::Error::other(message))),
                    _ => None,
                })
            });
        }
        let (mut input, mut stream, caps, _) = self.handshake()?;
        if !caps
            .iter()
            .any(|c| c == ox_desk_core::host_protocol::TRANSCRIPT_SEARCH_CAPABILITY)
        {
            return Ok(Vec::new());
        }
        stream.set_read_timeout(Some(Duration::from_secs(15)))?;
        write_frame(
            &mut stream,
            &Client::SearchTranscripts {
                id: "transcript-search".into(),
                query,
            },
        )?;
        match read_frame(&mut input)? {
            Server::TranscriptSearch { hits, .. } => Ok(hits),
            Server::Error { message, .. } => Err(io::Error::other(message)),
            _ => Ok(Vec::new()),
        }
    }
    /// The host's defined projects now, or None when it does not define projects.
    pub(crate) fn defined_projects(&self) -> io::Result<Option<crate::defined::Defined>> {
        if let Self::Remote(host) = self {
            return remote_read(host, true, |link| {
                if !link
                    .hello
                    .caps
                    .iter()
                    .any(|c| c == ox_desk_core::host_protocol::PROJECTS)
                {
                    return Ok(None);
                }
                let id = remote_request_id("desktop-defined")?;
                let frame = Client::Discover {
                    id: id.clone(),
                    projects: Some(ox_desk_core::host_protocol::ProjectQuery::List),
                };
                link.request_with_timeout(&frame, &id, Duration::from_secs(30), |frame| match frame
                {
                    Server::DiscoveredEnd { directory, .. } => Some(Ok(Some(
                        crate::defined::Defined::listed(directory, &link.hello.caps),
                    ))),
                    Server::Error { message, .. } => Some(Err(io::Error::other(message))),
                    _ => None,
                })
            });
        }
        let (mut input, mut stream, caps, _) = self.handshake()?;
        if !caps
            .iter()
            .any(|c| c == ox_desk_core::host_protocol::PROJECTS)
        {
            return Ok(None);
        }
        stream.set_read_timeout(Some(Duration::from_secs(30)))?;
        write_frame(
            &mut stream,
            &Client::Discover {
                id: "defined".into(),
                projects: Some(ox_desk_core::host_protocol::ProjectQuery::List),
            },
        )?;
        loop {
            match read_frame(&mut input)? {
                Server::DiscoveredEnd { id, directory, .. } if id == "defined" => {
                    return Ok(Some(crate::defined::Defined::listed(directory, &caps)));
                }
                Server::Error { message, .. } => return Err(io::Error::other(message)),
                _ => (),
            }
        }
    }
    pub(crate) fn routine(
        &self,
        request: ox_desk_core::routines::RoutineRequest,
    ) -> io::Result<ox_desk_core::routines::RoutineResponse> {
        if let Some(host) = self.remote() {
            let supports_gates = remote_read(host, true, |link| {
                Ok(link
                    .hello
                    .caps
                    .iter()
                    .any(|c| c == ox_desk_core::routines::ROUTINE_GATES_CAPABILITY))
            })
            .unwrap_or(false);
            if !supports_gates && request.uses_gates_or_worktree() {
                return Err(io::Error::other(
                    "Update this host to use routine gate commands or per-run worktrees.",
                ));
            }
            let payload = if supports_gates {
                serde_json::json!({
                    "action": "routine",
                    "request": request,
                    "capabilities": [ox_desk_core::routines::ROUTINE_GATES_CAPABILITY],
                })
            } else {
                serde_json::json!({
                    "action": "routine",
                    "request": request,
                })
            };
            let reply = host.settings(payload).map_err(io::Error::other)?;
            return serde_json::from_value(reply).map_err(io::Error::other);
        }
        let (mut input, mut stream, caps, _) = self.handshake()?;
        if !caps
            .iter()
            .any(|cap| cap == ox_desk_core::routines::CAPABILITY)
        {
            return Err(io::Error::other("Update this host to use Routines."));
        }
        if request.uses_steps()
            && !caps
                .iter()
                .any(|c| c == ox_desk_core::host_protocol::MULTI_STAGE_ROUTINES_CAPABILITY)
        {
            return Err(io::Error::other("Update this host to use routine steps."));
        }
        if request.uses_gates_or_worktree()
            && !caps
                .iter()
                .any(|cap| cap == ox_desk_core::routines::ROUTINE_GATES_CAPABILITY)
        {
            return Err(io::Error::other(
                "Update this host to use routine gate commands or per-run worktrees.",
            ));
        }
        if matches!(
            request,
            ox_desk_core::routines::RoutineRequest::GithubWebhook { .. }
        ) && !caps
            .iter()
            .any(|cap| cap == ox_desk_core::routines::GITHUB_WEBHOOK_CAPABILITY)
        {
            return Err(io::Error::other(
                "Update this host to configure GitHub webhooks.",
            ));
        }
        stream.set_read_timeout(Some(Duration::from_secs(30)))?;
        let id = "desktop-routines".to_owned();
        write_frame(
            &mut stream,
            &Client::Routine {
                id: id.clone(),
                request,
                host: None,
            },
        )?;
        loop {
            match read_frame(&mut input)? {
                Server::Routines {
                    id: reply,
                    response,
                } if reply == id => return Ok(response),
                Server::Error { message, .. } => return Err(io::Error::other(message)),
                _ => {}
            }
        }
    }
    /// Change the host's defined projects. Returns every project after the edit; a refusal
    /// is the host's sentence for the user.
    /// Send a project edit made against `revision`. A paired host takes it only as a signed
    /// settings request, as its bridge refuses the plain frame from devices; this computer's
    /// own host takes the frame on its socket. A refusal is the host's sentence.
    pub(crate) fn edit_project(
        &self,
        edit: ox_desk_core::host_protocol::ProjectEdit,
        revision: Option<u64>,
    ) -> io::Result<crate::defined::Edited> {
        match (self.edit_path(), self) {
            (EditPath::Signed, Self::Remote(host)) => {
                let reply = ox_host_web::client::runtime()?
                    .block_on(host.client()?.edit_project(&edit, revision))?;
                Ok(crate::defined::Edited {
                    projects: reply.projects,
                    notes: reply.notes,
                    revision: reply.revision,
                    new_thread_route: reply.new_thread_route,
                })
            }
            _ => self.edit_project_frame(edit, revision),
        }
    }
    pub(crate) fn edit_path(&self) -> EditPath {
        match self {
            Self::Remote(_) => EditPath::Signed,
            Self::Local => EditPath::Frame,
        }
    }
    fn edit_project_frame(
        &self,
        edit: ox_desk_core::host_protocol::ProjectEdit,
        revision: Option<u64>,
    ) -> io::Result<crate::defined::Edited> {
        let (mut input, mut stream, caps, _) = self.handshake()?;
        if !caps
            .iter()
            .any(|c| c == ox_desk_core::host_protocol::PROJECTS)
        {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "Update this host to define projects.",
            ));
        }
        stream.set_read_timeout(Some(Duration::from_secs(30)))?;
        let id = format!("edit-{:016x}", getrandom::u64().map_err(io::Error::other)?);
        write_frame(
            &mut stream,
            &Client::EditProject {
                id: id.clone(),
                edit,
                revision,
            },
        )?;
        loop {
            if let Some(reply) = edit_reply(&id, read_frame(&mut input)?) {
                return reply;
            }
        }
    }
    /// Ask the host for a new folder of its own for a thread outside every project.
    pub(crate) fn new_scratch(&self) -> io::Result<PathBuf> {
        let (mut input, mut stream, caps, _) = self.handshake()?;
        if !caps
            .iter()
            .any(|c| c == ox_desk_core::host_protocol::SCRATCH)
        {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "Update this host to start a thread without a project.",
            ));
        }
        stream.set_read_timeout(Some(Duration::from_secs(30)))?;
        let id = format!(
            "scratch-{:016x}",
            getrandom::u64().map_err(io::Error::other)?
        );
        write_frame(&mut stream, &Client::NewScratch { id: id.clone() })?;
        loop {
            if let Some(reply) = scratch_reply(&id, read_frame(&mut input)?) {
                return reply;
            }
        }
    }
    pub(crate) fn discover(&self) -> io::Result<CatalogResult> {
        self.discover_rows(false)
    }
    pub(crate) fn discover_rows<Row: From<DiscoveredSession>>(
        &self,
        available_only: bool,
    ) -> io::Result<CatalogResult<Row>> {
        if let Self::Remote(host) = self {
            return remote_read(host, true, |link| {
                let id = remote_request_id("desktop-catalog")?;
                let frame = Client::Discover {
                    id: id.clone(),
                    projects: None,
                };
                let mut rows = Vec::new();
                link.request_with_timeout(&frame, &id, Duration::from_secs(60), |frame| match frame
                {
                    Server::Discovered {
                        scope, rows: page, ..
                    } => {
                        rows.extend(
                            page.into_iter()
                                .filter_map(|view| DiscoveredSession::from_view(&scope, view))
                                .filter(|session| !available_only || session.available)
                                .map(Row::from),
                        );
                        None
                    }
                    Server::DiscoveredEnd { errors, .. } => {
                        Some(Ok((std::mem::take(&mut rows), errors)))
                    }
                    Server::Error { message, .. } => Some(Err(io::Error::other(message))),
                    _ => None,
                })
            });
        }
        let (mut input, mut socket, _, _) = self.handshake()?;
        // Bound each streamed frame read so a wedged or half-open host tunnel
        // cannot permanently block the background thread or stick `scanning`.
        socket.set_read_timeout(Some(Duration::from_secs(60)))?;
        socket.set_write_timeout(Some(Duration::from_secs(15)))?;
        write_frame(
            &mut socket,
            &Client::Discover {
                id: "catalog".into(),
                projects: None,
            },
        )?;
        let mut rows = Vec::new();
        loop {
            match read_frame(&mut input)? {
                Server::Discovered {
                    id,
                    scope,
                    rows: page,
                } if id == "catalog" => {
                    rows.extend(
                        page.into_iter()
                            .filter_map(|view| DiscoveredSession::from_view(&scope, view))
                            .filter(|session| !available_only || session.available)
                            .map(Row::from),
                    );
                }
                Server::DiscoveredEnd { id, errors, .. } if id == "catalog" => {
                    return Ok((rows, errors));
                }
                Server::Error { message, .. } => return Err(io::Error::other(message)),
                _ => (),
            }
        }
    }
}
/// The answer to the scratch request `id`, or None for any other frame.
fn scratch_reply(id: &str, frame: Server) -> Option<io::Result<PathBuf>> {
    match frame {
        Server::Scratch { id: reply, path } if reply == id => Some(Ok(path)),
        Server::Error {
            id: Some(reply),
            message,
        } if reply == id => Some(Err(io::Error::other(message))),
        Server::Error { id: None, message } => Some(Err(io::Error::other(message))),
        _ => None,
    }
}
/// The answer to the project edit `id`, or None for any other frame.
/// How a project edit reaches a host.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum EditPath {
    /// A signed settings request through the paired host's bridge.
    Signed,
    /// A `Client::EditProject` frame on this computer's host socket.
    Frame,
}
fn edit_reply(id: &str, frame: Server) -> Option<io::Result<crate::defined::Edited>> {
    match frame {
        Server::Projects {
            id: reply,
            projects,
            notes,
            revision,
            new_thread_route,
            ..
        } if reply == id => Some(Ok(crate::defined::Edited {
            projects,
            notes,
            revision,
            new_thread_route,
        })),
        Server::Error {
            id: Some(reply),
            message,
        } if reply == id => Some(Err(io::Error::other(message))),
        Server::Error { id: None, message } => Some(Err(io::Error::other(message))),
        _ => None,
    }
}
/// A sidebar reuses its process-list connection. Each new protocol handshake reads
/// the operator's route configuration, which an ordinary process poll does not need.
#[derive(Default)]
pub(crate) struct ProcessMonitor {
    socket: Mutex<Option<BufReader<UnixStream>>>,
}

impl ProcessMonitor {
    pub(crate) fn list(&self, link: &HostLink) -> io::Result<Vec<ProcessView>> {
        self.poll(|| match link {
            HostLink::Local => connect_existing(&Paths::discover()?),
            HostLink::Remote(_) => link.handshake().map(|(input, _, _, _)| input),
        })
    }

    #[cfg(test)]
    fn list_at(&self, paths: &Paths) -> io::Result<Vec<ProcessView>> {
        self.poll(|| connect_existing(paths))
    }
    fn poll(
        &self,
        connect: impl FnOnce() -> io::Result<BufReader<UnixStream>>,
    ) -> io::Result<Vec<ProcessView>> {
        let mut socket = self.socket.lock().unwrap();
        if let Some(mut connection) = socket.take()
            && let Ok(rows) = read_processes(&mut connection)
        {
            *socket = Some(connection);
            return Ok(rows);
        }
        // A host restart closes the old stream. Reconnect only if a host is running.
        let mut connection = connect()?;
        connection
            .get_ref()
            .set_read_timeout(Some(Duration::from_secs(15)))?;
        let rows = read_processes(&mut connection)?;
        *socket = Some(connection);
        Ok(rows)
    }
}

fn read_processes(input: &mut BufReader<UnixStream>) -> io::Result<Vec<ProcessView>> {
    let deadline = std::time::Instant::now() + Duration::from_secs(15);
    write_frame(
        input.get_mut(),
        &Client::ListProcesses {
            id: "processes".into(),
        },
    )?;
    loop {
        match read_frame_until(input, deadline)? {
            Server::Processes { id, processes } if id == "processes" => return Ok(processes),
            Server::Error { id, message } if id.as_deref().is_none_or(|i| i == "processes") => {
                return Err(io::Error::other(message));
            }
            _ => (),
        }
    }
}

/// End the live process of each thread in `scope`. Acts need a subscription to the
/// scope on the same socket, so this subscribes first, then waits for every reply.
impl HostLink {
    pub(crate) fn end_threads(
        &self,
        scope: Scope,
        threads: Vec<String>,
        force: bool,
    ) -> io::Result<()> {
        if threads.is_empty() {
            return Ok(());
        }
        let (mut input, mut socket, _, _) = self.handshake()?;
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        write_frame(
            &mut socket,
            &Client::Subscribe {
                scope: Some(scope.clone()),
                after: None,
                terminal: false,
            },
        )?;
        let nonce = getrandom::u64().map_err(io::Error::other)?;
        let mut waiting = HashSet::new();
        for (i, thread) in threads.into_iter().enumerate() {
            let id = format!("end-{nonce:016x}-{i}");
            write_frame(
                &mut socket,
                &Client::Act {
                    id: id.clone(),
                    scope: scope.clone(),
                    action: if force {
                        Action::ForceEndSession(thread)
                    } else {
                        Action::EndSession(thread)
                    },
                    approval: None,
                },
            )?;
            waiting.insert(id);
        }
        let mut failure = None;
        while !waiting.is_empty() {
            match read_frame_until(&mut input, deadline)? {
                Server::Ack { id } => {
                    waiting.remove(&id);
                }
                Server::Error {
                    id: Some(id),
                    message,
                } if waiting.remove(&id) => {
                    failure.get_or_insert(message);
                }
                Server::Error { id: None, message } => return Err(io::Error::other(message)),
                _ => (),
            }
        }
        failure.map_or(Ok(()), |message| Err(io::Error::other(message)))
    }
}
mod catalog;
mod history;
mod session_moves;
pub(crate) use catalog::{CatalogEvent, CatalogWatch};
pub(crate) use history::clean_handoff_pairings;
pub(crate) use session_moves::{MoveDestination, MovePhase, MoveStatus};

#[cfg(test)]
mod process_monitor_tests {
    use super::*;
    use std::os::unix::net::UnixListener;

    #[test]
    fn a_project_edit_takes_its_own_answer_and_surfaces_the_hosts_sentence() {
        let frame = |json: serde_json::Value| serde_json::from_value::<Server>(json).unwrap();
        let ours = frame(
            serde_json::json!({"type":"projects","id":"e1","project":"p1",
            "projects":[{"id":"p1","name":"OX","folders":["/w/ox"]}]}),
        );
        assert_eq!(
            edit_reply("e1", ours).unwrap().unwrap().projects[0].id,
            "p1"
        );
        let repaired = frame(
            serde_json::json!({"type":"projects","id":"r1","projects":[],
            "notes":["Kept the old file as projects.json.broken."]}),
        );
        let repaired = edit_reply("r1", repaired).unwrap().unwrap();
        assert_eq!(
            repaired.notes,
            ["Kept the old file as projects.json.broken."]
        );
        assert_eq!(repaired.revision, None);
        let counted =
            frame(serde_json::json!({"type":"projects","id":"e3","projects":[],"revision":9}));
        assert_eq!(
            edit_reply("e3", counted).unwrap().unwrap().revision,
            Some(9)
        );
        let defaulted = frame(
            serde_json::json!({"type":"projects","id":"e4","projects":[],
            "revision":10,"new_thread_route":{"runtime":"codex","billing":"subscription"}}),
        );
        assert_eq!(
            edit_reply("e4", defaulted)
                .unwrap()
                .unwrap()
                .new_thread_route,
            Some(ox_desk_core::store::Route::CODEX_SUBSCRIPTION)
        );
        let other = frame(serde_json::json!({"type":"projects","id":"e2","projects":[]}));
        assert!(edit_reply("e1", other).is_none());
        let refused = frame(serde_json::json!({"type":"error","id":"e1",
            "message":"/w/ox already belongs to OX. A folder can be in one project only."}));
        assert_eq!(
            edit_reply("e1", refused).unwrap().unwrap_err().to_string(),
            "/w/ox already belongs to OX. A folder can be in one project only."
        );
        let elsewhere = frame(serde_json::json!({"type":"error","id":"x","message":"no"}));
        assert!(edit_reply("e1", elsewhere).is_none());
        assert!(edit_reply("e1", frame(serde_json::json!({"type":"ack","id":"e1"}))).is_none());
        let made =
            frame(serde_json::json!({"type":"scratch","id":"s1","path":"/home/me/.ox/scratch/1"}));
        assert_eq!(
            scratch_reply("s1", made).unwrap().unwrap(),
            PathBuf::from("/home/me/.ox/scratch/1")
        );
        let refused = frame(serde_json::json!({"type":"error","id":"s1","message":"Disk full."}));
        assert_eq!(
            scratch_reply("s1", refused)
                .unwrap()
                .unwrap_err()
                .to_string(),
            "Disk full."
        );
        let other = frame(serde_json::json!({"type":"scratch","id":"s2","path":"/x"}));
        assert!(scratch_reply("s1", other).is_none());
    }

    fn snapshot_with(scope: &Scope, ask: ox_desk_core::host_protocol::AskView) -> Server {
        use ox_desk_core::host_protocol::ScopeState;
        Server::Snapshot {
            cursor: ox_desk_core::host_protocol::Cursor {
                epoch: "e".into(),
                seq: 1,
            },
            scopes: vec![ScopeState {
                scope: scope.clone(),
                connection: "ready".into(),
                capabilities: vec![],
                sessions: vec![],
                asks: vec![ask],
                transcripts: Default::default(),
                detail: serde_json::json!({}),
                synced: Default::default(),
            }],
        }
    }

    /// A token in the engine's format: 32 lowercase hexadecimal characters.
    fn live_token() -> String {
        "7a".repeat(16)
    }

    /// The alert for request 7 as the host sent it for the live token.
    fn bound_approval() -> ApprovalRef {
        ApprovalRef {
            id: ox_desk_core::runtime::RequestId::Number(7),
            decisions: ox_desk_core::asks::LockScreenDecisions {
                allow_once: 0,
                deny: 1,
            },
            reference: ox_host_web::approval_ref::ask_ref(&live_token()).unwrap(),
        }
    }

    fn approval_ask(
        thread: Option<&str>,
        lock_screen: Option<ox_desk_core::asks::LockScreenDecisions>,
    ) -> ox_desk_core::host_protocol::AskView {
        ox_desk_core::host_protocol::AskView {
            changes: Vec::new(),
            command: None,
            id: ox_desk_core::runtime::RequestId::Number(7),
            token: live_token(),
            thread: thread.map(str::to_owned),
            turn: None,
            item: None,
            choice_details: vec![],
            title: "Run".into(),
            detail: String::new(),
            choices: vec!["Allow once".into(), "Deny".into()],
            questions: vec![],
            held_for_parent: false,
            lock_screen,
            secret: None,
        }
    }

    /// Drive `answer_on` against a fake host that sends `snapshot` for the
    /// subscription, and answers the act (if any) with `reply`. Returns the
    /// result and every frame the host received.
    fn answer_against(
        snapshot: Server,
        approval: &ApprovalRef,
        reply: &'static str,
        button: crate::app::notifications::Button,
    ) -> (io::Result<()>, Vec<serde_json::Value>) {
        use std::io::{BufRead as _, Write as _};
        let scope = Scope {
            project: "/w/ox".into(),
            route: ox_desk_core::store::Route::CODEX_SUBSCRIPTION,
        };
        let (client, host) = UnixStream::pair().unwrap();
        let snapshot_line = format!("{}\n", serde_json::to_string(&snapshot).unwrap());
        let served = thread::spawn(move || {
            let mut host = host;
            let mut frames = Vec::new();
            // Read until the client closes its end, which ends the exchange.
            for line in BufReader::new(host.try_clone().unwrap()).lines() {
                let frame: serde_json::Value = serde_json::from_str(&line.unwrap()).unwrap();
                let first = frames.is_empty();
                let is_act = frame["type"] == "act";
                frames.push(frame);
                if first {
                    host.write_all(snapshot_line.as_bytes()).unwrap();
                }
                if is_act {
                    // Subscription traffic and another request's reply come first.
                    host.write_all(b"{\"type\":\"ack\",\"id\":\"someone-else\"}\n")
                        .unwrap();
                    host.write_all(reply.as_bytes()).unwrap();
                }
            }
            frames
        });
        let result = {
            let mut socket = client.try_clone().unwrap();
            answer_on(
                &mut BufReader::new(client),
                &mut socket,
                "alert-1",
                scope,
                approval,
                "t",
                button,
            )
        };
        (result, served.join().unwrap())
    }

    #[test]
    fn an_alert_answer_sends_one_tokened_decision_from_the_snapshot_of_its_own_request() {
        use crate::app::notifications::Button;
        let scope = Scope {
            project: "/w/ox".into(),
            route: ox_desk_core::store::Route::CODEX_SUBSCRIPTION,
        };
        // The pair is the host's, not the alert's: allow once is index 1 here.
        let pair = ox_desk_core::asks::LockScreenDecisions {
            allow_once: 1,
            deny: 0,
        };
        let ok = "{\"type\":\"ack\",\"id\":\"alert-1\"}\n";
        let snapshot = snapshot_with(&scope, approval_ask(Some("t"), Some(pair)));
        let (sent, frames) = answer_against(snapshot, &bound_approval(), ok, Button::Allow);
        sent.unwrap();
        let [subscribe, act] = frames.as_slice() else {
            panic!("expected subscribe and act, got {frames:?}");
        };
        assert_eq!(subscribe["type"], "subscribe");
        assert_eq!(subscribe["scope"]["project"], "/w/ox");
        assert_eq!(act["type"], "act");
        assert_eq!(act["id"], "alert-1");
        assert_eq!(act["scope"]["project"], "/w/ox");
        assert_eq!(act["approval"], live_token());
        assert_eq!(act["action"], serde_json::json!({"answer_ask":[7,1]}));

        let deny = snapshot_with(&scope, approval_ask(Some("t"), Some(pair)));
        let (sent, frames) = answer_against(deny, &bound_approval(), ok, Button::Deny);
        sent.unwrap();
        assert_eq!(frames[1]["action"], serde_json::json!({"answer_ask":[7,0]}));

        let refused = "{\"type\":\"error\",\"id\":\"alert-1\",\"message\":\"Approval was already resolved or belongs to an earlier runtime\"}\n";
        let (refused, _) = answer_against(
            snapshot_with(&scope, approval_ask(Some("t"), Some(pair))),
            &bound_approval(),
            refused,
            Button::Allow,
        );
        assert_eq!(
            refused.unwrap_err().to_string(),
            "Approval was already resolved or belongs to an earlier runtime"
        );
    }

    #[test]
    fn an_alert_answer_sends_nothing_unless_the_snapshot_holds_its_exact_request() {
        use crate::app::notifications::Button;
        let scope = Scope {
            project: "/w/ox".into(),
            route: ox_desk_core::store::Route::CODEX_SUBSCRIPTION,
        };
        let pair = ox_desk_core::asks::LockScreenDecisions {
            allow_once: 0,
            deny: 1,
        };
        let cases = [
            (
                "the ask is absent",
                snapshot_with(&scope, {
                    let mut ask = approval_ask(Some("t"), Some(pair));
                    ask.id = ox_desk_core::runtime::RequestId::Number(8);
                    ask
                }),
            ),
            (
                "the ask belongs to another thread",
                snapshot_with(&scope, approval_ask(Some("other"), Some(pair))),
            ),
            (
                "the ask has no pair",
                snapshot_with(&scope, approval_ask(Some("t"), None)),
            ),
            (
                "the pair does not fit the choices",
                snapshot_with(&scope, {
                    let mut ask = approval_ask(Some("t"), Some(pair));
                    ask.choices.push("Cancel".into());
                    ask
                }),
            ),
            (
                "the scope is missing",
                Server::Snapshot {
                    cursor: ox_desk_core::host_protocol::Cursor {
                        epoch: "e".into(),
                        seq: 1,
                    },
                    scopes: vec![],
                },
            ),
        ];
        for (case, snapshot) in cases {
            let (sent, frames) = answer_against(snapshot, &bound_approval(), "", Button::Allow);
            assert!(sent.is_err(), "{case}");
            assert_eq!(frames.len(), 1, "{case}: only the subscription is sent");
            assert_eq!(frames[0]["type"], "subscribe", "{case}");
        }
    }

    #[test]
    fn an_alert_for_an_earlier_generation_of_the_same_request_sends_nothing() {
        use crate::app::notifications::Button;
        let scope = Scope {
            project: "/w/ox".into(),
            route: ox_desk_core::store::Route::CODEX_SUBSCRIPTION,
        };
        let pair = ox_desk_core::asks::LockScreenDecisions {
            allow_once: 0,
            deny: 1,
        };
        // Request 7 was resolved and asked again on the same thread: a new token.
        let mut replacement = approval_ask(Some("t"), Some(pair));
        replacement.token = "8b".repeat(16);
        let snapshot = snapshot_with(&scope, replacement);
        let (sent, frames) = answer_against(
            snapshot,
            &bound_approval(),
            "{\"type\":\"ack\",\"id\":\"alert-1\"}\n",
            Button::Allow,
        );
        assert_eq!(
            sent.unwrap_err().to_string(),
            "This approval is no longer waiting."
        );
        assert_eq!(frames.len(), 1, "only the subscription is sent: {frames:?}");
        assert_eq!(frames[0]["type"], "subscribe");
    }

    #[test]
    fn a_paired_host_gets_signed_project_edits_and_this_computer_the_frame() {
        assert_eq!(HostLink::Local.edit_path(), EditPath::Frame);
        let paired: super::super::hosts::SavedHost = serde_json::from_value(serde_json::json!({
            "id": "0123abcd-0123-4abc-8def-0123456789ab",
            "name": "Studio",
            "origin": "iroh://5f0c3b7a9e2d4c6f8a1b3d5e7f9a2c4e6b8d0f1a3c5e7092b4d6f8a0c2e4f6a8",
            "key_id": "fixture",
            "storage": "Keychain"
        }))
        .unwrap();
        assert_eq!(HostLink::Remote(paired).edit_path(), EditPath::Signed);
    }

    #[test]
    fn the_desktop_declares_itself_only_to_a_host_that_negotiates_it() {
        let mut out = Vec::new();
        declare_surface(&mut out, &["snapshot".into()]).unwrap();
        assert!(out.is_empty(), "an older host would reject the frame");
        declare_surface(&mut out, &[ox_desk_core::surface::CAPABILITY.into()]).unwrap();
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "{\"type\":\"surface\",\"surface\":\"desktop\"}\n"
        );
    }

    #[test]
    fn a_host_older_than_grouped_routes_is_reported_as_older() {
        let (client, mut host) = UnixStream::pair().unwrap();
        let peer = thread::spawn(move || {
            let mut line = String::new();
            BufReader::new(host.try_clone().unwrap())
                .read_line(&mut line)
                .unwrap();
            // The previous protocol sent each route in full.
            writeln!(
                host,
                r#"{{"type":"hello","version":7,"capabilities":[],"routes":[{{"runtime":"codex","billing":"subscription"}}],"projects":[]}}"#
            )
            .unwrap();
        });
        let error = handshake_stream(client, None).expect_err("refused");
        assert_eq!(error.kind(), io::ErrorKind::Unsupported);
        assert!(
            error
                .to_string()
                .contains(ox_desk_core::host_protocol::route_sets::OLDER_HOST),
            "{error}"
        );
        peer.join().unwrap();
    }

    #[test]
    fn adjacent_releases_exchange_hello_then_session_frames_on_the_selected_protocol() {
        // The oldest accepted release returned no stable ID. A future release
        // selects our maximum and may advertise new capabilities and metadata.
        let hosts = [
            (
                None,
                serde_json::json!({"version":"0.1", "epoch":"old"}),
                vec!["snapshot"],
            ),
            (
                Some("no-offer"),
                serde_json::json!({"version":"skipped","epoch":"middle","id":"no-offer"}),
                vec!["snapshot", "unknown"],
            ),
            (
                Some("stable-id"),
                serde_json::json!({"version":"next", "epoch":"new", "id":"stable-id", "load":0.5}),
                vec!["snapshot", "future_feature", "client_capabilities"],
            ),
        ];
        for (id, info, caps) in hosts {
            let (client, mut host) = UnixStream::pair().unwrap();
            let peer = thread::spawn(move || {
                let mut input = BufReader::new(host.try_clone().unwrap());
                let read = |input: &mut BufReader<UnixStream>| {
                    let mut line = String::new();
                    input.read_line(&mut line).unwrap();
                    serde_json::from_str::<Client>(&line).unwrap()
                };
                // Freeze the v12 wire shape independently of today's Client.
                let mut first = String::new();
                input.read_line(&mut first).unwrap();
                assert_eq!(
                    serde_json::from_str::<serde_json::Value>(&first).unwrap(),
                    serde_json::json!({"type":"hello","version":VERSION})
                );
                let version = VERSION;
                let maximum = if id.is_some() {
                    VERSION + 1
                } else {
                    ox_desk_core::host_protocol::MIN_VERSION
                };
                writeln!(
                    host,
                    "{}",
                    serde_json::json!({"type":"hello", "version":maximum.min(version),
                    "routes":{"aliases":[],"runtimes":[]}, "projects":[], "capabilities":caps,"host":info})
                )
                .unwrap();
                if caps.contains(&"client_capabilities") {
                    assert!(
                        matches!(read(&mut input),Client::Capabilities {capabilities} if capabilities.contains("merge_patch"))
                    );
                }
                assert!(matches!(
                    read(&mut input),
                    Client::Subscribe {
                        scope: None,
                        terminal: false,
                        ..
                    }
                ));
                writeln!(host, "{}", serde_json::json!({"type":"snapshot","cursor":{"epoch":"e","seq":0},"scopes":[]})).unwrap();
            });
            let ((mut input, mut out, _, _), _) = handshake_stream(client, id).unwrap();
            write_frame(
                &mut out,
                &Client::Subscribe {
                    scope: None,
                    after: None,
                    terminal: false,
                },
            )
            .unwrap();
            assert!(matches!(
                read_frame(&mut input).unwrap(),
                Server::Snapshot { .. }
            ));
            peer.join().unwrap();
        }
    }

    #[test]
    fn a_host_on_an_older_protocol_is_named_for_restart() {
        let (client, mut host) = UnixStream::pair().unwrap();
        let old = ox_desk_core::host_protocol::MIN_VERSION - 1;
        let peer = thread::spawn(move || {
            let mut line = String::new();
            BufReader::new(host.try_clone().unwrap())
                .read_line(&mut line)
                .unwrap();
            writeln!(
                host,
                "{}",
                serde_json::json!({"type":"hello","version":old,"routes":{"aliases":[],"runtimes":[]},"projects":[],"capabilities":[]})
            )
            .unwrap();
        });
        let Err(error) = handshake_stream(client, None) else {
            panic!("an older host was accepted");
        };
        assert_eq!(error.kind(), io::ErrorKind::Unsupported);
        assert_eq!(
            error.to_string(),
            ox_desk_core::host_protocol::version_mismatch(old, VERSION)
        );
        peer.join().unwrap();
    }

    #[test]
    fn polls_reuse_the_handshake_and_reconnect_after_host_exit() {
        let root = tempfile::tempdir().unwrap();
        let paths = Paths {
            socket: root.path().join("host.sock"),
            state_dir: root.path().to_owned(),
        };
        let monitor = ProcessMonitor::default();
        let start = |polls| {
            let listener = UnixListener::bind(&paths.socket).unwrap();
            thread::spawn(move || {
                // connect_existing connects once and handshakes on that same stream.
                let (mut out, _) = listener.accept().unwrap();
                out.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
                let mut input = BufReader::new(out.try_clone().unwrap());
                let mut line = String::new();
                input.read_line(&mut line).unwrap();
                assert!(matches!(
                    serde_json::from_str(&line),
                    Ok(Client::Hello { version: VERSION })
                ));
                writeln!(
                    out,
                    r#"{{"type":"hello","version":{VERSION},"capabilities":[],"routes":{{"aliases":[],"runtimes":[]}},"projects":[]}}"#
                )
                .unwrap();
                for _ in 0..polls {
                    line.clear();
                    input.read_line(&mut line).unwrap();
                    assert!(matches!(
                        serde_json::from_str(&line),
                        Ok(Client::ListProcesses { .. })
                    ));
                    writeln!(
                        out,
                        r#"{{"type":"processes","id":"processes","processes":[]}}"#
                    )
                    .unwrap();
                }
            })
        };
        let first = start(2);
        assert!(monitor.list_at(&paths).unwrap().is_empty());
        assert!(monitor.list_at(&paths).unwrap().is_empty());
        first.join().unwrap();
        std::fs::remove_file(&paths.socket).unwrap();
        assert_eq!(
            monitor.list_at(&paths).unwrap_err().kind(),
            io::ErrorKind::NotConnected
        );
        let next = start(1);
        assert!(monitor.list_at(&paths).unwrap().is_empty());
        next.join().unwrap();
    }

    #[test]
    fn read_frame_until_enforces_cumulative_deadline_under_unrelated_frames() {
        let (client, mut server) = UnixStream::pair().unwrap();
        let peer = thread::spawn(move || {
            for i in 0..40 {
                if writeln!(server, r#"{{"type":"ack","id":"noise-{i}"}}"#).is_err() {
                    break;
                }
                thread::sleep(Duration::from_millis(15));
            }
        });
        let mut input = BufReader::new(client);
        let started = std::time::Instant::now();
        let deadline = started + Duration::from_millis(120);
        let err = loop {
            match read_frame_until(&mut input, deadline) {
                Ok(Server::Ack { id }) if id == "wanted" => panic!("unexpected wanted ack"),
                Ok(_) => continue,
                Err(err) => break err,
            }
        };
        assert!(
            matches!(
                err.kind(),
                io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
            ),
            "expected timeout, got {err:?}"
        );
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "cumulative deadline must not be extended by unrelated frames"
        );
        drop(input);
        let _ = peer.join();
    }

    #[test]
    fn read_frame_until_enforces_cumulative_deadline_across_trickled_single_frame() {
        let (client, mut server) = UnixStream::pair().unwrap();
        let peer = thread::spawn(move || {
            let chunk = br#"{"type":"ack","id":""#;
            if server.write_all(chunk).is_err() {
                return;
            }
            for _ in 0..30 {
                thread::sleep(Duration::from_millis(20));
                if server.write_all(b"a").is_err() {
                    return;
                }
            }
            let _ = server.write_all(b"\"}\n");
        });
        let mut input = BufReader::new(client);
        let started = std::time::Instant::now();
        let deadline = started + Duration::from_millis(120);
        let err = read_frame_until(&mut input, deadline).unwrap_err();
        assert!(
            matches!(
                err.kind(),
                io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
            ),
            "expected timeout on trickled single frame, got {err:?}"
        );
        assert!(
            started.elapsed() < Duration::from_millis(400),
            "trickled bytes inside a single frame must not extend the cumulative deadline (took {:?})",
            started.elapsed()
        );
        drop(input);
        let _ = peer.join();
    }

    #[test]
    fn handshake_stream_keeps_write_timeout_configured() {
        let (client, mut server) = UnixStream::pair().unwrap();
        let (done_tx, done_rx) = mpsc::channel();
        let peer = thread::spawn(move || {
            server
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut input = BufReader::new(server.try_clone().unwrap());
            let mut line = String::new();
            input.read_line(&mut line).unwrap();
            writeln!(
                server,
                r#"{{"type":"hello","version":{VERSION},"capabilities":[],"routes":{{"aliases":[],"runtimes":[]}},"projects":[]}}"#
            )
            .unwrap();
            // Keep the peer socket open until the client finishes clearing its
            // post-handshake read timeout (macOS returns EINVAL on setsockopt
            // after the peer closes).
            let _ = done_rx.recv_timeout(Duration::from_secs(5));
        });
        let ((_input, socket, _, _), _) = handshake_stream(client, None).unwrap();
        assert_eq!(
            socket.write_timeout().unwrap(),
            Some(Duration::from_secs(15))
        );
        assert_eq!(socket.read_timeout().unwrap(), None);
        let _ = done_tx.send(());
        peer.join().unwrap();
    }

    #[test]
    fn scope_reachable_from_hello_matches_listed_projects_routes_and_api() {
        let projects = vec![PathBuf::from("/work/repo")];
        let routes = vec![Route::CODEX_SUBSCRIPTION];
        let claude_subscription = Route {
            runtime: Runtime::Claude,
            billing: ox_desk_core::runtime::Billing::Subscription,
        };
        assert!(scope_reachable_from_hello(
            &projects,
            &routes,
            &Scope {
                project: PathBuf::from("/work/repo"),
                route: Route::CODEX_SUBSCRIPTION,
            }
        ));
        assert!(scope_reachable_from_hello(
            &projects,
            &routes,
            &Scope {
                project: PathBuf::from("/work/repo"),
                route: Route::codex_api("default".into()),
            }
        ));
        assert!(!scope_reachable_from_hello(
            &projects,
            &routes,
            &Scope {
                project: PathBuf::from("/work/repo"),
                route: claude_subscription,
            }
        ));
        assert!(!scope_reachable_from_hello(
            &projects,
            &routes,
            &Scope {
                project: PathBuf::from("/work/unlisted"),
                route: Route::CODEX_SUBSCRIPTION,
            }
        ));
    }

    #[test]
    fn remote_run_project_action_never_auto_retries_after_dropped_or_timed_out_reply() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let project = PathBuf::from("/work/repo");
        for drop_connection in [true, false] {
            let pool = read_link::Pool::<RemoteHello>::new();
            let action_executions = Arc::new(AtomicUsize::new(0));
            let opened = Arc::new(AtomicUsize::new(0));
            let proj_for_open = project.clone();
            let exec_for_open = Arc::clone(&action_executions);
            let opened_for_open = Arc::clone(&opened);

            let open = move || {
                let conn_num = opened_for_open.fetch_add(1, Ordering::SeqCst) + 1;
                let exec = Arc::clone(&exec_for_open);
                let proj = proj_for_open.clone();
                let (client, host_sock) = UnixStream::pair().unwrap();
                thread::spawn(move || {
                    let input = BufReader::new(host_sock.try_clone().unwrap());
                    let mut out = host_sock;
                    for line in input.lines() {
                        let Ok(line) = line else { break };
                        let Ok(frame) = serde_json::from_str::<Client>(&line) else {
                            continue;
                        };
                        match frame {
                            Client::Worktrees { id, .. } => {
                                let mut buf = serde_json::to_vec(&Server::Worktrees {
                                    id,
                                    worktrees: Vec::new(),
                                })
                                .unwrap();
                                buf.push(b'\n');
                                let _ = out.write_all(&buf);
                            }
                            Client::RunProjectAction { id, action, .. } => {
                                exec.fetch_add(1, Ordering::SeqCst);
                                if conn_num == 1 {
                                    if drop_connection {
                                        let _ = out.shutdown(Shutdown::Both);
                                        break;
                                    }
                                    // Otherwise stay silent so the client times out!
                                    continue;
                                }
                                let mut buf = serde_json::to_vec(&Server::ProjectActionResult {
                                    id,
                                    project: proj.clone(),
                                    action,
                                    outcome:
                                        ox_desk_core::host_protocol::ProjectActionOutcome::Completed {
                                            exit_code: Some(0),
                                            output: None,
                                            host: None,
                                            duration_ms: 1,
                                        },
                                })
                                .unwrap();
                                buf.push(b'\n');
                                let _ = out.write_all(&buf);
                            }
                            _ => {}
                        }
                    }
                });
                let input = BufReader::new(client.try_clone().unwrap());
                ReadLink::start(
                    client,
                    input,
                    RemoteHello {
                        caps: vec![ox_desk_core::host_protocol::PROJECT_ACTIONS_CAPABILITY.into()],
                        projects: vec![proj_for_open.clone()],
                    },
                )
            };

            // Warm the pooled link first so `RunProjectAction` executes on a reused (`!fresh`) link.
            run_remote_project_on_pool(&pool, "paired-host", &project, true, &open, |link| {
                link.request(
                    &Client::Worktrees {
                        id: "warm".into(),
                        project: project.clone(),
                    },
                    "warm",
                    |frame| match frame {
                        Server::Worktrees { .. } => Some(Ok(())),
                        _ => None,
                    },
                )
            })
            .unwrap();
            assert_eq!(opened.load(Ordering::SeqCst), 1);

            let err = run_remote_project_action_on_pool(
                &pool,
                "paired-host",
                &open,
                project.clone(),
                None,
                "migrate".into(),
                false,
                None,
                Duration::from_millis(120),
            )
            .unwrap_err();

            assert_eq!(
                action_executions.load(Ordering::SeqCst),
                1,
                "RunProjectAction must NEVER auto-retry after lost reply (drop_connection={drop_connection})"
            );
            assert_eq!(opened.load(Ordering::SeqCst), 1);
            assert!(
                err.to_string().contains("uncertain"),
                "expected explicit uncertain-outcome error, got: {err}"
            );
        }
    }
}
