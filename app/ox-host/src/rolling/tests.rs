//! A public connection against fake engines: which engine serves which client,
//! and where a request that belongs to one release goes.
use super::{
    Backend, Pool, accepts,
    bridge::{Streams, serve},
    ownership::{Ownership, Slot},
};
use ox_desk_core::{
    host_protocol::{self as wire, Client, FleetSummary, Scope, Server},
    origin::ExternalCaller,
    runtime::{Route, Runtime},
};
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Write},
    os::unix::net::{UnixListener, UnixStream},
    path::Path,
    sync::{Arc, Mutex, mpsc},
    thread,
    time::Duration,
};

fn pool(state: &Path, selected: Option<Backend>) -> Arc<Pool> {
    Arc::new(Pool {
        state: state.into(),
        socket_dir: state.into(),
        local: state.join("release-local"),
        selected: Mutex::new(selected.map(Arc::new)),
        transition: Mutex::new(()),
        listeners: Default::default(),
        owners: Ownership::open(state).unwrap(),
        bridges: Default::default(),
        public: state.join("public.sock"),
        ranges: Default::default(),
        switching: Default::default(),
    })
}

fn backend(socket: &Path, admission: Slot) -> Backend {
    Backend {
        generation: "/store/release-new".into(),
        version: "new".into(),
        primary_at_selection: "/store/release-local".into(),
        admission,
        socket: socket.into(),
        extra: Default::default(),
    }
}

fn hello() -> Value {
    serde_json::to_value(Server::Hello {
        version: wire::VERSION,
        capabilities: vec![],
        routes: vec![],
        projects: vec![],
        host: None,
    })
    .unwrap()
}

fn line(stream: &mut BufReader<UnixStream>) -> Value {
    let mut bytes = Vec::new();
    stream.read_until(b'\n', &mut bytes).unwrap();
    serde_json::from_slice(&bytes).unwrap_or(Value::Null)
}

fn send(stream: &mut UnixStream, frame: &Value) {
    let mut bytes = serde_json::to_vec(frame).unwrap();
    bytes.push(b'\n');
    stream.write_all(&bytes).unwrap();
}

/// A fake engine: answers its hello with `greeting`, then reports every frame.
fn engine(listener: UnixListener, greeting: Value) -> mpsc::Receiver<(Value, UnixStream)> {
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let stream = stream.unwrap();
            let greeting = greeting.clone();
            let tx = tx.clone();
            thread::spawn(move || {
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let first = line(&mut reader);
                assert_eq!(first["type"], "hello", "{first}");
                let mut writer = stream.try_clone().unwrap();
                send(&mut writer, &greeting);
                loop {
                    let frame = line(&mut reader);
                    if frame.is_null() || tx.send((frame, writer.try_clone().unwrap())).is_err() {
                        return;
                    }
                }
            });
        }
    });
    rx
}

struct Connection {
    public: UnixStream,
    reader: BufReader<UnixStream>,
    local: BufReader<UnixStream>,
    local_writer: UnixStream,
}

fn connect(pool: Arc<Pool>) -> Connection {
    let (public, outside) = UnixStream::pair().unwrap();
    let (local, engine_side) = UnixStream::pair().unwrap();
    for s in [&outside, &engine_side] {
        s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    }
    thread::spawn(move || {
        let _ = serve(
            pool,
            Streams {
                public,
                local,
                remote: None,
            },
        );
    });
    Connection {
        reader: BufReader::new(outside.try_clone().unwrap()),
        public: outside,
        local_writer: engine_side.try_clone().unwrap(),
        local: BufReader::new(engine_side),
    }
}

fn scope(root: &Path) -> Scope {
    Scope {
        project: root.into(),
        route: Route::CODEX_SUBSCRIPTION,
    }
}

fn caller(root: &Path) -> ExternalCaller {
    ExternalCaller {
        project: root.into(),
        runtime: Runtime::Claude,
        session: Some("terminal".into()),
        launch: "launch-1".into(),
    }
}

#[test]
fn a_client_only_the_selected_release_accepts_is_passed_through_unparsed() {
    let root = tempfile::tempdir().unwrap();
    let socket = root.path().join("new.sock");
    let remote = engine(UnixListener::bind(&socket).unwrap(), hello());
    let mut c = connect(pool(root.path(), Some(backend(&socket, Slot::Secondary))));
    // The primary refuses this version; the selected release answers it.
    send(
        &mut c.public,
        &json!({"type": "hello", "version": wire::MIN_VERSION - 1}),
    );
    assert_eq!(line(&mut c.reader)["type"], "hello");
    send(
        &mut c.public,
        &json!({"type": "a_frame_from_a_newer_protocol", "x": 1}),
    );
    let (frame, mut writer) = remote.recv_timeout(Duration::from_secs(10)).unwrap();
    assert_eq!(frame["type"], "a_frame_from_a_newer_protocol");
    send(
        &mut writer,
        &json!({"type": "a_reply_from_a_newer_protocol"}),
    );
    assert_eq!(line(&mut c.reader)["type"], "a_reply_from_a_newer_protocol");
    // The primary's engine never saw this connection's frames.
    c.local
        .get_ref()
        .set_read_timeout(Some(Duration::from_millis(200)))
        .unwrap();
    assert!(line(&mut c.local).is_null());
}

