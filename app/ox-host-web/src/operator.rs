//! Separate authenticated operator transport. Runtime and agent links cannot receive PTY input.
use super::{App, DENY, ErrCode, Proof, device, remote_settings};
use crate::bridge;
use axum::{
    extract::{
        State, WebSocketUpgrade,
        ws::{Message, WebSocket},
    },
    http::{HeaderMap, StatusCode},
    response::Response,
};
use ox_desk_core::host_protocol::{Client, Server, VERSION};
use ox_pty::{
    Agent, MouseAction, MouseButton, MouseEvent, MouseModifiers, MousePosition, PtyInput,
    ScrollOutcome, Terminal, TerminalCommand, TerminalOptions, TerminalTheme,
};
use serde::Deserialize;
use std::{
    path::{Path, PathBuf},
    sync::{Arc, atomic::Ordering},
    time::Duration,
};
use tokio::{io::BufReader, net::UnixStream, sync::watch, time::timeout};

#[path = "operator_effects.rs"]
mod effects;
#[path = "operator_logins.rs"]
mod logins;
#[path = "operator_sessions.rs"]
mod sessions;
pub(crate) use sessions::Registry;
use sessions::Session;

pub(super) async fn upgrade(
    State(app): State<App>,
    h: HeaderMap,
    ws: WebSocketUpgrade,
) -> Result<Response, ErrCode> {
    let id = device(&app, &h)?;
    if app.state.lock().unwrap().terminal_generation(&id).is_none() {
        return Err(DENY);
    }
    let slot = app
        .slots
        .clone()
        .try_acquire_owned()
        .map_err(|_| StatusCode::TOO_MANY_REQUESTS)?;
    Ok(ws
        .max_message_size(MAX_FRAME_BYTES)
        .max_frame_size(MAX_FRAME_BYTES)
        .on_upgrade(move |socket| async move {
            let _slot = slot;
            operator(app, id, socket).await;
        }))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Open {
    proof: Proof,
    request: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    #[serde(default)]
    protocols: Offers,
    #[serde(rename = "version")]
    _legacy_version: Option<u16>,
    preset: Preset,
    project: Option<PathBuf>,
    scope: Option<ox_desk_core::host_protocol::Scope>,
    thread: Option<String>,
    session: Option<String>,
    ask: Option<ox_desk_core::runtime::RequestId>,
    token: Option<String>,
}
#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum Preset {
    Shell,
    ShellFrom,
    List,
    Attach,
    Close,
    CodexLogin,
    ClaudeLogin,
    AntigravityLogin,
    NativeSession,
    ReviewedApproval,
}
use crate::terminal_protocol::{
    ClientTheme, Control, Input, MAX_FRAME_BYTES, MAX_KEY_BYTES, MAX_OUTPUT_BYTES, Offers, Pointer,
    PointerAction, PointerButton, ReplaceOutcome, TerminalNotice, TerminalSession, TerminalTarget,
    antigravity_login_url, clamp_size, claude_login_url, scroll_allowed,
};
enum Transport {
    Paired(WebSocket),
    Local(tokio_tungstenite::WebSocketStream<UnixStream>),
}

impl Transport {
    async fn recv(&mut self) -> Option<Message> {
        match self {
            Self::Paired(ws) => ws.recv().await?.ok(),
            Self::Local(ws) => {
                use futures_util::StreamExt;
                use tokio_tungstenite::tungstenite::Message as Local;
                match ws.next().await?.ok()? {
                    Local::Text(text) => Some(Message::Text(text.as_str().to_owned().into())),
                    Local::Ping(_) | Local::Pong(_) => Some(Message::Pong(Default::default())),
                    _ => None,
                }
            }
        }
    }

    async fn send(&mut self, control: Control) -> bool {
        let Ok(text) = serde_json::to_string(&control) else {
            return false;
        };
        self.send_message(Message::Text(text.into())).await
    }

    async fn send_error(&mut self, error: &str) -> bool {
        self.send(Control::Error {
            error: error.to_owned(),
        })
        .await
    }

    async fn send_message(&mut self, message: Message) -> bool {
        matches!(
            timeout(Duration::from_secs(3), async {
                match self {
                    Self::Paired(ws) => ws.send(message).await.is_ok(),
                    Self::Local(ws) => {
                        use futures_util::SinkExt;
                        use tokio_tungstenite::tungstenite::Message as Local;
                        let frame = match message {
                            Message::Text(text) => Local::text(text.as_str()),
                            Message::Binary(bytes) => Local::binary(bytes),
                            _ => return false,
                        };
                        ws.send(frame).await.is_ok()
                    }
                }
            })
            .await,
            Ok(true)
        )
    }
}

fn theme(client: ClientTheme) -> TerminalTheme {
    TerminalTheme {
        foreground: Some(client.foreground),
        background: Some(client.background),
        cursor: Some(client.cursor),
        palette: Some(client.palette()),
    }
}

fn pointer(event: Pointer, (rows, cols): (u16, u16)) -> MouseEvent {
    MouseEvent {
        action: match event.action {
            PointerAction::Press => MouseAction::Press,
            PointerAction::Release => MouseAction::Release,
            PointerAction::Motion => MouseAction::Motion,
        },
        button: event.button.map(|button| match button {
            PointerButton::Left => MouseButton::Left,
            PointerButton::Middle => MouseButton::Middle,
            PointerButton::Right => MouseButton::Right,
        }),
        position: MousePosition {
            x: f32::from(event.column.min(cols.saturating_sub(1))) + 0.5,
            y: f32::from(event.row.min(rows.saturating_sub(1))) + 0.5,
            cell_size: [1, 1],
        },
        modifiers: MouseModifiers {
            shift: event.shift,
            control: event.control,
            alt: event.alt,
            platform: event.platform,
        },
        any_button_pressed: event.pressed,
    }
}

type Grant = Option<(String, u64)>;

fn allowed(app: &App, grant: &Grant) -> bool {
    grant.as_ref().is_none_or(|(id, generation)| {
        app.state.lock().unwrap().terminal_generation(id) == Some(*generation)
    })
}

/// The stock Claude Code login prints the page on its own line, or after a
/// short "visit:" prefix. Capture the complete line so terminal wrapping
/// cannot hand the phone a truncated OAuth address.
fn claude_login_line(line: &str) -> bool {
    claude_login_url(line).is_some()
}

async fn project(app: &App, requested: Option<&Path>, local: bool) -> Option<PathBuf> {
    let Some(path) = requested else {
        return std::env::home_dir().filter(|p| p.is_absolute() && p.is_dir());
    };
    if !path.is_absolute() {
        return None;
    }
    let path = path.canonicalize().ok()?;
    if !path.is_dir() {
        return None;
    }
    if local {
        return Some(path);
    }
    let mut conn = bridge::connect(&app.host).await.ok()?;
    bridge::write(&mut conn, &Client::Hello { version: VERSION })
        .await
        .ok()?;
    let line = bridge::line(&mut BufReader::new(conn), &mut vec![])
        .await
        .ok()?;
    let Server::Hello { projects, .. } = serde_json::from_slice(&line).ok()? else {
        return None;
    };
    // A session started in a project can work in one of its subdirectories,
    // and its conversation terminal opens there.
    (projects.iter().any(|project| path.starts_with(project))
        || app
            .discovered
            .lock()
            .unwrap()
            .iter()
            .any(|s| path.starts_with(&s.project)))
    .then_some(path)
}
async fn operator(app: App, id: String, mut ws: WebSocket) {
    let Ok(Some(Ok(Message::Text(raw)))) = timeout(Duration::from_secs(5), ws.recv()).await else {
        return;
    };
    let Ok(open) = serde_json::from_str::<Open>(&raw) else {
        return;
    };
    let Ok(request) = serde_json::from_str::<Request>(&open.request) else {
        return;
    };
    let generation = app.state.lock().unwrap().prove_terminal(
        &id,
        &open.proof.nonce,
        &open.proof.signature,
        &open.request,
    );
    if let Some(generation) = generation {
        serve(app, Some((id, generation)), Transport::Paired(ws), request).await;
    }
}

pub(super) async fn local(app: App, stream: UnixStream, buffered: Vec<u8>, request: String) {
    use tokio_tungstenite::tungstenite::protocol::{Role, WebSocketConfig};
    let Ok(_slot) = app.slots.clone().try_acquire_owned() else {
        return;
    };
    let Ok(request) = serde_json::from_str::<Request>(&request) else {
        return;
    };
    // The private admin socket already verified the peer uid. Its first line
    // carries the request, and subsequent bytes use ordinary WebSocket frames.
    let socket = tokio_tungstenite::WebSocketStream::from_partially_read(
        stream,
        buffered,
        Role::Server,
        Some(
            WebSocketConfig::default()
                .max_message_size(Some(MAX_FRAME_BYTES))
                .max_frame_size(Some(MAX_FRAME_BYTES)),
        ),
    )
    .await;
    serve(app, None, Transport::Local(socket), request).await;
}

