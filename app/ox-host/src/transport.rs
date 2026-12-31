//! A slow subscriber can reconnect from its cursor. It never blocks another client or a runtime.
use crate::engine::Message;
use ox_desk_core::host_protocol::{Client, ROUTINE_INTERVAL_VERSION, Server, supports_route};
use std::{
    io::{self, BufRead, BufReader, BufWriter, Read, Write},
    net::Shutdown,
    os::unix::{io::AsRawFd, net::UnixStream},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
        mpsc::{self, SyncSender},
    },
    thread,
    time::{Duration, Instant},
};

pub(crate) type Packet = Arc<[u8]>;
const MAX_FRAME: usize = 64 * 1024 * 1024;
const QUEUE_BYTES: usize = 16 * 1024 * 1024;
const QUEUE_FRAMES: usize = 256;
const FINAL_WRITE_GRACE: Duration = Duration::from_millis(250);
const WRITE_CHECK_INTERVAL: Duration = Duration::from_millis(5);
pub(crate) fn encode(frame: &Server) -> io::Result<Packet> {
    let mut bytes = serde_json::to_vec(frame)?;
    bytes.push(b'\n');
    Ok(bytes.into())
}

pub(crate) fn encode_for(
    mut frame: Server,
    version: u32,
    client_capabilities: Option<&std::collections::BTreeSet<String>>,
) -> io::Result<Option<Packet>> {
    match &mut frame {
        Server::Routines { response, .. } => {
            if version < ROUTINE_INTERVAL_VERSION {
                response.omit_intervals();
            }
            if version < ox_desk_core::host_protocol::OXA_VERSION {
                response.omit_unsupported_routes(version);
            }
            if !client_capabilities
                .is_some_and(|caps| caps.contains(ox_desk_core::routines::ROUTINE_GATES_CAPABILITY))
            {
                response.project_for_legacy_gates();
            }
        }
        Server::Hello {
            routes,
            capabilities,
            ..
        } => {
            use ox_desk_core::host_protocol::{CLIENT_CAPABILITIES, CLIENT_CAPABILITIES_VERSION};
            if version >= CLIENT_CAPABILITIES_VERSION && client_capabilities.is_none() {
                capabilities.push(CLIENT_CAPABILITIES.into());
            }
            routes.retain(|route| supports_route(version, route));
        }
        Server::Snapshot { scopes, .. } => {
            scopes.retain(|state| supports_route(version, &state.scope.route));
            if !client_capabilities.is_some_and(|caps| {
                caps.contains(ox_desk_core::host_protocol::SECRET_REQUEST_CAPABILITY)
            }) {
                for state in scopes {
                    for ask in &mut state.asks {
                        crate::engine::secrets::project_ask_for_legacy_client(ask);
                    }
                }
            }
        }
        Server::DiscoveredEnd {
            directory: Some(directory),
            ..
        } => {
            directory
                .routes
                .retain(|route| supports_route(version, route));
            if directory
                .new_thread_route
                .as_ref()
                .is_some_and(|route| !supports_route(version, route))
            {
                directory.new_thread_route = None;
            }
        }
        Server::Projects {
            new_thread_route, ..
        } if new_thread_route
            .as_ref()
            .is_some_and(|route| !supports_route(version, route)) =>
        {
            *new_thread_route = None;
        }
        Server::Processes { processes, .. } => {
            processes.retain(|process| supports_route(version, &process.scope.route));
        }
        Server::Delta { scope, changes, .. } => {
            if !supports_route(version, &scope.route) {
                return Ok(None);
            }
            if !client_capabilities.is_some_and(|caps| {
                caps.contains(ox_desk_core::host_protocol::SECRET_REQUEST_CAPABILITY)
            }) {
                for change in changes {
                    if let ox_desk_core::host_protocol::Change::Asks { asks } = change {
                        for ask in asks {
                            crate::engine::secrets::project_ask_for_legacy_client(ask);
                        }
                    }
                }
            }
        }
        Server::WorktreeHookApprovalRequired { id, hooks, .. }
            if !client_capabilities.is_some_and(|caps| {
                caps.contains(ox_desk_core::host_protocol::PROJECT_ACTIONS_CAPABILITY)
            }) =>
        {
            let first = hooks.first().map_or("worktree hook", |h| h.label.as_str());
            frame = Server::Error {
                id: Some(id.clone()),
                message: format!(
                    "This repository defines unapproved [worktrees] hooks ({first}). Update this OX app to approve their SHA-256 digests, or enable [host] trust_repo_worktree_hooks = true in codeox.toml."
                ),
            };
        }
        Server::Opened { scope, .. }
        | Server::Discovered { scope, .. }
        | Server::TerminalPreview { scope, .. }
        | Server::Handoff { scope, .. }
        | Server::ReviewResult { scope, .. }
        | Server::GitDiff { scope, .. }
        | Server::ExecutionPlan { scope, .. }
        | Server::PortableTaskPreflight { scope, .. }
        | Server::MemoryLifecycle { scope, .. }
            if !supports_route(version, &scope.route) =>
        {
            return Ok(None);
        }
        _ => (),
    }
    encode(&frame).map(Some)
}

