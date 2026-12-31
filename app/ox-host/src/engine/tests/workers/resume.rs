//! A replica that lost its connection resumes from its cursor: the host replays only
//! what it missed, and the result is the state a fresh snapshot gives.
use super::*;
use ox_desk_core::store::replica::ReplicaTransport;
use std::{io::BufRead as _, io::Write as _, os::unix::net::UnixStream, time::Duration};

/// One client connection to the engine: what the engine sends it, after its hello.
fn connect(
    engine: &mut Engine,
    id: u64,
    scope: &Scope,
    after: Option<Cursor>,
) -> std::sync::mpsc::Receiver<crate::transport::Packet> {
    let (peer, frames) = crate::transport::test_peer();
    engine.clients.insert(
        id,
        ClientState {
            update_lease: None,
            peer,
            version: None,
            prepared: None,
            subscription: None,
            catalog: false,
            watch_resources: false,
            terminal: false,
            surface: None,
        },
    );
    engine
        .request(
            id,
            Client::Hello {
                version: wire::VERSION,
            },
        )
        .unwrap();
    assert!(matches!(
        serde_json::from_slice(&frames.try_recv().unwrap()).unwrap(),
        Server::Hello { .. }
    ));
    engine
        .request(
            id,
            Client::Subscribe {
                scope: Some(scope.clone()),
                after,
                terminal: false,
            },
        )
        .unwrap();
    frames
}

/// A phone or desktop replica on the real transport. `host` is the far end of its
/// socket; events are applied with [`Phone::pump`].
struct Phone {
    store: Store,
    host: UnixStream,
    events: std::sync::mpsc::Receiver<LinkEvent>,
}

impl Phone {
    fn attach(scope: &Scope, after: Option<Cursor>) -> Self {
        let (client, host) = UnixStream::pair().unwrap();
        host.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let (send, events) = std::sync::mpsc::channel();
        let store = ReplicaTransport {
            request_prefix: "test-phone".into(),
            local: false,
            native_commands: true,
            worker_placement: true,
            git_diff_scopes: true,
            pr_watch: true,
            project_actions: true,
            transcript_search: true,
            quota_resume: true,
            execution_planner: true,
            memory_freshness: true,
            portable_task: true,
            after,
            terminal: false,
        }
        .attach(
            scope.clone(),
            std::io::BufReader::new(client.try_clone().unwrap()),
            client,
            move |event| {
                let _ = send.send(event);
            },
        )
        .unwrap();
        Self {
            store,
            host,
            events,
        }
    }
    /// Deliver what the engine sent this connection and apply it. Returns its bytes.
    fn deliver(&mut self, frames: &std::sync::mpsc::Receiver<crate::transport::Packet>) -> usize {
        let packets: Vec<_> = frames.try_iter().collect();
        for packet in &packets {
            self.host.write_all(packet).unwrap();
        }
        for _ in packets.iter().flat_map(|p| lines(p)) {
            let event = self.events.recv_timeout(Duration::from_secs(5)).unwrap();
            let _ = self.store.drain(vec![event], Instant::now());
        }
        packets.iter().map(|p| p.len()).sum()
    }
    fn close(&mut self) {
        self.host.shutdown(std::net::Shutdown::Both).unwrap();
        let event = self.events.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(matches!(event, LinkEvent::Closed { .. }));
        let _ = self.store.drain(vec![event], Instant::now());
    }
    /// The next client frame the replica wrote to the host.
    fn sent(&mut self) -> Client {
        let mut line = String::new();
        std::io::BufReader::new(&self.host)
            .read_line(&mut line)
            .unwrap();
        serde_json::from_str(&line).unwrap()
    }
}

fn change(engine: &mut Engine, scope: &Scope, seq: u64, changes: Vec<Change>) {
    engine
        .running
        .get_mut(scope)
        .expect("live scope")
        .store
        .apply(LinkEvent::Host(Box::new(Server::Delta {
            cursor: Cursor {
                epoch: "e".into(),
                seq,
            },
            scope: scope.clone(),
            changes,
        })));
    engine.process(scope, vec![], true).unwrap();
}

/// The frames in one packet: a replay is sent as one packet of several lines.
fn lines(packet: &[u8]) -> Vec<&[u8]> {
    packet.split_inclusive(|b| *b == b'\n').collect()
}