async fn serve(app: App, grant: Grant, mut ws: Transport, request: Request) {
    let mut revoked = app.state.lock().unwrap().changed.subscribe();
    if !allowed(&app, &grant) {
        return;
    }
    let Some(selected) = request.protocols.select() else {
        ws.send_error("This device and host have no common terminal protocol. Update OX on both.")
            .await;
        return;
    };
    if !ws
        .send(Control::Selected {
            version: selected.version,
            capability: selected.capability.into(),
            features: crate::terminal_protocol::HOST_FEATURES
                .iter()
                .map(|feature| (*feature).to_owned())
                .collect(),
        })
        .await
    {
        return;
    }
    if !matches!(request.preset, Preset::ReviewedApproval)
        && (request.ask.is_some() || request.token.is_some())
    {
        return;
    }
    if matches!(
        request.preset,
        Preset::List | Preset::Attach | Preset::Close
    ) {
        manage(&app, &grant, &mut ws, request, &mut revoked).await;
        return;
    }
    let Some(mut activity) = crate::host_updates::TERMINALS.enter_starting() else {
        ws.send_error("The host is restarting to update. Reopen the terminal after it reconnects.")
            .await;
        return;
    };
    if request.session.is_some() && !matches!(request.preset, Preset::ShellFrom) {
        return;
    }
    let mut target = match request.preset {
        Preset::Shell | Preset::ShellFrom => Some(TerminalTarget::HostShell),
        Preset::NativeSession => request
            .scope
            .clone()
            .zip(request.thread.clone())
            .map(|(scope, thread)| TerminalTarget::NativeSession { scope, thread }),
        _ => None,
    };
    let interactive_shell = matches!(request.preset, Preset::Shell | Preset::ShellFrom);
    let agent = match &target {
        Some(TerminalTarget::NativeSession { scope, .. }) => correctable(scope.route.runtime),
        _ => None,
    };
    let mut lease = None;
    let mut approval = None;
    let login_matcher = match request.preset {
        Preset::AntigravityLogin => {
            Some(Box::new(|line: &str| antigravity_login_url(line).is_some()) as ox_pty::LineMatcher)
        }
        Preset::ClaudeLogin => Some(Box::new(claude_login_line) as ox_pty::LineMatcher),
        _ => None,
    };
    let (cwd, mut cmd) = match request.preset {
        Preset::ShellFrom => {
            if request.project.is_some() || request.scope.is_some() || request.thread.is_some() {
                return;
            }
            let Some(source) = request
                .session
                .as_deref()
                .and_then(|id| app.terminals.get(id))
                .and_then(|session| session.info())
            else {
                ws.send_error("That terminal has ended or its directory is unavailable.")
                    .await;
                return;
            };
            if let TerminalTarget::ProjectShell { project } = source.target {
                target = Some(TerminalTarget::ProjectShell {
                    project: project.or_else(|| Some(source.cwd.clone())),
                });
            }
            (
                source.working_directory.unwrap_or(source.cwd),
                TerminalCommand::shell(),
            )
        }
        Preset::ReviewedApproval => {
            use crate::admin::DeviceClass;
            let (Some((device, _)), Some(scope), Some(thread), Some(ask), Some(token), None) = (
                &grant,
                request.scope,
                request.thread,
                request.ask,
                request.token,
                request.project,
            ) else {
                ws.send_error("This command needs a paired approval on its execution host.")
                    .await;
                return;
            };
            if !matches!(
                app.state.lock().unwrap().device_class(device),
                Some(DeviceClass::Phone | DeviceClass::Desktop)
            ) {
                return;
            }
            match timeout(
                Duration::from_secs(8),
                super::operator_approval::Approval::preview(&app, scope, thread, ask, token),
            )
            .await
            {
                Ok(Ok((claim, cwd, command))) => {
                    approval = Some(claim);
                    (cwd, command)
                }
                _ => {
                    ws.send_error("This command approval changed or is unavailable on this host.")
                        .await;
                    return;
                }
            }
        }
        Preset::NativeSession => {
            let (Some(scope), Some(thread), None) =
                (request.scope, request.thread, request.project)
            else {
                return;
            };
            let cwd = scope.project.clone();
            match timeout(
                Duration::from_secs(8),
                super::operator_handoff::Lease::preview(&app, scope, thread),
            )
            .await
            {
                Ok(Ok((session, cmd))) => {
                    lease = Some(session);
                    (cwd, cmd)
                }
                _ => {
                    ws.send_error("Open an idle parent session before handing it to the terminal.")
                        .await;
                    return;
                }
            }
        }
        mode => {
            let shell = matches!(mode, Preset::Shell);
            if request.scope.is_some()
                || request.thread.is_some()
                || (!shell && request.project.is_some())
            {
                return;
            }
            let Ok(Some(cwd)) = timeout(
                Duration::from_secs(4),
                project(&app, request.project.as_deref(), grant.is_none()),
            )
            .await
            else {
                ws.send_error(if request.project.is_some() {
                    "Choose an available project on the host."
                } else {
                    "The host home directory is unavailable."
                })
                .await;
                return;
            };
            let cmd = if shell {
                if request.project.is_some() {
                    target = Some(TerminalTarget::ProjectShell {
                        project: Some(cwd.clone()),
                    });
                }
                TerminalCommand::shell()
            } else if matches!(mode, Preset::AntigravityLogin) {
                TerminalCommand {
                    program: "agy".into(),
                    args: vec!["acp".into(), "--login".into()],
                }
            } else {
                let Ok(binary) = remote_settings::binary() else {
                    return;
                };
                TerminalCommand {
                    program: binary,
                    args: if matches!(mode, Preset::CodexLogin) {
                        vec!["login", "chatgpt", "--device-auth"]
                    } else {
                        vec!["login", "claude"]
                    }
                    .into_iter()
                    .map(Into::into)
                    .collect(),
                }
            };
            (cwd, cmd)
        }
    };
    if cmd.resolve().is_err() {
        ws.send_error("The terminal program could not be found on this host.")
            .await;
        return;
    }
    let keep_login = grant.is_some()
        && request.protocols.keep_login
        && matches!(
            request.preset,
            Preset::CodexLogin | Preset::ClaudeLogin | Preset::AntigravityLogin
        );
    let confirm_terminal_start = app.state.lock().unwrap().confirm_terminal_start();
    let review_required = approval.is_some()
        || (grant.is_some() && (confirm_terminal_start || !request.protocols.immediate_start));
    if review_required {
        let Ok(preview) = cmd.preview() else {
            ws.send_error("The host could not prepare a terminal preview.")
                .await;
            return;
        };
        if !allowed(&app, &grant)
            || !ws
                .send(Control::Review {
                    review: preview,
                    cwd: cwd.clone(),
                    cancels_turn: approval
                        .as_ref()
                        .is_some_and(|approval| approval.cancels_turn),
                })
                .await
        {
            return;
        }
        let review_timeout = tokio::time::sleep(Duration::from_secs(120));
        tokio::pin!(review_timeout);
        loop {
            if !allowed(&app, &grant) {
                return;
            }
            tokio::select! {biased;
                _=revoked.changed()=>continue,
                _=&mut review_timeout=>{ws.send_error("Terminal review expired. Open the terminal again.").await;return;},
                update = async {
                    match approval.as_mut() {
                        Some(claim) => claim.receive_preview_update().await,
                        None => std::future::pending().await,
                    }
                } => {
                    if update.is_err() {
                        ws.send_error("This command approval changed or is unavailable on this host.").await;
                        return;
                    }
                },
                msg=ws.recv()=>match msg{
                    Some(Message::Ping(_) | Message::Pong(_))=>continue,
                    Some(Message::Text(s)) if matches!(serde_json::from_str::<Input>(&s),Ok(Input::Run))=>break,
                    _=>return
                }
            }
        }
    }
    if !allowed(&app, &grant) {
        return;
    }
    if let Some(session) = &mut lease {
        // If authorization or the connection disappears while native releases the thread,
        // the private lease returns it to the host without starting a terminal process.
        let acquire = timeout(Duration::from_secs(20), session.acquire());
        tokio::pin!(acquire);
        loop {
            if !allowed(&app, &grant) {
                return;
            }
            tokio::select! {biased;
                _=revoked.changed()=>continue,
                msg=ws.recv()=>match msg {
                    Some(Message::Ping(_) | Message::Pong(_))=>continue,
                    _=>return,
                },
                result=&mut acquire=>{
                    if !matches!(result,Ok(Ok(()))){ws.send_error("Native session handoff was refused.").await;return;}
                    break;
                }
            }
        }
    }
    if let Some(approval) = approval {
        let claim = timeout(Duration::from_secs(8), approval.decline());
        tokio::pin!(claim);
        loop {
            if !allowed(&app, &grant) {
                return;
            }
            tokio::select! { biased;
                _ = revoked.changed() => continue,
                msg = ws.recv() => match msg {
                    Some(Message::Ping(_) | Message::Pong(_)) => continue,
                    _ => return,
                },
                result = &mut claim => {
                    if !matches!(result, Ok(Ok(()))) {
                        ws.send_error("The approval could not be transferred. The terminal command did not run.").await;
                        return;
                    }
                    break;
                }
            }
        }
    }
    let check = app.clone();
    let launch_grant = grant.clone();
    let check: ox_pty::Check = Box::new(move || {
        allowed(&check, &launch_grant)
            .then_some(())
            .ok_or_else(|| "Terminal access was disabled.".into())
    });
    let info = target.map(|target| TerminalSession {
        id: crate::state::random(),
        cwd: cwd.clone(),
        target,
        title: None,
        working_directory: None,
    });
    let active_effects = effects::Effects::default();
    let attachment =
        active_effects.launch_attachment(grant.as_ref().map(|(device, _)| device.as_str()));
    let notices = attachment.subscribe();
    let (hooks, effects) = effects::hooks(&active_effects);
    let started = Terminal::start_with_options(
        cwd,
        cmd,
        check,
        (24, 80),
        TerminalOptions {
            theme: request.protocols.theme.map(theme).unwrap_or_default(),
            hooks,
            line_matcher: login_matcher,
            interactive_shell,
            output: None,
            agent,
        },
    );
    let Ok((pty, screen, events)) = started else {
        ws.send_error("The host could not start the terminal process.")
            .await;
        return;
    };
    pty.observe_echo();
    if let Some(lease) = &mut lease {
        lease.process(screen.clone(), events.clone());
    }
    let probe = pty.activity_probe();
    activity.attach(Arc::new(move || {
        probe.is_busy(std::time::Duration::from_secs(15))
    }));
    let session = app.terminals.publish(
        Session::new(info, pty, screen, active_effects),
        events,
        lease,
        activity,
    );
    let active_effects = session.effects.clone();
    let effects_app = app.clone();
    // The PTY keeps the effect queue open, so the loop must not keep the
    // session alive.
    let replies = Arc::downgrade(&session);
    let _effects = tokio::spawn(async move {
        active_effects
            .watch(&effects_app, effects, |bytes| {
                let session = replies.upgrade();
                async move {
                    if let Some(session) = session {
                        send_unprompted(&session, bytes).await;
                    }
                }
            })
            .await;
    });
    if keep_login {
        let login = app.terminals.logins.keep(&grant, session);
        attach_login(&app, &grant, &mut ws, login, attachment, &mut revoked).await;
        return;
    }
    attach(
        &app,
        &grant,
        &mut ws,
        &session,
        attachment,
        notices,
        None,
        &mut revoked,
    )
    .await;
    if session.info.is_none() {
        // Login and reviewed commands remain bound to their original connection.
        session.close();
    }
}

