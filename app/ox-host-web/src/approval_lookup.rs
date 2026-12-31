//! Read-only lookup of one live approval ask by its opaque reference.
//!
//! A notification tap tells this host nothing except the reference the host
//! itself derived from the ask's live token. The lookup opens a fresh
//! same-user connection to the session host, asks for the current global
//! snapshot and returns only an address: the exact scope and, when the ask
//! belongs to an existing thread, its thread. It never returns the bearer
//! token, prompt text, choices, decisions or terminal capability.

use super::App;
use crate::bridge;
use ox_desk_core::{
    asks::YOLO_REQUEST_PREFIX,
    host_protocol::{Client, Scope, VERSION},
    runtime::{RequestId, Route},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{io, path::PathBuf};
use tokio::io::BufReader;
use tokio::time::{Duration, timeout};

/// A lookup must not hold a settings request open on an unresponsive host.
const LOOKUP_TIMEOUT: Duration = Duration::from_secs(4);
/// The host replies with a snapshot right after the subscription. Skip only a
/// bounded number of other frames while waiting for it.
const MAX_FRAMES: usize = 32;
/// Bound how much of a global snapshot can be scanned for one tap.
const MAX_SCOPES: usize = 4096;
const MAX_ASKS: usize = 16384;

pub(crate) const OFFLINE: &str = "The OX host did not answer. Try again when it is online.";
pub(crate) const UNAVAILABLE: &str = "This approval is no longer waiting on the host.";

/// Only the fields one tap needs. A global snapshot also carries sessions,
/// titles, transcripts and details; none of those are deserialized here, and
/// none of them can reach the response.
#[derive(Deserialize)]
struct HelloFrame {
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    version: Option<u32>,
    #[serde(default)]
    projects: Vec<PathBuf>,
    #[serde(
        default,
        deserialize_with = "ox_desk_core::host_protocol::route_sets::deserialize"
    )]
    routes: Vec<Route>,
}

#[derive(Deserialize)]
struct FrameKind {
    #[serde(rename = "type")]
    kind: String,
}

#[derive(Deserialize)]
struct SnapshotFrame {
    #[serde(default)]
    scopes: Vec<SnapshotScope>,
}

#[derive(Deserialize)]
struct SnapshotScope {
    scope: Scope,
    #[serde(default)]
    asks: Vec<SnapshotAsk>,
}

#[derive(Deserialize)]
struct SnapshotAsk {
    #[serde(default)]
    id: Option<RequestId>,
    #[serde(default)]
    thread: Option<String>,
    token: String,
}

/// Snapshots larger than this are parsed off the single-threaded Tokio reactor.
const OFFLOAD_SNAPSHOT_BYTES: usize = 64 * 1024;

/// Look up one live ask. `Err` is any failure to read the host; the caller
/// replaces it with [`OFFLINE`] so no host detail or reference is disclosed.
pub(super) async fn lookup(app: &App, reference: &str) -> io::Result<Value> {
    if !crate::approval_ref::is_ref(reference) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Invalid approval reference",
        ));
    }
    timeout(LOOKUP_TIMEOUT, lookup_snapshot(app, reference))
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "Approval lookup timed out"))?
}

async fn lookup_snapshot(app: &App, reference: &str) -> io::Result<Value> {
    let host = bridge::connect(&app.host).await?;
    let (reader, mut writer) = host.into_split();
    let mut reader = BufReader::with_capacity(64 * 1024, reader);
    let mut buf = Vec::new();
    bridge::write(&mut writer, &Client::Hello { version: VERSION }).await?;
    let hello: HelloFrame = serde_json::from_slice(&bridge::line(&mut reader, &mut buf).await?)?;
    if hello.kind != "hello"
        || !hello
            .version
            .is_some_and(ox_desk_core::host_protocol::supported)
    {
        return Err(io::Error::other("Incompatible session host"));
    }
    bridge::write(
        &mut writer,
        &Client::Subscribe {
            scope: None,
            after: None,
            terminal: false,
        },
    )
    .await?;
    let scopes = {
        let mut frames = 0;
        loop {
            frames += 1;
            if frames > MAX_FRAMES {
                return Err(io::Error::other("Session host sent too many frames"));
            }
            let raw = bridge::line(&mut reader, &mut buf).await?;
            // Skip intervening host frames without failing on unrelated field schemas.
            let Ok(head) = serde_json::from_slice::<FrameKind>(&raw) else {
                continue;
            };
            match head.kind.as_str() {
                "snapshot" => {
                    let frame: SnapshotFrame = if raw.len() > OFFLOAD_SNAPSHOT_BYTES {
                        tokio::task::spawn_blocking(move || serde_json::from_slice(&raw))
                            .await
                            .map_err(io::Error::other)??
                    } else {
                        serde_json::from_slice(&raw)?
                    };
                    break frame.scopes;
                }
                "error" => {
                    return Err(io::Error::other("Session host refused the lookup"));
                }
                _ => {}
            }
        }
    };
    // Reuse the phone bridge's reachability rule.
    let access = bridge::Access::for_phone(
        hello.projects.into_iter().collect(),
        hello.routes.into_iter().collect(),
    );
    Ok(
        match address(&scopes, |scope| access.reachable(app, scope), reference) {
            Some((scope, thread)) => available(scope, thread),
            None => json!({"status": "unavailable", "message": UNAVAILABLE}),
        },
    )
}

