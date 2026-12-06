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
use ox_pty::{Terminal, TerminalCommand};
use serde::Deserialize;
use std::{
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::{io::BufReader, time::timeout};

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
    // Pre-negotiation clients can still receive an update error after proof
    // verification. Codec selection uses the advertised offers.
    #[serde(rename = "version")]
    _version: Option<u16>,
    #[serde(default)]
    protocols: Offers,
    preset: Preset,
    project: Option<PathBuf>,
    scope: Option<ox_desk_core::host_protocol::Scope>,
    thread: Option<String>,
}
#[derive(Deserialize)]
#[serde(rename_all = "kebab-case")]
enum Preset {
    Shell,
    CodexLogin,
    ClaudeLogin,
    AntigravityLogin,
    NativeSession,
}
use crate::terminal_protocol::{
    Control, Input, MAX_FRAME_BYTES, MAX_KEY_BYTES, MAX_OUTPUT_BYTES, Offers, WireViewport,
    antigravity_login_url, claude_login_url, scroll_allowed, size_allowed,
};
async fn send(ws: &mut WebSocket, control: Control) -> bool {
    let Ok(text) = serde_json::to_string(&control) else {
        return false;
    };
    send_message(ws, Message::Text(text.into())).await
}

async fn send_error(ws: &mut WebSocket, error: &str) -> bool {
    send(
        ws,
        Control::Error {
            error: error.into(),
        },
    )
    .await
}

async fn send_message(ws: &mut WebSocket, message: Message) -> bool {
    matches!(
        timeout(Duration::from_secs(3), ws.send(message)).await,
        Ok(Ok(()))
    )
}
fn allowed(app: &App, id: &str, generation: u64) -> bool {
    app.state.lock().unwrap().terminal_generation(id) == Some(generation)
}

/// The stock Claude Code login prints the page on its own line, or after a
/// short "visit:" prefix. Capture the complete line so terminal wrapping
/// cannot hand the phone a truncated OAuth address.
fn claude_login_line(line: &str) -> bool {
    claude_login_url(line).is_some()
}