fn kinds(frames: &std::sync::mpsc::Receiver<crate::transport::Packet>) -> Vec<(String, usize)> {
    let packets: Vec<_> = frames.try_iter().collect();
    packets
        .iter()
        .flat_map(|p| lines(p))
        .map(|line| match serde_json::from_slice(line).unwrap() {
            Server::Snapshot { .. } => ("snapshot".into(), 0),
            Server::Delta { changes, .. } => ("delta".into(), changes.len()),
            other => panic!("unexpected frame {other:?}"),
        })
        .collect()
}

fn state(store: &Store, scope: &Scope) -> serde_json::Value {
    serde_json::to_value(store.host_snapshot(scope)).unwrap()
}

fn engine_with_lead(root: &Path) -> (Engine, Scope) {
    let (tx, _rx) = std::sync::mpsc::sync_channel(64);
    let mut engine = Engine::open(config(root), root, tx).unwrap();
    let (scope, _) = scopes(root);
    let (source, _) = live(
        &scope,
        vec![view(&scope, "lead", "running", "default")],
        &["lead"],
        vec![],
    );
    engine.running.insert(scope.clone(), source);
    (engine, scope)
}

#[test]
fn a_reconnect_within_the_ring_gets_only_the_missed_deltas_and_ends_where_a_snapshot_does() {
    let root = tempfile::tempdir().unwrap();
    let (mut engine, scope) = engine_with_lead(root.path());

    let first = connect(&mut engine, 1, &scope, None);
    let mut phone = Phone::attach(&scope, None);
    let snapshot_bytes = phone.deliver(&first);
    change(
        &mut engine,
        &scope,
        2,
        vec![Change::Asks {
            asks: vec![ask_view(7, "lead")],
        }],
    );
    phone.deliver(&first);
    assert_eq!(phone.store.asks().len(), 1);
    engine.clients.remove(&1);
    phone.close();
    // The person sees a closed link, but the replica keeps what it cleared.
    assert!(phone.store.asks().is_empty());
    let (at, cursor) = phone
        .store
        .resume_point()
        .expect("a closed replica resumes");
    assert_eq!(at, scope);
    // A client that stays connected sees what the phone misses.
    let watcher = connect(&mut engine, 9, &scope, None);
    let _ = watcher.try_iter().count();

    // What happens while the phone is away.
    let mut idle = view(&scope, "lead", "idle", "default");
    idle.title = "renamed while away".into();
    change(
        &mut engine,
        &scope,
        3,
        vec![Change::Session { session: idle }],
    );
    change(
        &mut engine,
        &scope,
        4,
        vec![Change::Asks {
            asks: vec![ask_view(7, "lead"), ask_view(8, "lead")],
        }],
    );

    let missed: Vec<_> = watcher.try_iter().collect();
    assert!(!missed.is_empty());
    let replay = connect(&mut engine, 2, &scope, Some(cursor.clone()));
    let mut resumed = Phone::attach(&scope, Some(cursor));
    let previous = &mut phone.store;
    resumed.store.recover_from(previous);
    let packets: Vec<_> = replay.try_iter().collect();
    let replayed: Vec<_> = packets.iter().flat_map(|p| lines(p)).collect();
    let missed: Vec<_> = missed.iter().flat_map(|p| lines(p)).collect();
    // Exactly the missed deltas, then an empty one that ends the replay.
    assert_eq!(replayed[..replayed.len() - 1], missed[..]);
    assert!(matches!(
        serde_json::from_slice(replayed.last().unwrap()).unwrap(),
        Server::Delta { changes, .. } if changes.is_empty()
    ));
    let (tx, again) = std::sync::mpsc::sync_channel(16);
    for packet in packets {
        tx.send(packet).unwrap();
    }
    let resume_bytes = resumed.deliver(&again);

    let fresh_frames = connect(&mut engine, 3, &scope, None);
    let mut fresh = Phone::attach(&scope, None);
    fresh.deliver(&fresh_frames);
    assert_eq!(state(&resumed.store, &scope), state(&fresh.store, &scope));
    assert_eq!(resumed.store.asks().len(), 2);
    assert_eq!(
        resumed.store.state(),
        &ox_desk_core::store::Connection::Ready
    );
    eprintln!("resume: snapshot {snapshot_bytes} B, replay {resume_bytes} B");
    assert!(resume_bytes < snapshot_bytes);

    // Live deltas keep applying on the resumed connection.
    let mut gone = view(&scope, "lead", "idle", "default");
    gone.title = "renamed after".into();
    change(
        &mut engine,
        &scope,
        5,
        vec![Change::Session { session: gone }],
    );
    resumed.deliver(&replay);
    fresh.deliver(&fresh_frames);
    assert_eq!(state(&resumed.store, &scope), state(&fresh.store, &scope));
}