/// Find the one ask that matches `reference`, but only when its scope is one a
/// phone could subscribe to. The address carries no ask content.
fn address<'a>(
    scopes: &'a [SnapshotScope],
    mut reachable: impl FnMut(&Scope) -> bool,
    reference: &str,
) -> Option<(&'a Scope, Option<String>)> {
    let mut asks = 0;
    for state in scopes.iter().take(MAX_SCOPES) {
        // A subscription route that the host did not list must not become an address.
        if !reachable(&state.scope) {
            continue;
        }
        for ask in &state.asks {
            asks += 1;
            if asks > MAX_ASKS {
                return None;
            }
            if !crate::approval_ref::matches(&ask.token, reference) {
                continue;
            }
            let Some(thread) = addressable_thread(ask) else {
                continue;
            };
            return Some((&state.scope, thread));
        }
    }
    None
}

/// `Some(None)` is a supported new-session/draft ask, addressed by its scope.
/// An ask with neither a thread nor the YOLO request prefix cannot be opened
/// from a notification, so it is not an address either.
fn addressable_thread(ask: &SnapshotAsk) -> Option<Option<String>> {
    if let Some(thread) = &ask.thread {
        return Some(Some(thread.clone()));
    }
    match ask.id.as_ref() {
        Some(RequestId::Text(id)) if id.starts_with(YOLO_REQUEST_PREFIX) => Some(None),
        _ => None,
    }
}

fn available(scope: &Scope, thread: Option<String>) -> Value {
    let mut value = json!({"status": "available", "scope": scope});
    if let Some(thread) = thread {
        value["thread"] = json!(thread);
    }
    value
}

#[cfg(test)]
mod tests {
    use super::*;
    use ox_desk_core::host_protocol::{
        AskView, Cursor, ScopeState, Server, SessionView, Timeline, TimelineItem,
    };
    use ox_desk_core::runtime::{Billing, Runtime};
    use std::{
        os::unix::fs::PermissionsExt,
        path::{Path, PathBuf},
        sync::{Arc, Mutex},
    };
    use tokio::net::UnixListener;
    use tokio::sync::Semaphore;

    fn token(byte: u8) -> String {
        format!("{byte:02x}").repeat(16)
    }

    fn app(dir: &Path, host: PathBuf) -> App {
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        App {
            jobs: None,
            moves: None,
            state: Arc::new(Mutex::new(crate::state::State::load(dir).unwrap())),
            host: Arc::new(host),
            slots: Arc::new(Semaphore::new(1)),
            inventory: Default::default(),
            discovered: Default::default(),
            terminals: Default::default(),
            shells: Default::default(),
            push_relay: None,
        }
    }

    fn ask(token: &str, thread: Option<&str>) -> AskView {
        AskView {
            changes: Vec::new(),
            command: None,
            id: RequestId::Text(if thread.is_some() {
                "request".into()
            } else {
                format!("{YOLO_REQUEST_PREFIX}fixture")
            }),
            token: token.into(),
            thread: thread.map(Into::into),
            turn: None,
            item: None,
            choice_details: vec![],
            title: "Secret prompt title".into(),
            detail: "Secret prompt detail".into(),
            choices: vec!["Allow".into(), "Deny".into()],
            questions: vec![],
            held_for_parent: false,
            lock_screen: None,
            secret: None,
        }
    }

    fn state(scope: Scope, asks: Vec<AskView>) -> ScopeState {
        ScopeState {
            scope,
            connection: "ready".into(),
            capabilities: vec![],
            sessions: vec![],
            asks,
            transcripts: Default::default(),
            detail: json!({}),
            synced: Default::default(),
        }
    }