pub(crate) struct Peer {
    pub(crate) capabilities: Option<std::collections::BTreeSet<String>>,
    writer: SyncSender<Packet>,
    backlog: Arc<Backlog>,
    stop: UnixStream,
}

#[derive(Default)]
struct Backlog {
    bytes: AtomicUsize,
    large: AtomicUsize,
}

impl Backlog {
    fn reserve(&self, len: usize) -> Result<(), String> {
        // Keep one large frame outstanding independently of ordinary traffic.
        // A transcript snapshot can take several writes without being a slow
        // subscriber. Live updates and replies must be able to queue behind it.
        if len > QUEUE_BYTES {
            self.large
                .compare_exchange(0, len, Ordering::Relaxed, Ordering::Relaxed)
                .map(|_| ())
                .map_err(|_| "large frame still pending".into())
        } else {
            self.bytes
                .try_update(Ordering::Relaxed, Ordering::Relaxed, |bytes| {
                    (bytes + len <= QUEUE_BYTES).then_some(bytes + len)
                })
                .map(|_| ())
                .map_err(|_| format!("queue over {} MiB", QUEUE_BYTES >> 20))
        }
    }

    fn release(&self, len: usize) {
        if len > QUEUE_BYTES {
            self.large.store(0, Ordering::Release);
        } else {
            self.bytes.fetch_sub(len, Ordering::Release);
        }
    }

    fn bytes(&self, ordering: Ordering) -> usize {
        self.bytes.load(ordering) + self.large.load(ordering)
    }
}

/// Join newline-terminated frames into one packet. The wire is a sequence of lines,
/// so the reader sees the same frames, but the connection's queue holds one entry:
/// a replay of the whole ring takes one write like a snapshot, instead of more
/// entries than the queue has (which would evict the subscriber as slow).
pub(crate) fn join(packets: impl Iterator<Item = Packet>) -> Packet {
    let mut joined = Vec::new();
    for packet in packets {
        joined.extend_from_slice(&packet);
    }
    joined.into()
}