#[test]
fn a_resume_the_host_cannot_replay_gets_a_snapshot() {
    let root = tempfile::tempdir().unwrap();
    let (mut engine, scope) = engine_with_lead(root.path());
    let first = connect(&mut engine, 1, &scope, None);
    let Server::Snapshot { cursor, .. } =
        serde_json::from_slice(&first.try_recv().unwrap()).unwrap()
    else {
        panic!("expected snapshot")
    };
    // The host restarted: another epoch.
    let restarted = Cursor {
        epoch: "an earlier boot".into(),
        ..cursor.clone()
    };
    let frames = connect(&mut engine, 2, &scope, Some(restarted));
    assert_eq!(kinds(&frames), [("snapshot".to_owned(), 0)]);
    // A cursor ahead of the host is not from this boot either.
    let ahead = Cursor {
        seq: cursor.seq + 10,
        ..cursor.clone()
    };
    let frames = connect(&mut engine, 3, &scope, Some(ahead));
    assert_eq!(kinds(&frames), [("snapshot".to_owned(), 0)]);
    // The ring moved past the cursor.
    let elsewhere = Scope {
        project: scope.project.join("elsewhere"),
        ..scope.clone()
    };
    for _ in 0..4097 {
        engine.broadcast(&elsewhere, vec![]).unwrap();
    }
    let frames = connect(&mut engine, 4, &scope, Some(cursor));
    assert_eq!(kinds(&frames), [("snapshot".to_owned(), 0)]);
}

#[test]
fn a_replica_that_cannot_continue_asks_for_a_snapshot_and_ignores_the_replay() {
    let root = tempfile::tempdir().unwrap();
    let (mut engine, scope) = engine_with_lead(root.path());
    let first = connect(&mut engine, 1, &scope, None);
    let mut phone = Phone::attach(&scope, None);
    phone.deliver(&first);
    // Still connected: a live replica is no resume point.
    assert!(phone.store.resume_point().is_none());
    engine.clients.remove(&1);
    phone.close();
    let (_, cursor) = phone.store.resume_point().unwrap();

    // Another scope's closed replica (a scope switch), or none at all, cannot be
    // continued: the new connection asks again without a cursor.
    let other = Scope {
        project: scope.project.join("other"),
        ..scope.clone()
    };
    let mut elsewhere = Phone::attach(&other, None);
    let replay = connect(&mut engine, 2, &scope, Some(cursor.clone()));
    let mut resumed = Phone::attach(&scope, Some(cursor));
    resumed.store.recover_from(&mut elsewhere.store);
    assert!(matches!(
        resumed.sent(),
        Client::Subscribe {
            scope: Some(sent),
            after: None,
            terminal: false,
        } if sent == scope
    ));
    let mut idle = view(&scope, "lead", "idle", "default");
    idle.title = "renamed".into();
    change(
        &mut engine,
        &scope,
        2,
        vec![Change::Session { session: idle }],
    );
    // The replay and the live delta arrive before the snapshot and apply to nothing.
    resumed.deliver(&replay);
    assert!(resumed.store.threads().is_empty());
    engine
        .request(
            2,
            Client::Subscribe {
                scope: Some(scope.clone()),
                after: None,
                terminal: false,
            },
        )
        .unwrap();
    resumed.deliver(&replay);
    let fresh_frames = connect(&mut engine, 3, &scope, None);
    let mut fresh = Phone::attach(&scope, None);
    fresh.deliver(&fresh_frames);
    assert_eq!(state(&resumed.store, &scope), state(&fresh.store, &scope));
    assert!(!resumed.store.threads().is_empty());
}