impl From<ox_pty::ReplaceOutcome> for ReplaceOutcome {
    fn from(outcome: ox_pty::ReplaceOutcome) -> Self {
        match outcome {
            ox_pty::ReplaceOutcome::Applied => Self::Applied,
            ox_pty::ReplaceOutcome::Unconfirmed => Self::Unconfirmed,
            ox_pty::ReplaceOutcome::Refused(reason) => Self::Refused {
                reason: reason.as_str().into(),
            },
        }
    }
}

/// The agents whose prompt takes a corrected word. Each one needs a passing
/// `app/tests/stock_terminal_replace.py` for the client releases CI runs.
fn correctable(runtime: ox_desk_core::runtime::Runtime) -> Option<Agent> {
    use ox_desk_core::runtime::Runtime;
    match runtime {
        Runtime::Claude => Some(Agent::Claude),
        Runtime::Codex => Some(Agent::Codex),
        Runtime::OpenCode => Some(Agent::OpenCode),
        Runtime::Antigravity | Runtime::Oxa => None,
    }
}

fn encode_key(
    screen: &mut ox_pty::Screen,
    event: &crate::terminal_protocol::TerminalKey,
) -> Option<Vec<u8>> {
    let bytes = screen
        .encode_key(ox_pty::KeyEvent {
            key: &event.name,
            utf8: event.text.as_deref(),
            shift: event.shift,
            control: event.control,
            alt: event.alt,
            platform: false,
            repeat: event.repeat,
        })
        .ok()?;
    Some(if event.additional_presses == 0 {
        bytes
    } else {
        bytes.repeat(usize::from(event.additional_presses) + 1)
    })
}

fn encode_keys(
    screen: &mut ox_pty::Screen,
    events: &[crate::terminal_protocol::TerminalKey],
) -> Option<Vec<u8>> {
    let mut output = Vec::new();
    for event in events {
        output.append(&mut encode_key(screen, event)?);
    }
    Some(output)
}

const PASTE_IDLE: Duration = Duration::from_secs(5);

async fn recover_paste(session: &Session, pty: &Terminal) -> bool {
    let recovery = session.interrupted_paste.lock().unwrap().take();
    let Some(bytes) = recovery else {
        return true;
    };
    let Some(_input_lease) = crate::host_updates::TERMINALS.try_begin_input() else {
        *session.interrupted_paste.lock().unwrap() = Some(bytes);
        return false;
    };
    if matches!(
        timeout(PASTE_IDLE, pty.send_input_async(bytes.clone())).await,
        Ok(true)
    ) {
        return true;
    }
    *session.interrupted_paste.lock().unwrap() = Some(bytes);
    false
}

/// Writes bytes no client typed, such as an expired clipboard read's reply,
/// after any paste in progress so they cannot land inside it.
async fn send_unprompted(session: &Session, bytes: Vec<u8>) {
    let _input = session.input.lock().await;
    let pty = session.pty.lock().unwrap().clone();
    if let Some(pty) = pty
        && recover_paste(session, &pty).await
        && let Some(_input_lease) = crate::host_updates::TERMINALS.try_begin_input()
    {
        let _ = timeout(PASTE_IDLE, pty.send_input_async(bytes)).await;
    }
}

/// Serve a kept sign-in on one socket, then hold it for its device.
async fn attach_login(
    app: &App,
    grant: &Grant,
    ws: &mut Transport,
    login: Arc<logins::Login>,
    attachment: effects::Attachment,
    revoked: &mut watch::Receiver<u64>,
) {
    let number = login.attached();
    let notices = attachment.subscribe();
    attach(
        app,
        grant,
        ws,
        &login.session,
        attachment,
        notices,
        Some(&login.id),
        revoked,
    )
    .await;
    app.terminals.logins.detach(app, login, number);
}

