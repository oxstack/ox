//! Bind a paired terminal preview to one live approval on its execution host.
use super::{App, bridge};
use crate::terminal_command::reviewed_sudo;
use ox_desk_core::{
    actions::Action,
    asks::CommandApproval,
    host_protocol::{Client, Scope, Server, VERSION},
    runtime::{RequestId, Runtime},
};
use ox_pty::TerminalCommand;
use serde::Deserialize;
use std::{
    io,
    path::{Path, PathBuf},
};
use tokio::{
    io::{AsyncRead, AsyncWrite, BufReader},
    net::UnixStream,
};

const MAX_PREVIEW_FRAMES: usize = 32;
const MAX_SCOPES: usize = 4096;
const MAX_ASKS: usize = 16384;

pub(super) struct Approval<S = UnixStream> {
    peer: Peer<S>,
    scope: Scope,
    ask: RequestId,
    token: String,
    decline: usize,
}

struct Peer<S> {
    stream: BufReader<S>,
    buffer: Vec<u8>,
}

impl<S: AsyncRead + AsyncWrite + Unpin> Peer<S> {
    async fn send(&mut self, frame: &Client) -> io::Result<()> {
        bridge::write(self.stream.get_mut(), frame).await
    }

    async fn receive<T: serde::de::DeserializeOwned>(&mut self) -> io::Result<T> {
        Ok(serde_json::from_slice(
            &bridge::line(&mut self.stream, &mut self.buffer).await?,
        )?)
    }
}

// Approval lookup does not need the snapshot's conversations or transcripts.
#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum HostReply {
    Snapshot {
        scopes: Vec<ScopeAsks>,
    },
    Ack {
        id: String,
    },
    Error {
        id: Option<String>,
    },
    #[serde(other)]
    Other,
}

#[derive(Deserialize)]
struct ScopeAsks {
    scope: Scope,
    asks: Vec<LiveAsk>,
}

#[derive(Deserialize)]
struct LiveAsk {
    command: Option<CommandApproval>,
    id: RequestId,
    token: String,
    thread: Option<String>,
    questions: Vec<serde::de::IgnoredAny>,
}

impl Approval {
    pub(super) async fn preview(
        app: &App,
        scope: Scope,
        thread: String,
        ask: RequestId,
        token: String,
    ) -> io::Result<(Self, PathBuf, TerminalCommand)> {
        if scope.route.runtime != Runtime::Codex
            || !scope.project.is_absolute()
            || thread.is_empty()
            || thread.len() > 512
            || token.is_empty()
            || token.len() > 256
        {
            return Err(unavailable());
        }
        let mut peer = Peer {
            stream: BufReader::new(bridge::connect(&app.host).await?),
            buffer: Vec::new(),
        };
        peer.send(&Client::Hello { version: VERSION }).await?;
        let Server::Hello {
            projects,
            routes,
            version,
            ..
        } = peer.receive().await?
        else {
            return Err(unavailable());
        };
        let access =
            bridge::Access::for_phone(projects.into_iter().collect(), routes.into_iter().collect());
        if !ox_desk_core::host_protocol::supported(version) || !access.reachable(app, &scope) {
            return Err(unavailable());
        }
        // A global read does not launch a route for a stale or fabricated ask.
        // The private connection still has to present the exact token to act.
        peer.send(&Client::Subscribe {
            scope: None,
            after: None,
            terminal: false,
        })
        .await?;
        let mut live = None;
        for _ in 0..MAX_PREVIEW_FRAMES {
            match peer.receive().await? {
                HostReply::Snapshot { scopes } => {
                    live = Some(scopes);
                    break;
                }
                HostReply::Error { .. } => return Err(unavailable()),
                _ => (),
            }
        }
        let live = live.ok_or_else(unavailable)?;
        let command = find_command(&live, &scope, &thread, &ask, &token).ok_or_else(unavailable)?;
        let (cwd, executable) = executable(command)?;
        Ok((
            Self {
                peer,
                scope,
                ask,
                token,
                decline: command.decline,
            },
            cwd,
            executable,
        ))
    }
}

impl<S: AsyncRead + AsyncWrite + Unpin> Approval<S> {
    /// The engine checks and removes the exact ask incarnation on the same action.
    /// Do not retry or spawn a PTY on an uncertain or negative receipt.
    pub(super) async fn decline(mut self) -> io::Result<()> {
        let id = crate::state::random();
        self.peer
            .send(&Client::Act {
                id: id.clone(),
                scope: self.scope,
                action: Action::AnswerAsk(self.ask, self.decline),
                approval: Some(self.token),
            })
            .await?;
        // This subscriber can have unrelated notifications queued from while
        // the preview was open. The operator bounds the wait by time.
        loop {
            match self.peer.receive().await? {
                HostReply::Ack { id: receipt } if receipt == id => return Ok(()),
                HostReply::Error { id: Some(receipt) } if receipt == id => {
                    return Err(unavailable());
                }
                _ => (),
            }
        }
    }
}

fn find_command<'a>(
    scopes: &'a [ScopeAsks],
    scope: &Scope,
    thread: &str,
    ask: &RequestId,
    token: &str,
) -> Option<&'a CommandApproval> {
    scopes
        .iter()
        .take(MAX_SCOPES)
        .find(|state| &state.scope == scope)?
        .asks
        .iter()
        .take(MAX_ASKS)
        .find(|live| {
            &live.id == ask
                && live.token == token
                && live.thread.as_deref() == Some(thread)
                && live.questions.is_empty()
        })?
        .command
        .as_ref()
}