#[test]
fn a_resume_that_missed_nothing_gets_one_empty_delta_and_keeps_what_the_close_cleared() {
    let root = tempfile::tempdir().unwrap();
    let (mut engine, scope) = engine_with_lead(root.path());
    let first = connect(&mut engine, 1, &scope, None);
    let mut phone = Phone::attach(&scope, None);
    phone.deliver(&first);
    change(
        &mut engine,
        &scope,
        2,
        vec![Change::Asks {
            asks: vec![ask_view(7, "lead")],
        }],
    );
    phone.deliver(&first);
    let before = state(&phone.store, &scope);
    engine.clients.remove(&1);
    phone.close();
    assert!(phone.store.asks().is_empty());
    assert_ne!(phone.store.state(), &ox_desk_core::store::Connection::Ready);

    let (_, cursor) = phone.store.resume_point().unwrap();
    let replay = connect(&mut engine, 2, &scope, Some(cursor.clone()));
    let mut resumed = Phone::attach(&scope, Some(cursor));
    resumed.store.recover_from(&mut phone.store);
    assert_eq!(kinds(&replay), [("delta".to_owned(), 0)]);
    let (tx, again) = std::sync::mpsc::sync_channel(1);
    tx.send(
        crate::transport::encode(&Server::Delta {
            cursor: engine.replay.cursor.clone(),
            scope: scope.clone(),
            changes: vec![],
        })
        .unwrap(),
    )
    .unwrap();
    resumed.deliver(&again);
    assert_eq!(resumed.store.asks().len(), 1);
    assert_eq!(
        resumed.store.state(),
        &ox_desk_core::store::Connection::Ready
    );
    assert_eq!(state(&resumed.store, &scope), before);
    let fresh_frames = connect(&mut engine, 3, &scope, None);
    let mut fresh = Phone::attach(&scope, None);
    fresh.deliver(&fresh_frames);
    assert_eq!(state(&resumed.store, &scope), state(&fresh.store, &scope));
    // The resumed replica keeps its cursor and is not resumable while connected.
    assert!(resumed.store.resume_point().is_none());
}

#[test]
fn a_replay_longer_than_the_connection_queue_arrives_whole_for_scoped_and_scopeless_resumes() {
    let root = tempfile::tempdir().unwrap();
    let (mut engine, scope) = engine_with_lead(root.path());
    // A scope whose snapshot outweighs the gap, so the scoped resume takes the
    // replay wherever the test runs (the frames carry the temporary path).
    let mut ask = ask_view(7, "lead");
    ask.detail = "x".repeat(512 * 1024);
    change(
        &mut engine,
        &scope,
        2,
        vec![Change::Asks { asks: vec![ask] }],
    );
    let before = engine.replay.cursor.clone();
    // More missed frames than a connection's queue holds (256): queued one by one,
    // they evicted the client as a slow subscriber.
    for _ in 0..300 {
        engine.broadcast(&scope, vec![]).unwrap();
    }
    let frames = connect(&mut engine, 1, &scope, Some(before.clone()));
    let received = kinds(&frames);
    assert_eq!(received.len(), 301);
    assert!(received.iter().all(|(kind, _)| kind == "delta"));
    assert!(engine.clients.contains_key(&1));

    // The web push gateway resumes without a scope and must not lose what it missed.
    let (peer, frames) = crate::transport::test_peer();
    engine.clients.insert(
        2,
        ClientState {
            update_lease: None,
            peer,
            version: None,
            prepared: None,
            subscription: None,
            catalog: false,
            watch_resources: false,
            terminal: false,
            surface: None,
        },
    );
    engine
        .request(
            2,
            Client::Hello {
                version: wire::VERSION,
            },
        )
        .unwrap();
    let _ = frames.try_recv().unwrap();
    engine
        .request(
            2,
            Client::Subscribe {
                scope: None,
                after: Some(before),
                terminal: false,
            },
        )
        .unwrap();
    let received = kinds(&frames);
    assert_eq!(received.len(), 300, "no closing delta without a scope");
    assert!(received.iter().all(|(kind, _)| kind == "delta"));
    assert!(engine.clients.contains_key(&2));
}