#[allow(clippy::too_many_arguments)]
async fn attach(
    app: &App,
    grant: &Grant,
    ws: &mut Transport,
    session: &Session,
    attachment: effects::Attachment,
    mut notices: tokio::sync::broadcast::Receiver<effects::Notice>,
    login: Option<&str>,
    revoked: &mut watch::Receiver<u64>,
) {
    let screen = &session.screen;
    let mut updates = session.changed.subscribe();
    // Viewports are one compressed stream for the life of this socket.
    let Ok(mut stream) = crate::stream_compression::Compressor::new() else {
        ws.send_error("The host could not start or continue this terminal.")
            .await;
        return;
    };
    let mut last = None;
    let mut sequence = 0u64;
    let mut announced_running = false;
    let mut announced_scrolled_back = false;
    let mut viewport_changed = true;
    let mut pty_closed = false;
    // Outcomes of this client's own replacements. Others never see them.
    let (replaced, mut outcomes) = tokio::sync::mpsc::unbounded_channel();
    let mut paste: Option<(
        ox_pty::Paste,
        tokio::time::Instant,
        tokio::sync::OwnedMutexGuard<()>,
    )> = None;
    loop {
        if !allowed(app, grant) {
            break;
        }
        let paste_deadline = paste.as_ref().map(|(_, deadline, _)| *deadline);
        tokio::select! {biased;
            _=revoked.changed()=>continue,
            _=async {
                if let Some(deadline) = paste_deadline {
                    tokio::time::sleep_until(deadline).await;
                } else {
                    std::future::pending::<()>().await;
                }
            }=>{
                if let Some((state, _, _guard)) = paste.take() && !state.end().is_empty() {
                    *session.interrupted_paste.lock().unwrap() = Some(state.end().to_vec());
                    let pty = session.pty.lock().unwrap().clone();
                    if let Some(pty) = pty { recover_paste(session, &pty).await; }
                }
            },
            notice=notices.recv(), if announced_running=>{
                if let Ok(notice) = notice
                    && notice.recipient.is_none_or(|recipient| recipient == attachment.id)
                    && allowed(app, grant)
                    && !ws.send(Control::Notice { notice: notice.value }).await
                {
                    break;
                }
            },
            Some((id, outcome)) = outcomes.recv() => {
                let notice = TerminalNotice::Replaced { id, outcome };
                if !ws.send(Control::Notice { notice }).await { break; }
            },
            msg=ws.recv(), if !pty_closed || (!viewport_changed && !updates.has_changed().unwrap_or(true))=>{
                let Some(msg)=msg else{break};
                if !allowed(app,grant){break;}
                match msg {
                    Message::Text(s) => {
                        if pty_closed {
                            continue;
                        }
                        let mut frame = serde_json::from_str::<Input>(&s);
                        if let Ok(Input::Scroll { rows }) = frame {
                            let (height, width) = screen.lock().unwrap().size();
                            frame = Ok(Input::ScrollAt { rows, pointer: Pointer {
                                row: height / 2, column: width / 2, ..Pointer::default()
                            } });
                        }
                        let Some(pty) = session.pty.lock().unwrap().clone() else {
                            paste = None;
                            pty_closed = true;
                            viewport_changed = true;
                            continue;
                        };
                        if matches!(frame, Ok(Input::Close)) {
                            session.close();
                            continue;
                        }
                        if !matches!(frame, Ok(Input::PasteChunk { first: false, .. }))
                            && let Some((state, _, _guard)) = paste.take()
                            && !state.end().is_empty()
                        {
                            *session.interrupted_paste.lock().unwrap() = Some(state.end().to_vec());
                        }
                        let mut input_guard = if paste.is_none() {
                            let guard = tokio::select! {
                                biased;
                                _ = revoked.changed() => continue,
                                guard = session.input.clone().lock_owned() => guard,
                            };
                            Some(guard)
                        } else {
                            None
                        };
                        if input_guard.is_some() && !recover_paste(session, &pty).await {
                            continue;
                        }
                        match &frame {
                            Ok(Input::Focus { focused: false }) => attachment.deactivate(),
                            Ok(Input::Focus { focused: true } | Input::Keys { .. } | Input::Key { .. } | Input::KeySequence { .. } | Input::Paste { .. }
                                | Input::Replace { .. } | Input::PasteChunk { first: true, .. } | Input::Mouse {
                                    pointer: Pointer { action: PointerAction::Press, .. },
                                }) => attachment.activate(),
                            _ => {}
                        }
                        let finishing_paste = matches!(frame, Ok(Input::PasteChunk { last: true, .. }));
                        let mut replacement = None;
                        let input = match frame {
                            Ok(Input::Keys { text }) if text.len() <= MAX_KEY_BYTES => PtyInput::typed(text.into_bytes()),
                            Ok(Input::Key { event }) if event.fits_frame() => {
                                let Some(bytes) = encode_key(&mut screen.lock().unwrap(), &event)
                                else { break };
                                PtyInput::typed(bytes)
                            }
                            Ok(Input::KeySequence { events }) if crate::terminal_protocol::key_sequence_fits(&events) => {
                                let Some(bytes) = encode_keys(&mut screen.lock().unwrap(), &events)
                                else { break };
                                PtyInput::typed(bytes)
                            }
                            Ok(Input::Paste { text }) if text.len() <= MAX_KEY_BYTES =>
                                PtyInput::paste(&text, screen.lock().unwrap().input_modes()),
                            Ok(Input::Replace { id, old, new, suffix }) => {
                                replacement = Some((id, old, new, suffix));
                                PtyInput::other(Vec::new())
                            }
                            Ok(Input::PasteChunk { text, first, last }) if text.len() <= MAX_KEY_BYTES => {
                                if first {
                                    paste = Some((
                                        ox_pty::Paste::new(screen.lock().unwrap().input_modes()),
                                        tokio::time::Instant::now() + PASTE_IDLE,
                                        input_guard.take().expect("first paste chunk owns session input"),
                                    ));
                                }
                                let Some((state, deadline, _)) = paste.as_mut() else { continue };
                                *deadline = tokio::time::Instant::now() + PASTE_IDLE;
                                PtyInput::other(state.chunk(&text, first, last))
                            }
                            Ok(Input::Resize { rows, cols }) => {
                                pty.resize(clamp_size(rows, cols));
                                continue;
                            }
                            Ok(Input::Resync) => {
                                last = None;
                                viewport_changed = true;
                                continue;
                            }
                            Ok(Input::ScrollAt { rows, pointer: event }) if scroll_allowed(rows) => {
                                let routed = {
                                    let mut screen = screen.lock().unwrap();
                                    let event = pointer(event, screen.size());
                                    screen.route_scroll(isize::from(rows), event.position, event.modifiers)
                                };
                                match routed {
                                    Ok(ScrollOutcome::Input(bytes)) => PtyInput::other(bytes),
                                    Ok(ScrollOutcome::Viewport) => {
                                        session.scrolled.store(true, Ordering::Relaxed);
                                        session.refresh();
                                        viewport_changed = true;
                                        continue;
                                    }
                                    Err(_) => break,
                                }
                            }
                            Ok(Input::ScrollToBottom { .. }) => {
                                if session.scrolled.swap(false, Ordering::Relaxed) {
                                    if screen.lock().unwrap().scroll_to_bottom().is_err() { break; }
                                    session.refresh();
                                    viewport_changed = true;
                                }
                                continue;
                            }
                            Ok(Input::Mouse { pointer: event }) => {
                                let mut screen = screen.lock().unwrap();
                                let event = pointer(event, screen.size());
                                let Ok(bytes) = screen.encode_mouse(event) else { break };
                                PtyInput::other(bytes)
                            }
                            Ok(Input::Focus { focused }) => {
                                let Ok(bytes) = screen.lock().unwrap().encode_focus(focused) else { break };
                                PtyInput::other(bytes)
                            }
                            Ok(Input::Theme { theme: client }) => {
                                if screen.lock().unwrap().set_theme(&theme(client)).is_err() { break; }
                                session.refresh();
                                viewport_changed = true;
                                continue;
                            }
                            Ok(Input::Find { query, backwards }) if query.len() <= MAX_KEY_BYTES => {
                                let screen = Arc::clone(screen);
                                let found = tokio::task::spawn_blocking(move || {
                                    screen
                                        .lock()
                                        .unwrap_or_else(|e| e.into_inner())
                                        .find_history(&query, backwards)
                                        .unwrap_or(false)
                                })
                                .await
                                .unwrap_or(false);
                                if found {
                                    session.scrolled.store(true, Ordering::Relaxed);
                                    session.refresh();
                                    viewport_changed = true;
                                }
                                if !ws.send(Control::Notice { notice: TerminalNotice::SearchResult { found } }).await {
                                    break;
                                }
                                continue;
                            }
                            Ok(Input::JumpPrompt { backwards }) => {
                                if screen.lock().unwrap().jump_prompt(backwards).is_err() { break; }
                                session.scrolled.store(true, Ordering::Relaxed);
                                session.refresh();
                                viewport_changed = true;
                                continue;
                            }
                            Ok(Input::CopyCommandOutput { sequence: displayed, row, column }) => {
                                let text = if displayed == sequence {
                                    session.command_output(last, row, column)
                                } else {
                                    None
                                };
                                let notice = text.filter(|text| text.len() <= (MAX_OUTPUT_BYTES - 1024) / 6)
                                    .map_or(TerminalNotice::CopyUnavailable, |text| TerminalNotice::CommandOutput { text });
                                if !ws.send(Control::Notice { notice }).await { break; }
                                continue;
                            }
                            Ok(Input::ClipboardReply { id, text }) =>
                                PtyInput::other(session.effects.clipboard_reply(attachment.id, id, text.as_deref())),
                            Ok(Input::Close) => {
                                session.close();
                                continue;
                            }
                            _ => break,
                        };
                        if input.is_empty() && replacement.is_none() {
                            if finishing_paste { paste = None; }
                            continue;
                        }
                        if session.scrolled.swap(false, Ordering::Relaxed) {
                            if screen.lock().unwrap().scroll_to_bottom().is_err() { break; }
                            session.refresh();
                            viewport_changed = true;
                        }
                        if !allowed(app, grant) { break; }
                        let Some(input_lease) = crate::host_updates::TERMINALS.try_begin_input()
                        else {
                            ws.send_error(
                                "The host is restarting to update. Reopen the terminal after it reconnects.",
                            )
                            .await;
                            break;
                        };
                        // The PTY thread decides about a replacement after this loop has
                        // moved on, so the lease goes with it: an update waits for the
                        // whole change or finds none of it.
                        let mut input_lease = Some(input_lease);
                        let input = match replacement {
                            Some((id, old, new, suffix)) => {
                                let (replaced, lease) = (replaced.clone(), input_lease.take());
                                PtyInput::replace(old, new, suffix, Box::new(move |outcome| {
                                    let _ = replaced.send((id, outcome.into()));
                                    drop(lease);
                                }))
                            }
                            None => input,
                        };
                        let revoked_access = async {
                            while allowed(app, grant) && revoked.changed().await.is_ok() {}
                        };
                        enum InputSend {
                            Sent,
                            PtyClosed,
                            Abort,
                        }
                        let send_outcome = tokio::select! {
                            biased;
                            _ = revoked_access => InputSend::Abort,
                            sent = timeout(PASTE_IDLE, pty.queue_input_async(input)) => match sent {
                                Ok(true) => InputSend::Sent,
                                Ok(false) => InputSend::PtyClosed,
                                Err(_) => InputSend::Abort,
                            },
                        };
                        match send_outcome {
                            InputSend::Sent => {}
                            InputSend::PtyClosed => {
                                // The PTY input queue closed because the process exited. Keep
                                // the loop alive so the `update` branch flushes the final
                                // viewport and `Control::Exit` instead of dropping the socket.
                                paste = None;
                                pty_closed = true;
                                viewport_changed = true;
                                continue;
                            }
                            InputSend::Abort => break,
                        }
                        if finishing_paste {
                            paste = None;
                        }
                        if let Some((_, deadline, _)) = &mut paste {
                            *deadline = tokio::time::Instant::now() + PASTE_IDLE;
                        }
                    }
                    Message::Ping(_) | Message::Pong(_)=>(),
                    _=>break
                }
            },
            update=async { viewport_changed || updates.changed().await.is_ok() }=>{
                if !update || !allowed(app,grant){break;}
                viewport_changed = false;
                let (frame, outcome) = session.viewport(&mut last, &mut sequence);
                let Some(frame) = frame else {
                    if outcome.is_some() {
                        ws.send_error("The host could not start the terminal process.").await;
                        break;
                    }
                    continue;
                };
                if !announced_running {
                    if !ws.send(Control::Running { running: true }).await { break; }
                    if let Some(info) = session.info()
                        && !ws.send(Control::Session { session: info }).await { break; }
                    if let Some(login) = login
                        && !ws.send(Control::Login { login: login.to_owned() }).await { break; }
                    announced_running = true;
                }
                // The mark stays set after scrolling back down by hand, or when
                // there was nothing to scroll, so ask the terminal itself.
                let scrolled_back = session.scrolled.load(Ordering::Relaxed)
                    && screen.lock().unwrap().scrolled_back().unwrap_or(false);
                if scrolled_back != announced_scrolled_back {
                    if !ws.send(Control::ScrolledBack { scrolled_back }).await { break; }
                    announced_scrolled_back = scrolled_back;
                }
                let frame = frame.encode();
                if frame.len() > MAX_OUTPUT_BYTES || !allowed(app, grant) {
                    break;
                }
                let Ok(frame) = stream.message_in_steps(&[&frame]).await else { break };
                if frame.len() > MAX_OUTPUT_BYTES {
                    break;
                }
                // A client stalled on a large viewport must not delay revocation.
                let revoked_access = async {
                    while allowed(app, grant) && revoked.changed().await.is_ok() {}
                };
                tokio::select! {biased;
                    _ = revoked_access => break,
                    sent = ws.send_message(Message::Binary(frame.into())) => if !sent { break; }
                }
                if let Some(result)=outcome{
                    if !allowed(app, grant) { break; }
                    match result{
                        Ok(code)=>{ws.send(Control::Exit { exit: code }).await;}
                        Err(_)=>{ws.send_error("The host could not start or continue this terminal.").await;}
                    }
                    break;
                }
            }
        }
    }
    if let Some((state, _, _guard)) = paste.take()
        && !state.end().is_empty()
    {
        *session.interrupted_paste.lock().unwrap() = Some(state.end().to_vec());
        let pty = session.pty.lock().unwrap().clone();
        if let Some(pty) = pty {
            recover_paste(session, &pty).await;
        }
    }
}