fn executable(approval: &CommandApproval) -> io::Result<(PathBuf, TerminalCommand)> {
    let argv = reviewed_sudo(&approval.command).ok_or_else(unavailable)?;
    let cwd = approval
        .cwd
        .as_ref()
        .filter(|path| path.is_absolute())
        .ok_or_else(unavailable)?
        .canonicalize()?;
    if !cwd.is_dir() {
        return Err(unavailable());
    }
    let mut command = TerminalCommand {
        program: PathBuf::from(&argv[0]),
        args: argv[1..].iter().map(Into::into).collect(),
    };
    command.resolve().map_err(io::Error::other)?;
    // A same-name executable from a project or personal PATH must not become
    // the system password prompt. Only the reviewed system sudo is eligible.
    let resolved = command.program.canonicalize()?;
    if ![Path::new("/usr/bin/sudo"), Path::new("/bin/sudo")]
        .into_iter()
        .any(|path| path.canonicalize().is_ok_and(|system| system == resolved))
    {
        return Err(unavailable());
    }
    command.program = resolved;
    Ok((cwd, command))
}

fn unavailable() -> io::Error {
    io::Error::other("This approval is no longer eligible for an interactive terminal")
}

#[cfg(test)]
mod tests {
    use super::*;
    use ox_desk_core::{
        host_protocol::{AskView, Cursor, ScopeState},
        runtime::Route,
    };

    fn scope() -> Scope {
        Scope {
            project: "/another/host/project".into(),
            route: Route::CODEX_SUBSCRIPTION,
        }
    }

    #[test]
    fn preview_uses_only_the_exact_live_command() {
        let scope = scope();
        let ask = RequestId::Number(9);
        let command = CommandApproval {
            command: "sudo id".into(),
            cwd: Some(scope.project.clone()),
            decline: 2,
        };
        let lookalike = Scope {
            project: "/elsewhere".into(),
            ..scope.clone()
        };
        let snapshot = Server::Snapshot {
            cursor: Cursor {
                epoch: "host".into(),
                seq: 1,
            },
            scopes: vec![ScopeState {
                scope: scope.clone(),
                connection: "ready".into(),
                capabilities: Vec::new(),
                sessions: Vec::new(),
                asks: vec![AskView {
                    command: Some(command.clone()),
                    id: ask.clone(),
                    token: "live-incarnation".into(),
                    thread: Some("tool-owner".into()),
                    turn: Some("turn".into()),
                    item: Some("item".into()),
                    choice_details: Vec::new(),
                    title: "Run command".into(),
                    detail: "sudo id".into(),
                    choices: vec!["Run".into(), "Run always".into(), "Decline".into()],
                    questions: Vec::new(),
                    held_for_parent: false,
                    lock_screen: None,
                }],
                transcripts: Default::default(),
                detail: serde_json::Value::Null,
            }],
        };
        let HostReply::Snapshot { scopes: mut live } =
            serde_json::from_slice(&serde_json::to_vec(&snapshot).unwrap()).unwrap()
        else {
            panic!("expected a live-approval projection");
        };
        assert_eq!(
            find_command(&live, &scope, "tool-owner", &ask, "live-incarnation"),
            Some(&command)
        );
        assert!(find_command(&live, &scope, "tool-owner", &ask, "stale").is_none());
        assert!(find_command(&live, &scope, "other-thread", &ask, "live-incarnation").is_none());
        assert!(find_command(&live, &lookalike, "tool-owner", &ask, "live-incarnation").is_none());
        live[0].asks[0].questions.push(serde::de::IgnoredAny);
        assert!(find_command(&live, &scope, "tool-owner", &ask, "live-incarnation").is_none());
    }

    #[tokio::test]
    async fn decline_requires_the_receipt_for_its_own_action() {
        for accept in [false, true] {
            let (client, host) = tokio::io::duplex(4096);
            let approval = Approval {
                peer: Peer {
                    stream: BufReader::new(client),
                    buffer: Vec::new(),
                },
                scope: scope(),
                ask: RequestId::Number(9),
                token: "live-incarnation".into(),
                decline: 2,
            };
            let actor = tokio::spawn(async move {
                let mut host = BufReader::new(host);
                let mut buffer = Vec::new();
                let bytes = bridge::line(&mut host, &mut buffer).await.unwrap();
                let Client::Act {
                    id,
                    scope: actual,
                    action: Action::AnswerAsk(RequestId::Number(9), 2),
                    approval: Some(token),
                } = serde_json::from_slice(&bytes).unwrap()
                else {
                    panic!("expected the exact reviewed decline");
                };
                assert_eq!(actual, scope());
                assert_eq!(token, "live-incarnation");
                for _ in 0..(MAX_PREVIEW_FRAMES + 1) {
                    bridge::write(
                        host.get_mut(),
                        &Server::Ack {
                            id: "another action".into(),
                        },
                    )
                    .await
                    .unwrap();
                }
                let receipt = if accept {
                    Server::Ack { id }
                } else {
                    Server::Error {
                        id: Some(id),
                        message: "stale approval".into(),
                    }
                };
                bridge::write(host.get_mut(), &receipt).await.unwrap();
            });
            let outcome = approval.decline().await;
            if accept {
                outcome.expect("the matching acknowledgement must claim the approval");
            } else {
                assert_eq!(outcome.unwrap_err().to_string(), unavailable().to_string());
            }
            actor.await.unwrap();
        }
    }
}