#[test]
fn a_client_the_selected_release_refuses_is_served_by_the_primary_alone() {
    let root = tempfile::tempdir().unwrap();
    let socket = root.path().join("new.sock");
    let refusal = serde_json::to_value(Server::Error {
        id: None,
        message: wire::version_mismatch(wire::VERSION + 1, wire::VERSION),
    })
    .unwrap();
    let remote = engine(UnixListener::bind(&socket).unwrap(), refusal);
    let pool = pool(root.path(), Some(backend(&socket, Slot::Secondary)));
    let mut c = connect(pool.clone());
    send(
        &mut c.public,
        &json!({"type": "hello", "version": wire::VERSION}),
    );
    assert_eq!(line(&mut c.local)["type"], "hello");
    send(&mut c.local_writer, &hello());
    assert_eq!(line(&mut c.reader)["type"], "hello");
    // A new conversation from this client starts on the primary, which owns it.
    let scope = scope(root.path());
    let act = serde_json::to_value(Client::Act {
        id: "first".into(),
        scope: scope.clone(),
        action: ox_desk_core::actions::Action::SendText(None, "hi".into()),
        approval: None,
    })
    .unwrap();
    send(&mut c.public, &act);
    assert_eq!(line(&mut c.local)["id"], "first");
    let opened = serde_json::to_value(Server::Opened {
        id: "first".into(),
        scope: scope.clone(),
        thread: "thread-1".into(),
    })
    .unwrap();
    send(&mut c.local_writer, &opened);
    assert_eq!(line(&mut c.reader)["thread"], "thread-1");
    assert_eq!(
        pool.owners.thread_owner("thread-1").unwrap(),
        Some(Slot::Primary)
    );
    assert!(remote.recv_timeout(Duration::from_millis(200)).is_err());
}

#[test]
fn work_of_the_other_release_is_refused_rather_than_sent_to_the_primary() {
    let root = tempfile::tempdir().unwrap();
    let pool = pool(root.path(), None);
    let scope = scope(root.path());
    pool.owners
        .bind(&scope, "native", "elsewhere", Slot::Secondary)
        .unwrap();
    pool.owners
        .bind_gateway(&caller(root.path()), Slot::Secondary)
        .unwrap();
    let mut c = connect(pool);
    send(
        &mut c.public,
        &json!({"type": "hello", "version": wire::VERSION}),
    );
    assert_eq!(line(&mut c.local)["type"], "hello");
    let refused = |c: &mut Connection, frame: Client| {
        send(&mut c.public, &serde_json::to_value(frame).unwrap());
        line(&mut c.reader)
    };
    // Job numbers come from the other engine's ledger; here they name other workers.
    let reply = refused(
        &mut c,
        Client::WorkerCall {
            id: "status".into(),
            caller: caller(root.path()),
            call: ox_desk_core::origin::ParentCall::Cancel { job_id: 1 },
        },
    );
    assert_eq!(
        (reply["type"].as_str(), reply["id"].as_str()),
        (Some("worker_reply"), Some("status"))
    );
    assert!(reply["error"].as_str().unwrap().contains("reconnecting"));
    let reply = refused(
        &mut c,
        Client::MessageSession {
            id: "message".into(),
            thread: "elsewhere".into(),
            text: "hello".into(),
        },
    );
    assert!(reply["error"].as_str().unwrap().contains("reconnecting"));
    let reply = refused(
        &mut c,
        Client::Act {
            id: "send".into(),
            scope: scope.clone(),
            action: ox_desk_core::actions::Action::SendText(Some("elsewhere".into()), "hi".into()),
            approval: None,
        },
    );
    assert_eq!(
        (reply["type"].as_str(), reply["id"].as_str()),
        (Some("error"), Some("send"))
    );
    // The connection stays open for the primary's own work.
    send(&mut c.public, &json!({"type": "list_processes", "id": "p"}));
    assert_eq!(line(&mut c.local)["type"], "list_processes");
}