async fn manage(
    app: &App,
    grant: &Grant,
    ws: &mut Transport,
    request: Request,
    revoked: &mut watch::Receiver<u64>,
) {
    if request.project.is_some() || request.scope.is_some() || request.thread.is_some() {
        return;
    }
    match (request.preset, request.session) {
        (Preset::List, None) if allowed(app, grant) => {
            ws.send(Control::Sessions {
                sessions: app.terminals.list(),
            })
            .await;
        }
        (Preset::Attach | Preset::Close, Some(id)) if allowed(app, grant) => {
            if let Some(login) = app.terminals.logins.get(&id, grant) {
                if matches!(request.preset, Preset::Attach) {
                    let attachment = login
                        .session
                        .effects
                        .attach(grant.as_ref().map(|(device, _)| device.as_str()));
                    attach_login(app, grant, ws, login, attachment, revoked).await;
                } else {
                    app.terminals.logins.end(&login);
                    ws.send(Control::Closed { closed: true }).await;
                }
                return;
            }
            let Some(session) = app.terminals.get(&id) else {
                ws.send_error("That terminal session has ended or is unavailable.")
                    .await;
                return;
            };
            if matches!(request.preset, Preset::Attach) {
                if let Some(client_theme) = request.protocols.theme {
                    if session
                        .screen
                        .lock()
                        .unwrap()
                        .set_theme(&theme(client_theme))
                        .is_err()
                    {
                        ws.send_error("Could not apply the terminal theme.").await;
                        return;
                    }
                    session.refresh();
                }
                let attachment = session
                    .effects
                    .attach(grant.as_ref().map(|(device, _)| device.as_str()));
                let notices = attachment.subscribe();
                attach(app, grant, ws, &session, attachment, notices, None, revoked).await;
            } else {
                let mut updates = session.changed.subscribe();
                session.close();
                // Acknowledge only after the existing supervisor has reaped the process.
                while session.screen.lock().unwrap().outcome.is_none() {
                    tokio::select! { biased;
                        _ = revoked.changed() => if !allowed(app, grant) { return; },
                        result = updates.changed() => if result.is_err() { return; },
                    }
                }
                if allowed(app, grant) {
                    ws.send(Control::Closed { closed: true }).await;
                }
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::terminal_protocol::{
        Event, MAX_COLS, MAX_ROWS, OpenTerminal, VersionedOpenTerminal,
    };
    use std::sync::Mutex;
    use tokio_tungstenite::{WebSocketStream, tungstenite::protocol::Role};

    type Socket = (flume::Sender<Input>, flume::Receiver<Event>);

    #[test]
    fn clients_offer_corrections_exactly_where_the_host_takes_them() {
        for runtime in ox_desk_core::runtime::Runtime::ALL {
            assert_eq!(
                correctable(runtime).is_some(),
                crate::terminal_protocol::corrects_words(runtime),
                "{runtime:?}"
            );
        }
    }

    fn signed_grant(app: &App, request: &str) -> Grant {
        use crate::{admin, state::Purpose};
        use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD as B64};
        use p256::ecdsa::{Signature, SigningKey, signature::Signer};
        use sha2::{Digest, Sha256};

        let key = SigningKey::random(&mut p256::elliptic_curve::rand_core::OsRng);
        let public = B64.encode(key.verifying_key().to_encoded_point(false).as_bytes());
        let sign = |message: &str| {
            let signature: Signature = key.sign(message.as_bytes());
            B64.encode(signature.to_bytes())
        };
        let mut state = app.state.lock().unwrap();
        state
            .set_iroh(Some(format!("iroh://{}", "b".repeat(64))))
            .unwrap();
        let invitation = state.invite(admin::Grants::DEVICE).unwrap();
        let code = invitation.url.split_once("#pair=").unwrap().1;
        let cookie = state
            .pair(
                code,
                &public,
                &sign(code),
                "Fixture phone",
                admin::DeviceClass::Phone,
            )
            .unwrap();
        let id = state.identity(&cookie).unwrap();
        let digest = B64.encode(Sha256::digest(request.as_bytes()));
        let nonce = state.challenge(&id, Purpose::Terminal, None).unwrap();
        assert!(
            state
                .prove_terminal(&id, &nonce, &sign(&format!("{nonce}.{digest}")), request)
                .is_none()
        );
        state.terminal_grant(&id, true).unwrap();
        let nonce = state.challenge(&id, Purpose::Terminal, None).unwrap();
        let generation = state
            .prove_terminal(&id, &nonce, &sign(&format!("{nonce}.{digest}")), request)
            .unwrap();
        Some((id, generation))
    }

    async fn connect(app: &App, request: OpenTerminal) -> (Socket, tokio::task::JoinHandle<()>) {
        let (client, server) = UnixStream::pair().unwrap();
        let open = serde_json::to_string(&VersionedOpenTerminal {
            protocols: Offers::local(),
            request: request.clone(),
        })
        .unwrap();
        let task = if matches!(request, OpenTerminal::Shell { .. }) {
            tokio::spawn(local(app.clone(), server, Vec::new(), open))
        } else {
            let grant = signed_grant(app, &open);
            let ws = WebSocketStream::from_raw_socket(server, Role::Server, None).await;
            tokio::spawn(serve(
                app.clone(),
                grant,
                Transport::Local(ws),
                serde_json::from_str(&open).unwrap(),
            ))
        };
        (
            crate::client::terminal_channels(
                WebSocketStream::from_raw_socket(client, Role::Client, None).await,
            ),
            task,
        )
    }

    async fn event(socket: &mut Socket) -> Event {
        let event = timeout(Duration::from_secs(5), socket.1.recv_async())
            .await
            .unwrap()
            .unwrap();
        if let Event::Error { error } = &event {
            panic!("{error}");
        }
        event
    }

    async fn keys(socket: &mut Socket, text: &str) {
        socket
            .0
            .send_async(Input::Keys { text: text.into() })
            .await
            .unwrap();
    }

    async fn session(socket: &mut Socket) -> TerminalSession {
        loop {
            if let Event::Session { session } = event(socket).await {
                return session;
            }
        }
    }

    async fn list(app: &App) -> Vec<TerminalSession> {
        let (mut socket, task) = connect(app, OpenTerminal::List).await;
        let Event::Sessions { sessions } = event(&mut socket).await else {
            panic!("expected terminal list");
        };
        task.await.unwrap();
        sessions
    }

    async fn wait_for_line(socket: &mut Socket, line: &str) {
        loop {
            if let Event::Viewport(frame) = event(socket).await
                && frame
                    .grid
                    .contents()
                    .lines()
                    .any(|row| row.trim_end() == line)
            {
                return;
            }
        }
    }

    pub(super) fn app() -> (tempfile::TempDir, PathBuf, App) {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().canonicalize().unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
        let app = App {
            state: Arc::new(Mutex::new(crate::state::State::load(&path).unwrap())),
            host: Arc::new(path.join("unused.sock")),
            inventory: Default::default(),
            slots: Arc::new(tokio::sync::Semaphore::new(4)),
            jobs: None,
            moves: None,
            discovered: Default::default(),
            push_relay: None,
            terminals: Registry::default(),
            shells: Default::default(),
        };
        (directory, path, app)
    }

    #[tokio::test]
    async fn large_terminal_paste_has_one_bracket_pair_over_the_operator_socket() {
        let (_directory, project, app) = app();
        let (mut socket, _task) = connect(
            &app,
            OpenTerminal::Shell {
                project: project.clone(),
            },
        )
        .await;
        session(&mut socket).await;
        let paste = ["a".repeat(3500), "b".repeat(3500), "c".repeat(3500)].join("\n");
        let wrapped = format!("\x1b[200~{paste}\x1b[201~");
        // A line-oriented reader exercises the OS's canonical input buffer,
        // whose limits differ across platforms. Read the application bytes.
        keys(
            &mut socket,
            &format!(
                concat!(
                    r"stty -icanon -echo min 1 time 0; printf '\033[?2004hPASTE_READY\n'; ",
                    r"dd bs=1 count={} of=.paste-capture 2>/dev/null && printf 'PASTE_DONE\n'",
                    "\r"
                ),
                wrapped.len()
            ),
        )
        .await;
        loop {
            if let Event::Viewport(view) = event(&mut socket).await
                && view
                    .grid
                    .contents()
                    .lines()
                    .any(|row| row.trim_end() == "PASTE_READY")
                && view.grid.presentation.bracketed_paste
            {
                break;
            }
        }
        socket
            .0
            .send_async(Input::Paste { text: paste })
            .await
            .unwrap();
        wait_for_line(&mut socket, "PASTE_DONE").await;
        assert_eq!(
            std::fs::read(project.join(".paste-capture")).unwrap(),
            wrapped.as_bytes(),
        );
    }

    /// A session whose program stands in for Claude Code's prompt.
    fn agent_session(app: &App, project: PathBuf, script: &str) -> TerminalSession {
        let info = TerminalSession {
            id: crate::state::random(),
            cwd: project.clone(),
            target: TerminalTarget::HostShell,
            title: None,
            working_directory: None,
        };
        let (pty, screen, events) = Terminal::start_with_options(
            project,
            TerminalCommand {
                program: "/bin/sh".into(),
                args: vec!["-c".into(), script.into()],
            },
            Box::new(|| Ok(())),
            (24, 80),
            TerminalOptions {
                agent: Some(Agent::Claude),
                ..Default::default()
            },
        )
        .unwrap();
        let activity = crate::host_updates::TERMINALS.enter_starting().unwrap();
        app.terminals.publish(
            Session::new(Some(info.clone()), pty, screen, effects::Effects::default()),
            events,
            None,
            activity,
        );
        info
    }

    #[tokio::test]
    async fn only_the_client_that_asked_hears_what_became_of_a_replacement() {
        let (_directory, project, app) = app();
        // The word is on the screen from the start, so only the order of
        // the input decides, not how fast this machine is.
        let info = agent_session(
            &app,
            project.clone(),
            "stty raw -echo; printf '\\033[?2004h\\342\\235\\257 fix teh'; \
             dd bs=1 count=26 of=read 2>/dev/null; printf '\\rx\\r\\342\\235\\257 fix the '; \
             dd bs=1 count=1 of=after 2>/dev/null; printf DONE; cat",
        );
        timeout(Duration::from_secs(5), async {
            while app
                .terminals
                .get(&info.id)
                .is_none_or(|s| !s.contains("fix teh"))
            {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
        let attach = OpenTerminal::Attach {
            session: info.id.clone(),
        };
        let (mut asking, _first) = connect(&app, attach.clone()).await;
        let (mut watching, _second) = connect(&app, attach).await;
        session(&mut asking).await;
        session(&mut watching).await;
        // One client types and the other corrects: they share the record.
        keys(&mut watching, "fix teh").await;
        let typed = async {
            while std::fs::read(project.join("read")).unwrap_or_default() != b"fix teh" {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        timeout(Duration::from_secs(5), typed).await.unwrap();
        let replace = |id, new: &str| Input::Replace {
            id,
            old: "teh".into(),
            new: new.into(),
            suffix: "".into(),
        };
        // Out of bounds, so nothing is written.
        for (id, new) in [(7, ""), (8, "the ")] {
            asking.0.send_async(replace(id, new)).await.unwrap();
        }
        keys(&mut asking, "x").await;
        let mut answers = Vec::new();
        while answers.len() < 2 {
            if let Event::Notice {
                notice: TerminalNotice::Replaced { id, outcome },
            } = event(&mut asking).await
            {
                answers.push((id, outcome));
            }
        }
        let refused = ReplaceOutcome::Refused {
            reason: "bounds".into(),
        };
        assert_eq!(answers[0], (7, refused));
        assert_eq!(answers[1].0, 8);
        // A slow machine can show the new word after the hold.
        assert!(matches!(
            answers[1].1,
            ReplaceOutcome::Applied | ReplaceOutcome::Unconfirmed
        ));
        // The other client saw the change and no answer.
        loop {
            match event(&mut watching).await {
                Event::Viewport(frame) if frame.grid.contents().contains("DONE") => break,
                Event::Notice {
                    notice: TerminalNotice::Replaced { .. },
                } => panic!("the answer reached another client"),
                _ => {}
            }
        }
        assert_eq!(
            std::fs::read_to_string(project.join("read")).unwrap(),
            "fix teh\u{7f}\u{7f}\u{7f}\x1b[200~the \x1b[201~"
        );
        assert_eq!(std::fs::read(project.join("after")).unwrap(), b"x");
        app.terminals.get(&info.id).unwrap().close();
    }

    #[tokio::test]
    async fn shell_from_keeps_its_project_after_changing_directory() {
        let (_directory, path, app) = app();
        let project = OpenTerminal::Shell {
            project: path.clone(),
        };
        let (mut first, _task) = connect(&app, project.clone()).await;
        let original = session(&mut first).await;
        let subdirectory = path.join("nested");
        std::fs::create_dir(&subdirectory).unwrap();
        keys(
            &mut first,
            concat!(
                r#"cd nested && printf '\033]7;file://localhost%s\007' "$PWD""#,
                "\r"
            ),
        )
        .await;
        timeout(Duration::from_secs(5), async {
            let original = app.terminals.get(&original.id).unwrap();
            while original.info().unwrap().working_directory.as_ref() != Some(&subdirectory) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        let (mut second, _task) = connect(
            &app,
            OpenTerminal::ShellFrom {
                session: original.id,
            },
        )
        .await;
        let second = session(&mut second).await;
        assert_eq!(second.cwd, subdirectory);
        assert!(second.matches(&project));
        assert!(
            list(&app)
                .await
                .iter()
                .any(|session| { session.id == second.id && session.matches(&project) })
        );
    }

    #[tokio::test]
    async fn persistent_terminal_keeps_pty_and_snapshot_until_close_or_exit() {
        let (_directory, path, app) = app();
        let project = OpenTerminal::Shell {
            project: path.clone(),
        };
        let (mut first, first_task) = connect(&app, project.clone()).await;
        let original = session(&mut first).await;
        assert_eq!(original.cwd, path);
        assert!(original.matches(&project));
        keys(&mut first,
            "stty -echo; export OX_TERMINAL_FIXTURE=continuity; printf '%s\\n' READY; while [ ! -f release ]; do sleep 0.05; done; printf 'DETACHED-%s\\n' \"$OX_TERMINAL_FIXTURE\"\r"
        ).await;
        wait_for_line(&mut first, "READY").await;
        drop(first);
        timeout(Duration::from_secs(5), first_task)
            .await
            .unwrap()
            .unwrap();
        std::fs::write(path.join("release"), "").unwrap();
        let listed = list(&app).await;
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id, original.id);
        assert_eq!(listed[0].cwd, original.cwd);
        let detached = app.terminals.get(&original.id).unwrap();
        timeout(Duration::from_secs(5), async {
            let mut updates = detached.changed.subscribe();
            while !detached.contains("DETACHED-continuity") {
                updates.changed().await.unwrap();
            }
        })
        .await
        .unwrap();

        let (mut resumed, _task) = connect(
            &app,
            OpenTerminal::Attach {
                session: original.id.clone(),
            },
        )
        .await;
        assert_eq!(session(&mut resumed).await.id, original.id);
        let Event::Viewport(snapshot) = event(&mut resumed).await else {
            panic!("expected a snapshot on reattach");
        };
        assert!(snapshot.grid.contents().contains("DETACHED-continuity"));
        keys(
            &mut resumed,
            "printf 'RESUMED-%s\\n' \"$OX_TERMINAL_FIXTURE\"; exit 7\r",
        )
        .await;
        let mut saw_resumed = false;
        loop {
            match event(&mut resumed).await {
                Event::Viewport(frame) => {
                    saw_resumed |= frame.grid.contents().contains("RESUMED-continuity");
                }
                Event::Exit { exit } => {
                    assert_eq!(exit, Some(7));
                    break;
                }
                _ => {}
            }
        }
        assert!(saw_resumed);
        assert!(list(&app).await.is_empty());

        let (mut active, active_task) = connect(&app, project.clone()).await;
        let second = session(&mut active).await;
        drop(active);
        active_task.await.unwrap();
        let (mut closer, _task) = connect(&app, OpenTerminal::Close { session: second.id }).await;
        assert!(matches!(
            event(&mut closer).await,
            Event::Closed { closed: true }
        ));
        assert!(list(&app).await.is_empty());

        let (mut active, _task) = connect(&app, project).await;
        session(&mut active).await;
        active.0.send_async(Input::Close).await.unwrap();
        while !matches!(event(&mut active).await, Event::Exit { .. }) {}
        assert!(list(&app).await.is_empty());
    }

    async fn connect_paired_with_offers(
        app: &App,
        request: OpenTerminal,
        protocols: Offers,
    ) -> (Socket, tokio::task::JoinHandle<()>) {
        let (client, server) = UnixStream::pair().unwrap();
        let open = serde_json::to_string(&VersionedOpenTerminal { protocols, request }).unwrap();
        let grant = signed_grant(app, &open);
        let ws = WebSocketStream::from_raw_socket(server, Role::Server, None).await;
        let task = tokio::spawn(serve(
            app.clone(),
            grant,
            Transport::Local(ws),
            serde_json::from_str(&open).unwrap(),
        ));
        (
            crate::client::terminal_channels(
                WebSocketStream::from_raw_socket(client, Role::Client, None).await,
            ),
            task,
        )
    }

    async fn connect_paired(
        app: &App,
        request: OpenTerminal,
    ) -> (Socket, tokio::task::JoinHandle<()>) {
        connect_paired_with_offers(app, request, Offers::local()).await
    }

    #[tokio::test]
    async fn paired_terminal_starts_immediately_by_default_and_reviews_when_opted_in() {
        let (_directory, path, app) = app();
        // Make project known to the paired operator check via `discovered`.
        app.discovered
            .lock()
            .unwrap()
            .insert(ox_desk_core::host_protocol::Scope {
                project: path.clone(),
                route: ox_desk_core::runtime::Route::CODEX_SUBSCRIPTION,
            });
        // Need a tiny fake host socket returning Hello so `project(...)` accepts the discovered path.
        let listener = tokio::net::UnixListener::bind(app.host.as_ref()).unwrap();
        let project_for_hello = path.clone();
        let host_task = tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let project = project_for_hello.clone();
                tokio::spawn(async move {
                    let mut reader = BufReader::new(&mut stream);
                    let mut line = Vec::new();
                    if bridge::line(&mut reader, &mut line).await.is_ok() {
                        let hello = Server::Hello {
                            version: VERSION,
                            projects: vec![project],
                            routes: vec![],
                            capabilities: vec![],
                            host: None,
                        };
                        let _ = bridge::write(&mut stream, &hello).await;
                    }
                });
            }
        });

        // A session can work in a subdirectory of its project, and its
        // conversation shell opens there. A directory outside is refused.
        let inside = path.join("nested");
        std::fs::create_dir(&inside).unwrap();
        let (mut nested, nested_task) = connect_paired(
            &app,
            OpenTerminal::Shell {
                project: inside.clone(),
            },
        )
        .await;
        let (mut session, mut running) = (None, false);
        while session.is_none() || !running {
            match event(&mut nested).await {
                Event::Session { session: opened } => session = Some(opened),
                Event::Running { running: true } => running = true,
                Event::Error { error } => panic!("a project subdirectory was refused: {error}"),
                _ => {}
            }
        }
        assert_eq!(session.unwrap().cwd, inside.canonicalize().unwrap());
        nested.0.send_async(Input::Close).await.unwrap();
        while !matches!(event(&mut nested).await, Event::Exit { .. }) {}
        let _ = nested_task.await;
        let outside = tempfile::tempdir().unwrap();
        let (refused, refused_task) = connect_paired(
            &app,
            OpenTerminal::Shell {
                project: outside.path().to_owned(),
            },
        )
        .await;
        let refusal = timeout(Duration::from_secs(5), refused.1.recv_async())
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(refusal, Event::Error { .. }));
        let _ = refused_task.await;

        // Default: `confirm_terminal_start == false` -> starts immediately with no `Event::Review`.
        assert!(!app.state.lock().unwrap().confirm_terminal_start());
        let (mut instant, instant_task) = connect_paired(
            &app,
            OpenTerminal::Shell {
                project: path.clone(),
            },
        )
        .await;
        loop {
            match event(&mut instant).await {
                Event::Review { .. } => {
                    panic!("default confirm_terminal_start=false must not block on review")
                }
                Event::Running { running: true } => break,
                _ => {}
            }
        }
        instant.0.send_async(Input::Close).await.unwrap();
        while !matches!(event(&mut instant).await, Event::Exit { .. }) {}
        let _ = instant_task.await;

        // Opt-in: `confirm_terminal_start == true` -> sends `Event::Review` and waits for `Input::Run`.
        app.state
            .lock()
            .unwrap()
            .set_confirm_terminal_start(true)
            .unwrap();
        let (mut reviewed, reviewed_task) =
            connect_paired(&app, OpenTerminal::Shell { project: path }).await;
        let first = event(&mut reviewed).await;
        assert!(
            matches!(first, Event::Review { .. }),
            "expected Event::Review when confirm_terminal_start=true"
        );
        reviewed.0.send_async(Input::Run).await.unwrap();
        loop {
            if matches!(event(&mut reviewed).await, Event::Running { running: true }) {
                break;
            }
        }
        reviewed.0.send_async(Input::Close).await.unwrap();
        while !matches!(event(&mut reviewed).await, Event::Exit { .. }) {}
        let _ = reviewed_task.await;
        host_task.abort();
    }

    #[tokio::test]
    async fn older_client_without_immediate_start_still_receives_review_when_confirmation_is_off() {
        let (_directory, path, app) = app();
        assert!(!app.state.lock().unwrap().confirm_terminal_start());
        let listener = tokio::net::UnixListener::bind(app.host.as_ref()).unwrap();
        let project_for_hello = path.clone();
        let host_task = tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let project = project_for_hello.clone();
                tokio::spawn(async move {
                    let mut reader = BufReader::new(&mut stream);
                    let mut line = Vec::new();
                    if bridge::line(&mut reader, &mut line).await.is_ok() {
                        let hello = Server::Hello {
                            version: VERSION,
                            projects: vec![project],
                            routes: vec![],
                            capabilities: vec![],
                            host: None,
                        };
                        let _ = bridge::write(&mut stream, &hello).await;
                    }
                });
            }
        });

        // An older paired client omits `immediate_start` (`false`) and must still
        // receive `Event::Review` before `Event::Running` even when host confirmation is off.
        let older_offers = Offers {
            immediate_start: false,
            ..Offers::local()
        };
        let (mut older, older_task) = connect_paired_with_offers(
            &app,
            OpenTerminal::Shell {
                project: path.clone(),
            },
            older_offers,
        )
        .await;
        let first = event(&mut older).await;
        assert!(
            matches!(first, Event::Review { .. }),
            "older client without immediate_start must still receive Event::Review"
        );
        older.0.send_async(Input::Run).await.unwrap();
        loop {
            if matches!(event(&mut older).await, Event::Running { running: true }) {
                break;
            }
        }
        older.0.send_async(Input::Close).await.unwrap();
        while !matches!(event(&mut older).await, Event::Exit { .. }) {}
        let _ = older_task.await;

        // A new paired client advertises `immediate_start: true` and skips `Event::Review`.
        let (mut newer, newer_task) = connect_paired_with_offers(
            &app,
            OpenTerminal::Shell { project: path },
            Offers::local(),
        )
        .await;
        loop {
            match event(&mut newer).await {
                Event::Review { .. } => {
                    panic!("new client with immediate_start=true must not block on Event::Review")
                }
                Event::Running { running: true } => break,
                _ => {}
            }
        }
        newer.0.send_async(Input::Close).await.unwrap();
        while !matches!(event(&mut newer).await, Event::Exit { .. }) {}
        let _ = newer_task.await;
        host_task.abort();
    }

    #[tokio::test]
    async fn oversized_and_undersized_resize_clamps_without_closing_terminal() {
        let (_directory, path, app) = app();
        let (mut socket, _task) = connect(&app, OpenTerminal::Shell { project: path }).await;
        session(&mut socket).await;
        // Send both oversized and undersized resize frames; neither may close the WS/PTY.
        socket
            .0
            .send_async(Input::Resize {
                rows: MAX_ROWS + 250,
                cols: MAX_COLS + 500,
            })
            .await
            .unwrap();
        socket
            .0
            .send_async(Input::Resize { rows: 1, cols: 2 })
            .await
            .unwrap();
        keys(&mut socket, "printf 'STILL_ALIVE\\n'; exit 0\r").await;
        wait_for_line(&mut socket, "STILL_ALIVE").await;
        while !matches!(event(&mut socket).await, Event::Exit { exit: Some(0) }) {}
    }

    /// One signed request from a device the test already paired.
    async fn connect_as(app: &App, grant: &Grant, request: OpenTerminal) -> Socket {
        let (client, server) = UnixStream::pair().unwrap();
        let open = serde_json::to_string(&VersionedOpenTerminal {
            protocols: Offers {
                keep_login: true,
                ..Offers::local()
            },
            request,
        })
        .unwrap();
        let ws = WebSocketStream::from_raw_socket(server, Role::Server, None).await;
        tokio::spawn(serve(
            app.clone(),
            grant.clone(),
            Transport::Local(ws),
            serde_json::from_str(&open).unwrap(),
        ));
        crate::client::terminal_channels_for(
            WebSocketStream::from_raw_socket(client, Role::Client, None).await,
            true,
        )
    }

    /// A shell script standing in for a provider's sign-in command.
    fn keep_script(
        app: &App,
        owner: &Grant,
        path: &std::path::Path,
        script: &str,
    ) -> Arc<logins::Login> {
        let effects = effects::Effects::default();
        let (pty, screen, events) = Terminal::start(
            path.into(),
            TerminalCommand {
                program: "/bin/sh".into(),
                args: vec!["-c".into(), script.into()],
            },
            Box::new(|| Ok(())),
            (24, 80),
        )
        .unwrap();
        let activity = crate::host_updates::TERMINALS.enter_starting().unwrap();
        let session = app.terminals.publish(
            Session::new(None, pty, screen, effects),
            events,
            None,
            activity,
        );
        app.terminals.logins.keep(owner, session)
    }

    #[tokio::test]
    async fn returning_to_a_login_survives_a_connection_that_drops_before_it_shows() {
        let (_directory, path, app) = app();
        let phone = signed_grant(&app, "phone");
        let login = keep_script(&app, &phone, &path, "echo OPEN_THE_PAGE; read code");
        // The socket upgraded, then dropped before the host's first frame.
        let (client, server) = UnixStream::pair().unwrap();
        let dropped = crate::client::terminal_channels_for(
            WebSocketStream::from_raw_socket(client, Role::Client, None).await,
            true,
        );
        drop(server);
        assert!(
            timeout(Duration::from_secs(5), dropped.1.recv_async())
                .await
                .unwrap()
                .is_err(),
            "a lost connection is not the host's refusal"
        );
        let mut again = connect_as(
            &app,
            &phone,
            OpenTerminal::Attach {
                session: login.id.clone(),
            },
        )
        .await;
        wait_for_line(&mut again, "OPEN_THE_PAGE").await;
    }

    #[tokio::test]
    async fn leaving_before_the_login_has_its_id_still_ends_it() {
        let (_directory, path, app) = app();
        let phone = signed_grant(&app, "phone");
        let login = keep_script(&app, &phone, &path, "read code");
        let (input, events) = connect_as(
            &app,
            &phone,
            OpenTerminal::Attach {
                session: login.id.clone(),
            },
        )
        .await;
        // Nothing the host sent has been read, so the client has no ID.
        crate::client::Operator::with_review(input, events, true)
            .end()
            .await;
        assert!(login.session.pty.lock().unwrap().is_none());
    }

    #[tokio::test]
    async fn a_kept_login_is_there_again_for_its_own_device() {
        let (_directory, path, app) = app();
        let phone = signed_grant(&app, "phone");
        let start = |script: &str| keep_script(&app, &phone, &path, script);
        let login = start("echo OPEN_THE_PAGE; read code; echo SIGNED_IN_$code");
        let attach = || OpenTerminal::Attach {
            session: login.id.clone(),
        };

        let mut first = connect_as(&app, &phone, attach()).await;
        loop {
            if let Event::Login { login: id } = event(&mut first).await {
                assert_eq!(id, login.id);
                break;
            }
        }
        wait_for_line(&mut first, "OPEN_THE_PAGE").await;
        // The shells other devices can open do not include a sign-in.
        assert!(list(&app).await.is_empty());
        drop(first);

        let stranger = signed_grant(&app, "stranger");
        let refused = connect_as(&app, &stranger, attach()).await;
        assert!(matches!(
            timeout(Duration::from_secs(5), refused.1.recv_async())
                .await
                .unwrap(),
            Ok(Event::Error { .. })
        ));

        // The page is still on the screen, and the prompt still takes the code.
        let mut again = connect_as(&app, &phone, attach()).await;
        wait_for_line(&mut again, "OPEN_THE_PAGE").await;
        keys(&mut again, "42\r").await;
        wait_for_line(&mut again, "SIGNED_IN_42").await;
        while !matches!(event(&mut again).await, Event::Exit { exit: Some(0) }) {}

        // The provider can finish while the phone is away. Its result waits.
        let mut late = connect_as(&app, &phone, attach()).await;
        while !matches!(event(&mut late).await, Event::Exit { exit: Some(0) }) {}

        // Cancelling away from the screen ends the process.
        let cancelled = start("read code");
        let mut close = connect_as(
            &app,
            &phone,
            OpenTerminal::Close {
                session: cancelled.id.clone(),
            },
        )
        .await;
        assert!(matches!(
            event(&mut close).await,
            Event::Closed { closed: true }
        ));
        assert!(app.terminals.logins.get(&cancelled.id, &phone).is_none());
        assert!(cancelled.session.pty.lock().unwrap().is_none());
    }

    #[tokio::test]
    async fn trailing_input_after_pty_exit_still_delivers_final_viewport_and_exit() {
        let (_directory, path, app) = app();
        let active_effects = effects::Effects::default();
        let attachment = active_effects.launch_attachment(None);
        let notices = attachment.subscribe();
        let (hooks, _effects) = effects::hooks(&active_effects);
        let (pty, screen, events) = Terminal::start_with_options(
            path,
            TerminalCommand {
                program: "/bin/sh".into(),
                args: vec!["-c".into(), "printf 'FINAL_LINE\\n'; exit 7".into()],
            },
            Box::new(|| Ok(())),
            (24, 80),
            TerminalOptions {
                hooks,
                ..TerminalOptions::default()
            },
        )
        .unwrap();
        let session = Arc::new(Session::new(None, pty, screen, active_effects));
        // Wait for the process to exit and its PTY input receiver to close while
        // keeping `session.pty` populated, then publish the final viewport/outcome.
        while events.recv_async().await.is_ok() {
            let _ = session.refresh();
        }
        assert!(session.refresh(), "session must carry exit outcome");
        let pty_handle = session.pty.lock().unwrap().clone().unwrap();
        assert!(
            !pty_handle.send_input_async(b"probe".to_vec()).await,
            "PTY input queue must already be closed"
        );

        let (client, server) = UnixStream::pair().unwrap();
        let mut client_ws = WebSocketStream::from_raw_socket(client, Role::Client, None).await;
        let server_ws = WebSocketStream::from_raw_socket(server, Role::Server, None).await;
        // Pre-buffer trailing input on the client socket before `attach()` runs so
        // the biased `select!` processes `ws.recv()` first and hits `PtyClosed`.
        use futures_util::{SinkExt as _, StreamExt as _};
        use tokio_tungstenite::tungstenite::Message as ClientMsg;
        let trailing = serde_json::to_string(&Input::Keys {
            text: "late-keystroke".into(),
        })
        .unwrap();
        client_ws
            .send(ClientMsg::text(trailing.clone()))
            .await
            .unwrap();
        client_ws.send(ClientMsg::text(trailing)).await.unwrap();

        let mut revoked = app.state.lock().unwrap().changed.subscribe();
        let mut transport = Transport::Local(server_ws);
        let serve_task = tokio::spawn({
            let app = app.clone();
            let session = Arc::clone(&session);
            async move {
                attach(
                    &app,
                    &None,
                    &mut transport,
                    &session,
                    attachment,
                    notices,
                    None,
                    &mut revoked,
                )
                .await;
            }
        });

        let mut saw_running = false;
        let mut saw_binary_viewport = false;
        let mut saw_exit = None;
        while let Ok(Some(Ok(msg))) = timeout(Duration::from_secs(5), client_ws.next()).await {
            match msg {
                ClientMsg::Binary(_) => saw_binary_viewport = true,
                ClientMsg::Text(text) => {
                    if let Ok(control) = serde_json::from_str::<Control>(&text) {
                        match control {
                            Control::Running { running: true } => saw_running = true,
                            Control::Exit { exit } => {
                                saw_exit = Some(exit);
                                break;
                            }
                            Control::Error { error } => panic!("unexpected error: {error}"),
                            _ => {}
                        }
                    }
                }
                ClientMsg::Close(_) => break,
                _ => {}
            }
        }
        serve_task.await.unwrap();
        assert!(saw_running, "client must receive Control::Running");
        assert!(
            saw_binary_viewport,
            "client must receive the final viewport frame before Control::Exit"
        );
        assert_eq!(
            saw_exit,
            Some(Some(7)),
            "client must receive Control::Exit(7) instead of abrupt disconnect"
        );
    }
}