#[test]
fn a_gap_whose_replay_outweighs_the_snapshot_gets_the_snapshot_but_push_still_gets_deltas() {
    let root = tempfile::tempdir().unwrap();
    let (mut engine, scope) = engine_with_lead(root.path());
    let before = engine.replay.cursor.clone();
    // A short gap is replayed.
    let mut ask = ask_view(7, "lead");
    ask.detail = "x".repeat(16 * 1024);
    engine
        .broadcast(
            &scope,
            vec![Change::Asks {
                asks: vec![ask.clone()],
            }],
        )
        .unwrap();
    let frames = connect(&mut engine, 1, &scope, Some(before.clone()));
    assert_eq!(
        kinds(&frames),
        [("delta".to_owned(), 1), ("delta".to_owned(), 0)]
    );
    // A long one carries more than the scope's whole snapshot.
    for _ in 0..20 {
        engine
            .broadcast(
                &scope,
                vec![Change::Asks {
                    asks: vec![ask.clone()],
                }],
            )
            .unwrap();
    }
    let snapshot = engine
        .snapshot_packet(Some(&scope), wire::VERSION, None)
        .unwrap()
        .unwrap();
    assert!(snapshot.len() < 21 * 16 * 1024);
    let frames = connect(&mut engine, 2, &scope, Some(before.clone()));
    assert_eq!(kinds(&frames), [("snapshot".to_owned(), 0)]);

    // The web push gateway needs the deltas themselves to raise alerts.
    let (peer, frames) = crate::transport::test_peer();
    engine.clients.insert(
        3,
        ClientState {
            update_lease: None,
            peer,
            version: None,
            prepared: None,
            subscription: None,
            catalog: false,
            watch_resources: false,
            terminal: false,
            surface: None,
        },
    );
    engine
        .request(
            3,
            Client::Hello {
                version: wire::VERSION,
            },
        )
        .unwrap();
    let _ = frames.try_recv().unwrap();
    engine
        .request(
            3,
            Client::Subscribe {
                scope: None,
                after: Some(before),
                terminal: false,
            },
        )
        .unwrap();
    let received = kinds(&frames);
    assert_eq!(received.len(), 21);
    assert!(received.iter().all(|(kind, _)| kind == "delta"));
}

#[test]
fn a_client_with_an_open_thread_compares_replay_to_the_snapshot_and_transferred_tail() {
    let root = tempfile::tempdir().unwrap();
    let (mut engine, scope) = engine_with_lead(root.path());
    // The thread a client shows: a snapshot carries none of its items, so after one
    // the client reads its tail again.
    let items = (0..150)
        .map(|n| wire::TimelineItem {
            turn: "turn".into(),
            id: format!("reply-{n}"),
            role: "assistant".into(),
            text: format!("{n} {}", "word ".repeat(200)),
            revision: 1,
            detail: json!({}),
        })
        .collect();
    engine
        .running
        .get_mut(&scope)
        .unwrap()
        .state
        .transcripts
        .insert(
            "lead".into(),
            wire::Timeline {
                items,
                detail: json!({}),
                ..Default::default()
            },
        );
    let before = engine.replay.cursor.clone();
    let mut ask = ask_view(7, "lead");
    ask.detail = "x".repeat(16 * 1024);
    for _ in 0..5 {
        engine
            .broadcast(
                &scope,
                vec![Change::Asks {
                    asks: vec![ask.clone()],
                }],
            )
            .unwrap();
    }
    let snapshot = engine
        .snapshot_packet(Some(&scope), wire::VERSION, None)
        .unwrap()
        .unwrap();
    // The byte-budgeted tail is cheap to read again, so a snapshot wins.
    assert!(snapshot.len() + engine.largest_tail(&scope) < 5 * 16 * 1024);
    let frames = connect(&mut engine, 1, &scope, Some(before.clone()));
    assert_eq!(kinds(&frames), [("snapshot".to_owned(), 0)]);

    // A single oversized latest reply still comes through whole. Replaying is
    // cheaper than reading that reply again along with the snapshot.
    engine
        .running
        .get_mut(&scope)
        .unwrap()
        .state
        .transcripts
        .get_mut("lead")
        .unwrap()
        .items
        .last_mut()
        .unwrap()
        .text = "word ".repeat(20_000);
    assert!(engine.largest_tail(&scope) > 5 * 16 * 1024);
    let frames = connect(&mut engine, 2, &scope, Some(before));
    let received = kinds(&frames);
    assert_eq!(received.len(), 6, "{received:?}");
    assert!(received.iter().all(|(kind, _)| kind == "delta"));
}