#[test]
fn a_merged_connection_routes_gateways_and_threads_and_joins_fleet_cards() {
    let root = tempfile::tempdir().unwrap();
    let socket = root.path().join("new.sock");
    let remote = engine(UnixListener::bind(&socket).unwrap(), hello());
    let pool = pool(root.path(), Some(backend(&socket, Slot::Secondary)));
    pool.owners
        .bind(&scope(root.path()), "native", "old-thread", Slot::Primary)
        .unwrap();
    let mut c = connect(pool.clone());
    send(
        &mut c.public,
        &json!({"type": "hello", "version": wire::VERSION}),
    );
    assert_eq!(line(&mut c.local)["type"], "hello");
    send(&mut c.local_writer, &hello());
    assert_eq!(line(&mut c.reader)["type"], "hello");
    let next_remote = || remote.recv_timeout(Duration::from_secs(10)).unwrap();
    // A gateway's first worker starts where new conversations start; later calls follow.
    let start = ox_desk_core::origin::WorkerStart::parse_command(
        "parent",
        "/worker codex:fixture/demo --write fix the tests",
    )
    .unwrap()
    .unwrap();
    send(
        &mut c.public,
        &serde_json::to_value(Client::WorkerLaunch {
            id: "w".into(),
            caller: caller(root.path()),
            start,
        })
        .unwrap(),
    );
    let (launch, _) = next_remote();
    assert_eq!(launch["type"], "worker_launch");
    send(
        &mut c.public,
        &serde_json::to_value(Client::WorkerCall {
            id: "s".into(),
            caller: caller(root.path()),
            call: ox_desk_core::origin::ParentCall::Status { job_id: 1 },
        })
        .unwrap(),
    );
    assert_eq!(next_remote().0["id"], "s");
    // A message to a conversation the primary owns stays on the primary.
    send(
        &mut c.public,
        &serde_json::to_value(Client::MessageSession {
            id: "m".into(),
            thread: "old-thread".into(),
            text: "hello".into(),
        })
        .unwrap(),
    );
    assert_eq!(line(&mut c.local)["id"], "m");
    // One fleet card: both engines' activity, the primary's resources.
    send(
        &mut c.public,
        &json!({"type": "fleet_summary", "id": "fleet"}),
    );
    let (asked, mut writer) = next_remote();
    let local_asked = line(&mut c.local);
    assert_eq!(asked["id"], local_asked["id"]);
    assert_ne!(asked["id"], "fleet");
    let card = |approvals, running| {
        let mut summary = FleetSummary::default();
        summary.activity.approvals = approvals;
        summary.activity.running = running;
        serde_json::to_value(Server::FleetSummary {
            id: asked["id"].as_str().unwrap().into(),
            summary,
        })
        .unwrap()
    };
    send(&mut writer, &card(1, 2));
    send(&mut c.local_writer, &card(0, 1));
    let joined = line(&mut c.reader);
    assert_eq!(joined["id"], "fleet");
    assert_eq!(
        joined["summary"]["activity"],
        json!({"approvals": 1, "running": 3})
    );
}

#[test]
fn a_protocol_range_must_include_the_version_a_host_greets_with() {
    assert!(accepts(
        Some((wire::MIN_VERSION, wire::VERSION)),
        wire::VERSION
    ));
    assert!(!accepts(
        Some((wire::VERSION + 1, wire::VERSION + 1)),
        wire::VERSION
    ));
    // A package from before rolling handoffs cannot say; it is not trusted beside one.
    assert!(!accepts(None, wire::VERSION));
}

#[test]
fn a_selection_record_keeps_fields_a_newer_release_wrote() {
    let mut record =
        serde_json::to_value(backend(Path::new("/run/g.sock"), Slot::Secondary)).unwrap();
    record["drain"] = json!({"newer": true});
    let read: Backend = serde_json::from_value(record.clone()).unwrap();
    assert_eq!(serde_json::to_value(&read).unwrap(), record);
}

#[test]
fn ownership_is_decided_once_and_found_by_thread_alone() {
    let root = tempfile::tempdir().unwrap();
    let owners = Ownership::open(root.path()).unwrap();
    let scope = scope(root.path());
    assert_eq!(
        owners.bind(&scope, "native", "t", Slot::Secondary).unwrap(),
        Slot::Secondary
    );
    assert_eq!(
        owners.bind(&scope, "native", "t", Slot::Primary).unwrap(),
        Slot::Secondary
    );
    // A second opening, as after a restart or by the other engine, reads the same.
    let again = Ownership::open(root.path()).unwrap();
    assert_eq!(again.thread_owner("t").unwrap(), Some(Slot::Secondary));
    assert!(again.ensure_writer(&scope, "t", Slot::Primary).is_err());
    assert_eq!(again.thread_owner("unknown").unwrap(), None);
    let gateway = caller(root.path());
    assert_eq!(again.gateway_owner(&gateway).unwrap(), None);
    assert_eq!(
        again.bind_gateway(&gateway, Slot::Primary).unwrap(),
        Slot::Primary
    );
    assert_eq!(
        owners.bind_gateway(&gateway, Slot::Secondary).unwrap(),
        Slot::Primary
    );
}