impl Peer {
    #[cfg(test)]
    pub(crate) fn for_test(
        capabilities: Option<std::collections::BTreeSet<String>>,
        writer: SyncSender<Packet>,
    ) -> Self {
        let (stop, _other) = UnixStream::pair().unwrap();
        Self {
            capabilities,
            writer,
            backlog: Arc::new(Backlog::default()),
            stop,
        }
    }
    pub(crate) fn send(&self, packet: Packet) -> bool {
        self.send_for(packet, "reply")
    }
    /// Queue a packet; a subscriber too slow to take it is cut off and told to
    /// reconnect from its cursor. The eviction goes to the host error log
    /// (shown by `ox host doctor`), so a desktop that reloads its catalog can
    /// be traced to it.
    pub(crate) fn send_for(&self, packet: Packet, what: &str) -> bool {
        let len = packet.len();
        let reason = match self.backlog.reserve(len) {
            Err(reason) => reason,
            Ok(()) => match self.writer.try_send(packet) {
                Ok(()) => return true,
                Err(error) => {
                    self.backlog.release(len);
                    match error {
                        mpsc::TrySendError::Full(_) => format!("queue over {QUEUE_FRAMES} frames"),
                        mpsc::TrySendError::Disconnected(_) => return false,
                    }
                }
            },
        };
        let _ = self.stop.shutdown(Shutdown::Both);
        let bytes = self.backlog.bytes(Ordering::Relaxed);
        ox_host_service::errlog::record(&format!(
            "evicted a slow subscriber ({what}): {reason}, {bytes} bytes queued; it must reconnect"
        ));
        false
    }
}
impl Drop for Peer {
    fn drop(&mut self) {
        let _ = self.stop.shutdown(Shutdown::Both);
    }
}

/// Give the socket writers a shared deadline to hand their last frames to the
/// kernel before a graceful restart drops the connections. A slow reader
/// cannot extend the grace period for another client.
pub(crate) fn flush_outputs<'a>(peers: impl Iterator<Item = &'a Peer> + Clone) {
    let deadline = Instant::now() + FINAL_WRITE_GRACE;
    while peers
        .clone()
        .any(|peer| peer.backlog.bytes(Ordering::Acquire) != 0)
    {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        thread::sleep(remaining.min(WRITE_CHECK_INTERVAL));
    }
}

pub(crate) fn same_user(stream: &UnixStream) -> io::Result<()> {
    let uid;
    #[cfg(target_os = "linux")]
    {
        let mut peer: libc::ucred = unsafe { std::mem::zeroed() };
        let mut size = std::mem::size_of_val(&peer) as libc::socklen_t;
        if unsafe {
            libc::getsockopt(
                stream.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_PEERCRED,
                (&mut peer as *mut libc::ucred).cast(),
                &mut size,
            )
        } != 0
        {
            return Err(io::Error::last_os_error());
        }
        uid = peer.uid;
    }
    #[cfg(not(target_os = "linux"))]
    {
        let (mut user, mut group) = (0, 0);
        if unsafe { libc::getpeereid(stream.as_raw_fd(), &mut user, &mut group) } != 0 {
            return Err(io::Error::last_os_error());
        }
        uid = user;
    }
    if uid != unsafe { libc::geteuid() } {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "Host peer is not the current user",
        ));
    }
    Ok(())
}

pub(crate) fn attach(stream: UnixStream, id: u64, events: SyncSender<Message>) -> io::Result<()> {
    same_user(&stream)?;
    let read = stream.try_clone()?;
    let write = stream.try_clone()?;
    let (writer, rx) = mpsc::sync_channel::<Packet>(QUEUE_FRAMES);
    let backlog = Arc::new(Backlog::default());
    events
        .send(Message::Connect(
            id,
            Peer {
                capabilities: None,
                writer,
                backlog: backlog.clone(),
                stop: stream,
            },
        ))
        .map_err(|_| io::Error::other("Host stopped"))?;
    let lost = events.clone();
    thread::spawn(move || {
        let mut output = BufWriter::new(write);
        for data in rx {
            if output
                .write_all(&data)
                .and_then(|_| output.flush())
                .is_err()
            {
                break;
            }
            backlog.release(data.len());
        }
        let _ = lost.send(Message::Disconnect(id));
    });
    thread::spawn(move || {
        let _ = read.set_read_timeout(Some(Duration::from_secs(10)));
        let mut input = BufReader::new(read);
        let mut bytes = ox_desk_core::asks::ZeroizingBytes::default();
        loop {
            bytes.clear_and_zeroize();
            if bytes.0.capacity() > 256 * 1024 {
                bytes.0.shrink_to(64 * 1024);
            }
            match Read::by_ref(&mut input)
                .take((MAX_FRAME + 1) as u64)
                .read_until(b'\n', &mut bytes.0)
            {
                Ok(0) | Err(_) => break,
                Ok(n) if n > MAX_FRAME || !bytes.ends_with(b"\n") => break,
                _ => (),
            }
            let parsed = serde_json::from_slice::<Client>(&bytes);
            bytes.clear_and_zeroize();
            let Ok(frame) = parsed else {
                break;
            };
            if events.send(Message::Request(id, Box::new(frame))).is_err() {
                break;
            }
            let _ = input.get_ref().set_read_timeout(None);
        }
        bytes.clear_and_zeroize();
        let _ = events.send(Message::Disconnect(id));
    });
    Ok(())
}