async fn project(app: &App, requested: Option<&Path>) -> Option<PathBuf> {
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
    (projects.contains(&path)
        || app
            .discovered
            .lock()
            .unwrap()
            .iter()
            .any(|s| s.project == path))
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
    let (generation, mut revoked) = {
        let mut state = app.state.lock().unwrap();
        let Some(g) =
            state.prove_terminal(&id, &open.proof.nonce, &open.proof.signature, &open.request)
        else {
            return;
        };
        (g, state.changed.subscribe())
    };
    let Some(selection) = request.protocols.select() else {
        send_error(
            &mut ws,
            "This device and host have no common terminal protocol versions and capabilities. Update OX on both.",
        )
        .await;
        return;
    };
    if !allowed(&app, &id, generation)
        || !send(
            &mut ws,
            Control::Selected {
                version: selection.version,
                capability: selection.capability.into(),
            },
        )
        .await
    {
        return;
    }
    let Ok(_activity) = crate::host_updates::TERMINALS.try_read() else {
        send_error(
            &mut ws,
            "The host is restarting to update. Reopen the terminal after it reconnects.",
        )
        .await;
        return;
    };
    let interactive_shell = matches!(request.preset, Preset::Shell);
    let mut lease = None;
    let login_matcher = match request.preset {
        Preset::AntigravityLogin => {
            Some(Box::new(|line: &str| antigravity_login_url(line).is_some()) as ox_pty::LineMatcher)
        }
        Preset::ClaudeLogin => Some(Box::new(claude_login_line) as ox_pty::LineMatcher),
        _ => None,
    };
    let (cwd, mut cmd) = match request.preset {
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
                    send_error(
                        &mut ws,
                        "Open an idle parent session before handing it to the terminal.",
                    )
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
                project(&app, request.project.as_deref()),
            )
            .await
            else {
                send_error(
                    &mut ws,
                    if request.project.is_some() {
                        "Choose an available project on the host."
                    } else {
                        "The host home directory is unavailable."
                    },
                )
                .await;
                return;
            };
            let cmd = if shell {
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
        send_error(
            &mut ws,
            "The terminal program could not be found on this host.",
        )
        .await;
        return;
    }
    if !interactive_shell {
        let Ok(preview) = cmd.preview() else {
            send_error(&mut ws, "The host could not prepare a terminal preview.").await;
            return;
        };
        if !allowed(&app, &id, generation)
            || !send(
                &mut ws,
                Control::Review {
                    review: preview,
                    cwd: cwd.clone(),
                },
            )
            .await
        {
            return;
        }
        let review_timeout = tokio::time::sleep(Duration::from_secs(120));
        tokio::pin!(review_timeout);
        loop {
            if !allowed(&app, &id, generation) {
                return;
            }
            tokio::select! {biased;
                _=revoked.changed()=>continue,
                _=&mut review_timeout=>{send_error(&mut ws,"Terminal review expired. Open the terminal again.").await;return;},
                msg=ws.recv()=>match msg{
                    Some(Ok(Message::Ping(_) | Message::Pong(_)))=>continue,
                    Some(Ok(Message::Text(s))) if matches!(serde_json::from_str::<Input>(&s),Ok(Input::Run))=>break,
                    _=>return
                }
            }
        }
    }
    if !allowed(&app, &id, generation) {
        return;
    }
    if let Some(session) = &mut lease {
        // If authorization or the connection disappears while native releases the thread,
        // the private lease returns it to the host without starting a terminal process.
        let acquire = timeout(Duration::from_secs(20), session.acquire());
        tokio::pin!(acquire);
        loop {
            if !allowed(&app, &id, generation) {
                return;
            }
            tokio::select! {biased;
                _=revoked.changed()=>continue,
                msg=ws.recv()=>match msg {
                    Some(Ok(Message::Ping(_) | Message::Pong(_)))=>continue,
                    _=>return,
                },
                result=&mut acquire=>{
                    if !matches!(result,Ok(Ok(()))){send_error(&mut ws,"Native session handoff was refused.").await;return;}
                    break;
                }
            }
        }
    }
    let check = app.clone();
    let owner = id.clone();
    let check: ox_pty::Check = Box::new(move || {
        allowed(&check, &owner, generation)
            .then_some(())
            .ok_or_else(|| "Terminal access was disabled.".into())
    });
    let started = if interactive_shell {
        Terminal::start_shell(cwd, cmd, check, (24, 80))
    } else {
        Terminal::start_with_line_capture(cwd, cmd, check, (24, 80), login_matcher)
    };
    let Ok((pty, screen, events)) = started else {
        send_error(&mut ws, "The host could not start the terminal process.").await;
        return;
    };
    pty.observe_echo();
    if let Some(session) = &mut lease {
        session.process(screen.clone(), events.clone());
    }
    let mut announced_running = false;
    let mut viewport_changed = true;
    let mut full = true;
    let mut sequence = 0u64;
    let mut login_url = None;
    let mut scrolled = false;
    loop {
        if !allowed(&app, &id, generation) {
            break;
        }
        tokio::select! {biased;
            _=revoked.changed()=>continue,
            msg=ws.recv()=>{
                let Some(Ok(msg))=msg else{break};
                if !allowed(&app,&id,generation){break;}
                match msg {
                    Message::Text(s) => {
                        let bytes = match serde_json::from_str::<Input>(&s) {
                            Ok(Input::Keys { text }) if text.len() <= MAX_KEY_BYTES => text.into_bytes(),
                            Ok(Input::Key { event }) if event.fits_frame() => {
                                let Ok(bytes) = screen.lock().unwrap().encode_key(ox_pty::KeyEvent {
                                    key: &event.name,
                                    utf8: event.text.as_deref(),
                                    shift: event.shift,
                                    control: event.control,
                                    alt: event.alt,
                                    platform: false,
                                    repeat: event.repeat,
                                }) else { break };
                                bytes
                            }
                            Ok(Input::Paste { text }) if text.len() <= MAX_KEY_BYTES =>
                                screen.lock().unwrap().input_modes().encode_paste(&text),
                            Ok(Input::Resize { rows, cols }) if size_allowed(rows, cols) => {
                                pty.resize((rows, cols));
                                continue;
                            }
                            Ok(Input::Resync) => {
                                full = true;
                                viewport_changed = true;
                                continue;
                            }
                            Ok(Input::Scroll { rows }) if scroll_allowed(rows) => {
                                if screen.lock().unwrap().scroll_viewport(isize::from(rows)).is_err() { break; }
                                scrolled = true;
                                viewport_changed = true;
                                continue;
                            }
                            _ => break,
                        };
                        if bytes.is_empty() { continue; }
                        if scrolled {
                            if screen.lock().unwrap().scroll_to_bottom().is_err() { break; }
                            scrolled = false;
                            viewport_changed = true;
                        }
                        if !allowed(&app, &id, generation) || !pty.send(bytes) { break; }
                    }
                    Message::Ping(_) | Message::Pong(_)=>(),
                    _=>break
                }
            },
            update=async { viewport_changed || events.recv_async().await.is_ok() }=>{
                if !update || !allowed(&app,&id,generation){break;}
                viewport_changed = false;
                let (frame, outcome) = {
                    let mut view = screen.lock().unwrap();
                    let frame = if view.started() {
                        let Ok(update) = view.viewport_update(full) else { break; };
                        let Some(next) = sequence.checked_add(1) else { break; };
                        sequence = next;
                        full = false;
                        let new_line = view.take_captured_line();
                        if let Some(line) = &new_line {
                            login_url = Some(line.clone());
                        }
                        let line = if matches!(update, ox_terminal_grid::ViewportUpdate::Full(_)) {
                            login_url.clone()
                        } else {
                            new_line
                        };
                        Some(WireViewport { sequence, update, echo: view.echo, login_url: line })
                    } else {
                        None
                    };
                    (frame, view.outcome.clone())
                };
                let Some(frame) = frame else {
                    if outcome.is_some() {
                        send_error(&mut ws, "The host could not start the terminal process.").await;
                        break;
                    }
                    continue;
                };
                if !announced_running {
                    if !send(&mut ws, Control::Running { running: true }).await { break; }
                    announced_running = true;
                }
                let frame = frame.encode();
                if frame.len() > MAX_OUTPUT_BYTES || !allowed(&app, &id, generation) {
                    break;
                }
                // A client stalled on a large viewport must not delay revocation.
                let revoked_access = async {
                    while allowed(&app, &id, generation) && revoked.changed().await.is_ok() {}
                };
                tokio::select! {biased;
                    _ = revoked_access => break,
                    sent = send_message(&mut ws, Message::Binary(frame.into())) => if !sent { break; }
                }
                if let Some(result)=outcome{
                    if !allowed(&app, &id, generation) { break; }
                    match result{
                        Ok(code)=>{send(&mut ws, Control::Exit { exit: code }).await;}
                        Err(_)=>{send_error(&mut ws,"The host could not start or continue this terminal.").await;}
                    }
                    break;
                }
            }
        }
    }
    // Closing the last input handle wakes the supervisor; it kills and reaps the operator session.
}