    /// A disposable session host that answers the two lookup frames.
    async fn serve(
        socket: PathBuf,
        projects: Vec<PathBuf>,
        routes: Vec<Route>,
        scopes: Vec<ScopeState>,
    ) {
        let listener = UnixListener::bind(socket).unwrap();
        tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let (reader, mut writer) = stream.into_split();
            let mut reader = BufReader::new(reader);
            let mut buf = Vec::new();
            assert!(matches!(
                serde_json::from_slice::<Client>(
                    &bridge::line(&mut reader, &mut buf).await.unwrap()
                )
                .unwrap(),
                Client::Hello { .. }
            ));
            bridge::write(
                &mut writer,
                &Server::Hello {
                    version: VERSION,
                    capabilities: vec![],
                    routes,
                    projects,
                    host: None,
                },
            )
            .await
            .unwrap();
            buf.clear();
            assert!(matches!(
                serde_json::from_slice::<Client>(
                    &bridge::line(&mut reader, &mut buf).await.unwrap()
                )
                .unwrap(),
                Client::Subscribe { scope: None, .. }
            ));
            bridge::write(
                &mut writer,
                &Server::Snapshot {
                    cursor: Cursor {
                        epoch: "fixture".into(),
                        seq: 1,
                    },
                    scopes,
                },
            )
            .await
            .unwrap();
        });
    }

    #[tokio::test]
    async fn lookup_returns_only_the_live_scope_and_optional_thread() {
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("project");
        std::fs::create_dir(&project).unwrap();
        let route = Route::CODEX_SUBSCRIPTION;
        let socket = dir.path().join("host.sock");
        let live_token = token(0x11);
        let mut live = state(
            Scope {
                project: project.clone(),
                route: route.clone(),
            },
            vec![ask(&live_token, Some("thread-one"))],
        );
        // The host's global snapshot also carries session and transcript
        // bodies. The lookup's narrow projection must not touch or return them.
        live.sessions.push(SessionView {
            id: "thread-one".into(),
            title: "Secret session title".into(),
            parent: None,
            status: "ready".into(),
            updated_at: 0,
            capabilities: vec![],
            detail: json!({"secret": "Secret session detail"}),
        });
        live.transcripts.insert(
            "thread-one".into(),
            Timeline {
                items: vec![TimelineItem {
                    turn: "turn".into(),
                    id: "item".into(),
                    role: "assistant".into(),
                    text: "Secret transcript body".into(),
                    revision: 1,
                    detail: json!({}),
                }],
                detail: json!({"secret": "Secret transcript detail"}),
                ..Default::default()
            },
        );
        serve(
            socket.clone(),
            vec![project.clone()],
            vec![route.clone()],
            vec![live],
        )
        .await;
        let app = app(dir.path(), socket);
        let reference = crate::approval_ref::ask_ref(&live_token).unwrap();
        let reply = lookup(&app, &reference).await.unwrap();
        assert_eq!(reply["status"], "available");
        assert_eq!(
            reply["scope"]["project"].as_str().unwrap(),
            project.to_str().unwrap()
        );
        assert_eq!(reply["thread"], "thread-one");
        // The address is the whole response: no bearer, prompt or decision.
        let text = reply.to_string();
        assert!(!text.contains(&live_token));
        assert!(!text.contains("Secret prompt"));
        for body in [
            "Secret session title",
            "Secret session detail",
            "Secret transcript body",
            "Secret transcript detail",
        ] {
            assert!(!text.contains(body), "returned {body}");
        }
        for secret in [
            "token",
            "title",
            "detail",
            "choices",
            "questions",
            "command",
        ] {
            assert!(reply.get(secret).is_none(), "returned {secret}");
        }
    }

    #[tokio::test]
    async fn draft_ask_is_addressed_by_scope_without_a_thread() {
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("project");
        std::fs::create_dir(&project).unwrap();
        let route = Route::CODEX_SUBSCRIPTION;
        let socket = dir.path().join("host.sock");
        let live_token = token(0x12);
        serve(
            socket.clone(),
            vec![project.clone()],
            vec![route.clone()],
            vec![state(
                Scope {
                    project: project.clone(),
                    route: route.clone(),
                },
                vec![ask(&live_token, None)],
            )],
        )
        .await;
        let app = app(dir.path(), socket);
        let reference = crate::approval_ref::ask_ref(&live_token).unwrap();
        let reply = lookup(&app, &reference).await.unwrap();
        assert_eq!(reply["status"], "available");
        assert!(reply.get("thread").is_none());
    }

    #[tokio::test]
    async fn a_rotated_or_removed_ask_is_neutral_unavailable() {
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("project");
        std::fs::create_dir(&project).unwrap();
        let route = Route::CODEX_SUBSCRIPTION;
        let old = token(0x21);
        let rotated = token(0x22);
        let old_reference = crate::approval_ref::ask_ref(&old).unwrap();

        for (index, current) in [vec![ask(&rotated, Some("thread-one"))], vec![]]
            .into_iter()
            .enumerate()
        {
            let socket = dir.path().join(format!("host-{index}.sock"));
            serve(
                socket.clone(),
                vec![project.clone()],
                vec![route.clone()],
                vec![state(
                    Scope {
                        project: project.clone(),
                        route: route.clone(),
                    },
                    current,
                )],
            )
            .await;
            let app = app(dir.path(), socket);
            let reply = lookup(&app, &old_reference).await.unwrap();
            assert_eq!(reply["status"], "unavailable");
            assert_eq!(reply["message"], UNAVAILABLE);
            assert!(reply.get("scope").is_none());
        }
    }

    #[tokio::test]
    async fn an_unlisted_subscription_route_is_never_an_address() {
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("project");
        std::fs::create_dir(&project).unwrap();
        let live = token(0x31);
        let reference = crate::approval_ref::ask_ref(&live).unwrap();

        // A subscription route the hello did not list is not reachable.
        let unlisted = Route {
            runtime: Runtime::Claude,
            billing: Billing::Subscription,
        };
        for (index, (routes, route)) in [
            (vec![], unlisted.clone()),
            // OpenCode has no subscription route, so a host never lists one.
            (
                vec![],
                Route {
                    runtime: Runtime::OpenCode,
                    billing: Billing::Subscription,
                },
            ),
        ]
        .into_iter()
        .enumerate()
        {
            let socket = dir.path().join(format!("host-{index}.sock"));
            serve(
                socket.clone(),
                vec![project.clone()],
                routes,
                vec![state(
                    Scope {
                        project: project.clone(),
                        route,
                    },
                    vec![ask(&live, Some("thread-one"))],
                )],
            )
            .await;
            let app = app(dir.path(), socket);
            let reply = lookup(&app, &reference).await.unwrap();
            assert_eq!(reply["status"], "unavailable");
        }
    }

    #[tokio::test]
    async fn a_malformed_reference_is_rejected_before_any_host_connection() {
        let dir = tempfile::tempdir().unwrap();
        let app = app(dir.path(), dir.path().join("missing.sock"));
        for malformed in ["", "not-a-reference", &"a".repeat(42), &"a".repeat(44)] {
            let error = lookup(&app, malformed).await.unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
            assert_eq!(error.to_string(), "Invalid approval reference");
        }
    }

    #[tokio::test]
    async fn lookup_skips_intervening_frames_with_different_projects_schema() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("host.sock");
        let project = PathBuf::from("/work/repo");
        let scope = Scope {
            project: project.clone(),
            route: Route::CODEX_SUBSCRIPTION,
        };
        let live = token(0x41);
        let reference = crate::approval_ref::ask_ref(&live).unwrap();
        let listener = tokio::net::UnixListener::bind(&socket).unwrap();
        let expected_scope = scope.clone();
        let expected_project = project.clone();
        tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let (reader, mut writer) = stream.into_split();
            let mut reader = BufReader::new(reader);
            let mut buf = Vec::new();
            let _ = bridge::line(&mut reader, &mut buf).await.unwrap();
            bridge::write(
                &mut writer,
                &Server::Hello {
                    version: VERSION,
                    projects: vec![expected_project],
                    routes: vec![Route::CODEX_SUBSCRIPTION],
                    capabilities: vec![],
                    host: None,
                },
            )
            .await
            .unwrap();
            let _ = bridge::line(&mut reader, &mut buf).await.unwrap();
            // Intervening frame whose `projects` field is an array of objects, not PathBufs.
            let intervening = serde_json::json!({
                "type": "projects",
                "id": "p1",
                "projects": [{"id": "proj-1", "name": "Demo"}]
            });
            bridge::write(&mut writer, &intervening).await.unwrap();
            bridge::write(
                &mut writer,
                &Server::Snapshot {
                    cursor: ox_desk_core::host_protocol::Cursor {
                        epoch: "e1".into(),
                        seq: 1,
                    },
                    scopes: vec![state(expected_scope, vec![ask(&live, Some("t1"))])],
                },
            )
            .await
            .unwrap();
        });
        let app = app(dir.path(), socket);
        let reply = lookup(&app, &reference).await.unwrap();
        assert_eq!(reply["status"], "available");
        assert_eq!(reply["thread"], "t1");
    }
}