#[cfg(test)]
pub(crate) fn test_peer() -> (Peer, mpsc::Receiver<Packet>) {
    let (writer, rx) = mpsc::sync_channel(QUEUE_FRAMES);
    let (stop, _) = UnixStream::pair().expect("socket pair");
    (
        Peer {
            capabilities: None,
            writer,
            backlog: Arc::new(Backlog::default()),
            stop,
        },
        rx,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use ox_desk_core::{
        host_protocol::{
            Cursor, ProjectDirectory, Scope, ScopeState, Timeline, TimelineItem, read_frame,
            write_frame,
        },
        runtime::{Route, Runtime},
    };

    #[test]
    fn a_graceful_restart_flushes_the_last_queued_frame() {
        let (host, mut client) = UnixStream::pair().unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let (events, input) = mpsc::sync_channel(8);
        attach(host, 1, events).unwrap();
        let Message::Connect(1, peer) = input.recv().unwrap() else {
            panic!("transport did not create a peer");
        };
        let final_frame = encode(&Server::Ack { id: "last".into() }).unwrap();
        assert!(peer.send(final_frame.clone()));
        flush_outputs(std::iter::once(&peer));
        drop(peer);
        let mut received = Vec::new();
        client.read_to_end(&mut received).unwrap();
        assert_eq!(received, &*final_frame);
    }

    #[test]
    fn a_subscriber_that_never_reads_is_evicted_at_the_frame_limit() {
        let (peer, _frames) = test_peer();
        let packet: Packet = vec![b'x'; 8].into();
        for _ in 0..QUEUE_FRAMES {
            assert!(peer.send_for(packet.clone(), "test"));
        }
        assert!(!peer.send_for(packet, "test"), "frame 257 evicts");
    }

    #[test]
    fn a_large_snapshot_can_be_followed_by_a_live_update() {
        let (host, client) = UnixStream::pair().unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let (events, input) = mpsc::sync_channel(8);
        attach(host, 1, events).unwrap();
        let Message::Connect(1, peer) = input.recv().unwrap() else {
            panic!("transport did not create a peer");
        };
        let scope = Scope {
            project: "/project".into(),
            route: Route::CODEX_SUBSCRIPTION,
        };
        let snapshot = Server::Snapshot {
            cursor: Cursor {
                epoch: "boot".into(),
                seq: 1,
            },
            scopes: vec![ScopeState {
                scope: scope.clone(),
                connection: "ready".into(),
                capabilities: vec![],
                sessions: vec![],
                asks: vec![],
                transcripts: [(
                    "long".into(),
                    Timeline {
                        items: vec![TimelineItem {
                            turn: "turn".into(),
                            id: "item".into(),
                            role: "tool".into(),
                            text: "x".repeat(QUEUE_BYTES),
                            revision: 1,
                            detail: serde_json::Value::Null,
                        }],
                        detail: serde_json::Value::Null,
                        ..Default::default()
                    },
                )]
                .into(),
                detail: serde_json::Value::Null,
                synced: Default::default(),
            }],
        };
        let snapshot = encode(&snapshot).unwrap();
        assert!(snapshot.len() > QUEUE_BYTES);
        assert!(peer.send(snapshot));
        // The client has not read even the first byte of the snapshot yet.
        let update = Server::Delta {
            cursor: Cursor {
                epoch: "boot".into(),
                seq: 2,
            },
            scope,
            changes: vec![],
        };
        assert!(peer.send_for(encode(&update).unwrap(), "live update"));
        write_frame(&mut &client, &Client::ListProcesses { id: "check".into() }).unwrap();
        let Message::Request(1, request) = input.recv_timeout(Duration::from_secs(2)).unwrap()
        else {
            panic!("transport did not receive the request");
        };
        let Client::ListProcesses { id } = *request else {
            panic!("transport received the wrong request");
        };
        assert!(peer.send(encode(&Server::Ack { id }).unwrap()));

        let mut client = BufReader::new(client);
        assert!(matches!(
            read_frame(&mut client).unwrap(),
            Server::Snapshot { cursor, scopes }
                if cursor.seq == 1 && scopes[0].transcripts["long"].items[0].text.len() == QUEUE_BYTES
        ));
        assert!(matches!(
            read_frame(&mut client).unwrap(),
            Server::Delta { cursor, .. } if cursor.seq == 2
        ));
        assert!(matches!(
            read_frame(&mut client).unwrap(),
            Server::Ack { id } if id == "check"
        ));
    }

    #[test]
    fn an_outstanding_large_frame_keeps_both_backlog_limits() {
        let large: Packet = vec![b'x'; QUEUE_BYTES + 1].into();
        let (peer, _frames) = test_peer();
        assert!(peer.send(large.clone()));
        assert!(!peer.send(large.clone()), "only one large frame can wait");

        let (peer, _frames) = test_peer();
        assert!(peer.send(large));
        assert!(peer.send(vec![b'x'; QUEUE_BYTES].into()));
        assert!(
            !peer.send(vec![b'x'].into()),
            "ordinary bytes are still bounded"
        );
    }

    #[test]
    fn v1_replies_omit_antigravity_routes_and_scopes() {
        let codex = Route::CODEX_SUBSCRIPTION;
        let antigravity = Runtime::Antigravity.route(None);
        let cursor = Cursor {
            epoch: "boot".into(),
            seq: 0,
        };
        let scope = |route| Scope {
            project: "/project".into(),
            route,
        };
        let state = |route| ScopeState {
            scope: scope(route),
            connection: "ready".into(),
            capabilities: vec![],
            sessions: vec![],
            asks: vec![],
            transcripts: Default::default(),
            detail: serde_json::Value::Null,
            synced: Default::default(),
        };
        let routes = vec![codex.clone(), antigravity.clone()];
        let reply = |frame, version| {
            let packet = encode_for(frame, version, None).unwrap().unwrap();
            serde_json::from_slice::<Server>(&packet).unwrap()
        };

        let hello = Server::Hello {
            version: 1,
            capabilities: vec![],
            routes: routes.clone(),
            projects: vec![],
            host: None,
        };
        assert!(
            matches!(reply(hello, 1), Server::Hello { routes, .. } if routes == [codex.clone()])
        );

        let snapshot = Server::Snapshot {
            cursor: cursor.clone(),
            scopes: routes.iter().cloned().map(state).collect(),
        };
        assert!(
            matches!(reply(snapshot.clone(), 1), Server::Snapshot { scopes, .. }
            if scopes.len() == 1 && scopes[0].scope.route == codex)
        );
        assert!(matches!(reply(snapshot, 2), Server::Snapshot { scopes, .. }
            if scopes.len() == 2 && scopes[1].scope.route == antigravity));

        let directory = Server::DiscoveredEnd {
            id: "directory".into(),
            errors: vec![],
            directory: Some(ProjectDirectory {
                checkouts: vec![],
                routes,
                projects: vec![],
                projects_error: None,
                projects_revision: None,
                new_thread_route: None,
            }),
        };
        assert!(
            matches!(reply(directory, 1), Server::DiscoveredEnd { directory: Some(directory), .. }
            if directory.routes == [codex])
        );

        let delta = Server::Delta {
            cursor,
            scope: scope(antigravity),
            changes: vec![],
        };
        assert!(encode_for(delta.clone(), 1, None).unwrap().is_none());
        assert!(encode_for(delta, 2, None).unwrap().is_some());
    }
}
