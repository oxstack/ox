//! A public connection against fake engines: which engine serves which client,
//! and where a request that belongs to one release goes.
use super::{
    Backend, Pool, accepts,
    bridge::{Streams, serve},
    ownership::{Ownership, Slot},
};
use ox_desk_core::{
    host_protocol::{self as wire, Client, FleetSummary, Scope, ScopeState, Server},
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
        draining: Default::default(),
        resumable: Default::default(),
    })
}

fn backend(socket: &Path, admission: Slot) -> Backend {
    Backend {
        generation: "/store/release-new".into(),
        version: "new".into(),
        primary_at_selection: "/store/release-local".into(),
        admission,
        socket: socket.into(),
        absorb: false,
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

/// The bridge looks owners up by canonical scope. On macOS a temporary directory
/// is under `/var`, a link to `/private/var`.
fn scope(root: &Path) -> Scope {
    Scope {
        project: root.canonicalize().unwrap_or_else(|_| root.into()),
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
    // The selected engine does not answer, so this connection has the primary alone.
    let pool = pool(
        root.path(),
        Some(backend(&root.path().join("gone.sock"), Slot::Secondary)),
    );
    let scope = scope(root.path());
    pool.owners
        .bind(&scope, "native", "elsewhere", Slot::Secondary)
        .unwrap();
    pool.owners
        .bind_gateway(&caller(root.path()), Slot::Secondary)
        .unwrap();
    let mut c = connect(pool.clone());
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
    // Once no second engine is selected, its old records route nothing.
    *pool.selected.lock().unwrap() = None;
    send(
        &mut c.public,
        &serde_json::to_value(Client::MessageSession {
            id: "again".into(),
            thread: "elsewhere".into(),
            text: "hello".into(),
        })
        .unwrap(),
    );
    assert_eq!(line(&mut c.local)["id"], "again");
}

#[test]
fn a_merged_connection_routes_gateways_and_threads_and_joins_fleet_cards() {
    let root = tempfile::tempdir().unwrap();
    let socket = root.path().join("new.sock");
    let mut old = hello();
    old["version"] = json!(12);
    let remote = engine(UnixListener::bind(&socket).unwrap(), old);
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
    let mut current = hello();
    current["capabilities"] = json!([wire::CLIENT_CAPABILITIES]);
    send(&mut c.local_writer, &current);
    assert_eq!(line(&mut c.reader)["type"], "hello");
    let next_remote = || remote.recv_timeout(Duration::from_secs(10)).unwrap();
    send(
        &mut c.public,
        &json!({"type":"capabilities","capabilities":["merge_patch"]}),
    );
    assert_eq!(line(&mut c.local)["type"], "capabilities");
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
    // Without a second engine the primary writes no records at all.
    assert!(again.ensure_writer(&scope, "u", Slot::Primary).is_ok());
    assert_eq!(again.thread_owner("u").unwrap(), None);
    std::fs::write(root.path().join("session-generation.json"), "{}").unwrap();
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

/// A client both engines accept, with the selected engine reachable at `socket`.
fn merged(pool: Arc<Pool>) -> Connection {
    let mut c = connect(pool);
    send(
        &mut c.public,
        &json!({"type": "hello", "version": wire::VERSION}),
    );
    assert_eq!(line(&mut c.local)["type"], "hello");
    send(&mut c.local_writer, &hello());
    assert_eq!(line(&mut c.reader)["type"], "hello");
    c
}

fn act(id: &str, scope: &Scope, action: ox_desk_core::actions::Action) -> Value {
    serde_json::to_value(Client::Act {
        id: id.into(),
        scope: scope.clone(),
        action,
        approval: None,
    })
    .unwrap()
}

#[test]
fn handoffs_moves_and_the_palette_go_to_the_engine_that_holds_them() {
    use ox_desk_core::actions::Action;
    let root = tempfile::tempdir().unwrap();
    let socket = root.path().join("new.sock");
    let remote = engine(UnixListener::bind(&socket).unwrap(), hello());
    let pool = pool(root.path(), Some(backend(&socket, Slot::Secondary)));
    let scope = scope(root.path());
    pool.owners
        .bind(&scope, "native", "new-thread", Slot::Secondary)
        .unwrap();
    pool.owners
        .bind(&scope, "native", "old-thread", Slot::Primary)
        .unwrap();
    let secondary = root.path().join("session-generations/secondary");
    let transfer = uuid::Uuid::new_v4();
    std::fs::create_dir_all(secondary.join("handoff-exports")).unwrap();
    std::fs::write(
        secondary.join(format!("handoff-exports/{transfer}.json")),
        "{}",
    )
    .unwrap();
    std::fs::write(
        secondary.join("session-moves-v1.json"),
        json!({"host": uuid::Uuid::nil(), "moves": {"move-new": {}}}).to_string(),
    )
    .unwrap();
    pool.owners
        .bind(&scope, "handoff", "received", Slot::Secondary)
        .unwrap();
    let mut c = merged(pool);
    let next_remote = || remote.recv_timeout(Duration::from_secs(10)).unwrap().0;
    let prepare = |source: &str| {
        serde_json::to_value(Client::PrepareRemoteHandoff {
            id: format!("prepare-{source}"),
            scope: scope.clone(),
            start: ox_desk_core::handoff::HandoffStart {
                host: None,
                source: source.into(),
                runtime: Runtime::Codex,
                model: None,
                mode: Default::default(),
                request: "continue".into(),
                yolo_confirmed: false,
            },
            target_host: "studio".into(),
            window: None,
        })
        .unwrap()
    };
    send(&mut c.public, &prepare("new-thread"));
    assert_eq!(next_remote()["id"], "prepare-new-thread");
    send(&mut c.public, &prepare("old-thread"));
    assert_eq!(line(&mut c.local)["id"], "prepare-old-thread");
    let page = |id: &str, transfer: String| {
        serde_json::to_value(Client::ReadHandoffPage {
            id: id.into(),
            broker: None,
            source_host: "laptop".into(),
            target_host: "studio".into(),
            scope: scope.clone(),
            transfer,
            page: wire::HandoffPage {
                ancestor: None,
                item: None,
                after: None,
                limit: None,
            },
        })
        .unwrap()
    };
    send(&mut c.public, &page("page-new", transfer.to_string()));
    assert_eq!(next_remote()["id"], "page-new");
    send(
        &mut c.public,
        &page("page-old", uuid::Uuid::new_v4().to_string()),
    );
    assert_eq!(line(&mut c.local)["id"], "page-old");
    send(
        &mut c.public,
        &serde_json::to_value(Client::InspectHandoffTarget {
            id: "received".into(),
            scope: scope.clone(),
        })
        .unwrap(),
    );
    assert_eq!(next_remote()["id"], "received");
    send(
        &mut c.public,
        &act("check-new", &scope, Action::CheckMove("move-new".into())),
    );
    assert_eq!(next_remote()["id"], "check-new");
    send(
        &mut c.public,
        &act("cancel-old", &scope, Action::CancelMove("move-old".into())),
    );
    assert_eq!(line(&mut c.local)["id"], "cancel-old");
    // The palette shows in the scope detail of the engine that starts new
    // conversations, so its search runs there.
    send(
        &mut c.public,
        &act("palette", &scope, Action::PaletteSearch("model".into())),
    );
    assert_eq!(next_remote()["id"], "palette");
}

#[test]
fn the_second_engine_can_restart_without_closing_a_merged_connection() {
    use ox_desk_core::actions::Action;
    let root = tempfile::tempdir().unwrap();
    let socket = root.path().join("new.sock");
    let remote = engine(UnixListener::bind(&socket).unwrap(), hello());
    let pool = pool(root.path(), Some(backend(&socket, Slot::Secondary)));
    let scope = scope(root.path());
    pool.owners
        .bind(&scope, "native", "new-thread", Slot::Secondary)
        .unwrap();
    let mut c = merged(pool);
    send(
        &mut c.public,
        &json!({"type": "surface", "surface": "desktop"}),
    );
    let (_, writer) = remote.recv_timeout(Duration::from_secs(10)).unwrap();
    assert_eq!(line(&mut c.local)["type"], "surface");
    // The engine's connection drops, as when the process exits.
    writer.shutdown(std::net::Shutdown::Both).unwrap();
    thread::sleep(Duration::from_millis(200));
    send(
        &mut c.public,
        &act(
            "send",
            &scope,
            Action::SendText(Some("new-thread".into()), "hi".into()),
        ),
    );
    let reply = line(&mut c.reader);
    assert_eq!(
        (reply["type"].as_str(), reply["id"].as_str()),
        (Some("error"), Some("send"))
    );
    assert!(reply["message"].as_str().unwrap().contains("reconnecting"));
    // The connection greets the engine again and tells it what this client is.
    let (again, _) = remote.recv_timeout(Duration::from_secs(10)).unwrap();
    assert_eq!(again["type"], "surface");
    send(
        &mut c.public,
        &act(
            "retry",
            &scope,
            Action::SendText(Some("new-thread".into()), "hi".into()),
        ),
    );
    assert_eq!(
        remote.recv_timeout(Duration::from_secs(10)).unwrap().0["id"],
        "retry"
    );
}

#[test]
fn a_request_after_a_new_selection_goes_to_the_new_engine() {
    use ox_desk_core::actions::Action;
    let root = tempfile::tempdir().unwrap();
    let first = root.path().join("first.sock");
    let second = root.path().join("second.sock");
    let old = engine(UnixListener::bind(&first).unwrap(), hello());
    let new = engine(UnixListener::bind(&second).unwrap(), hello());
    let pool = pool(root.path(), Some(backend(&first, Slot::Secondary)));
    let scope = scope(root.path());
    let mut c = merged(pool.clone());
    // The other engine was replaced; this connection has not heard of it yet.
    let mut replacement = backend(&second, Slot::Secondary);
    replacement.generation = "/store/release-newer".into();
    *pool.selected.lock().unwrap() = Some(Arc::new(replacement));
    send(
        &mut c.public,
        &act("draft", &scope, Action::SendText(None, "hi".into())),
    );
    assert_eq!(
        new.recv_timeout(Duration::from_secs(10)).unwrap().0["id"],
        "draft"
    );
    assert!(old.recv_timeout(Duration::from_millis(200)).is_err());
}

#[test]
fn the_second_engines_approval_ids_keep_what_clients_read_from_them() {
    use ox_desk_core::runtime::RequestId;
    for native in [
        RequestId::Text(format!("{}7", ox_desk_core::asks::YOLO_REQUEST_PREFIX)),
        RequestId::Text("plain".into()),
        RequestId::Number(3),
    ] {
        let public = super::views::public_id_for_test(&native);
        assert_ne!(public, native);
        assert_eq!(super::views::native_id(&public), Some(native.clone()));
        if let RequestId::Text(text) = &native {
            let RequestId::Text(public) = &public else {
                panic!("text stays text")
            };
            assert!(public.starts_with(text.as_str()));
        }
    }
}

#[test]
fn a_client_resumes_a_merged_connection_from_its_public_cursor() {
    let root = tempfile::tempdir().unwrap();
    let socket = root.path().join("new.sock");
    let remote = engine(UnixListener::bind(&socket).unwrap(), hello());
    let pool = pool(root.path(), Some(backend(&socket, Slot::Secondary)));
    let scope = scope(root.path());
    let cursor = |epoch: &str, seq| wire::Cursor {
        epoch: epoch.into(),
        seq,
    };
    let subscribe = |after: Option<wire::Cursor>| {
        serde_json::to_value(Client::Subscribe {
            scope: Some(scope.clone()),
            after,
            terminal: false,
        })
        .unwrap()
    };
    let snapshot = |epoch: &str| {
        serde_json::to_value(Server::Snapshot {
            cursor: cursor(epoch, 1),
            scopes: vec![],
        })
        .unwrap()
    };
    let delta = |epoch: &str, seq, changes: Vec<wire::Change>| {
        serde_json::to_value(Server::Delta {
            cursor: cursor(epoch, seq),
            scope: scope.clone(),
            changes,
        })
        .unwrap()
    };
    let mut c = merged(pool.clone());
    send(&mut c.public, &subscribe(None));
    let (asked, mut writer) = remote.recv_timeout(Duration::from_secs(10)).unwrap();
    assert!(asked["after"].is_null());
    assert!(line(&mut c.local)["after"].is_null());
    send(&mut writer, &snapshot("remote"));
    send(&mut c.local_writer, &snapshot("local"));
    let joined = line(&mut c.reader);
    assert_eq!(joined["type"], "snapshot");
    let epoch = joined["cursor"]["epoch"].as_str().unwrap().to_owned();
    send(
        &mut writer,
        &delta(
            "remote",
            2,
            vec![wire::Change::Sessions { sessions: vec![] }],
        ),
    );
    let seen = line(&mut c.reader);
    assert_eq!(seen["cursor"], json!({"epoch": epoch, "seq": 2}));
    drop(c);
    // The bridge leaves its cursors with the pool once the connection is gone.
    let until = std::time::Instant::now() + Duration::from_secs(10);
    while pool.resumable.lock().unwrap().is_empty() {
        assert!(std::time::Instant::now() < until);
        thread::sleep(Duration::from_millis(20));
    }
    let mut c = merged(pool);
    send(&mut c.public, &subscribe(Some(cursor(&epoch, 2))));
    let (asked, mut writer) = remote.recv_timeout(Duration::from_secs(10)).unwrap();
    assert_eq!(asked["after"], json!({"epoch": "remote", "seq": 2}));
    assert_eq!(
        line(&mut c.local)["after"],
        json!({"epoch": "local", "seq": 1})
    );
    // Each engine ends its replay with an empty delta; the client gets one.
    send(&mut writer, &delta("remote", 2, vec![]));
    send(&mut c.local_writer, &delta("local", 1, vec![]));
    let end = line(&mut c.reader);
    assert_eq!(end["type"], "delta");
    assert_eq!(end["changes"], json!([]));
    assert_eq!(end["cursor"], json!({"epoch": epoch, "seq": 3}));
}

#[test]
fn queue_capabilities_and_updates_follow_the_owner_across_admission() {
    use ox_desk_core::{
        actions::Action,
        links::LinkEvent,
        mentions::QueuedPrompt,
        store::{Profile, Store},
    };
    for primary_supports in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let socket = root.path().join("new.sock");
        let remote = engine(UnixListener::bind(&socket).unwrap(), hello());
        let pool = pool(root.path(), Some(backend(&socket, Slot::Secondary)));
        let scope = scope(root.path());
        let mut c = merged(pool);
        send(
            &mut c.public,
            &serde_json::to_value(Client::Subscribe {
                scope: None,
                after: None,
                terminal: false,
            })
            .unwrap(),
        );
        let (_, mut writer) = remote.recv_timeout(Duration::from_secs(10)).unwrap();
        line(&mut c.local);
        let cursor = wire::Cursor {
            epoch: "e".into(),
            seq: 1,
        };
        let snapshot = |id: &str, enabled: bool| {
            let caps: Vec<String> = enabled
                .then(|| wire::PROMPT_QUEUE_CAPABILITY.to_owned())
                .into_iter()
                .collect();
            serde_json::to_value(Server::Snapshot {
                cursor: cursor.clone(),
                scopes: vec![ScopeState {
                    scope: scope.clone(),
                    connection: "ready".into(),
                    capabilities: caps.clone(),
                    sessions: vec![wire::SessionView {
                        id: id.into(),
                        title: id.into(),
                        parent: None,
                        status: "running".into(),
                        updated_at: 1,
                        capabilities: caps,
                        detail: json!({"owned":true}),
                    }],
                    asks: vec![],
                    transcripts: [(
                        id.to_string(),
                        wire::Timeline {
                            detail: json!({"active":"turn"}),
                            ..Default::default()
                        },
                    )]
                    .into(),
                    detail: if enabled {
                        json!({"notice":if id=="p" {Some("delivery unknown")} else {None},"prompt_queue":{(id):[{"id":"a","text":"first"}]}})
                    } else {
                        json!({})
                    },
                    synced: Default::default(),
                }],
            })
            .unwrap()
        };
        send(&mut c.local_writer, &snapshot("p", primary_supports));
        send(&mut writer, &snapshot("s", true));
        let mut replica = Store::remote_client(
            Profile {
                project: scope.project.clone(),
                route: scope.route.clone(),
                provider: "openai".into(),
            },
            |action, _| {
                assert!(
                    !matches!(action, Action::QueuePrompt(..)),
                    "unsupported request reached the transport"
                );
                Ok("id".into())
            },
        );
        replica.apply(LinkEvent::Host(Box::new(
            serde_json::from_value(line(&mut c.reader)).unwrap(),
        )));
        assert!(replica.can_queue("s"));
        assert_eq!(replica.can_queue("p"), primary_supports);
        if !primary_supports {
            replica.edit(Some("p"), "follow up".into());
            assert!(replica.queue_action("p").is_none());
            assert!(
                replica
                    .dispatch(Action::QueuePrompt(
                        "p".into(),
                        QueuedPrompt {
                            id: "q".into(),
                            text: "test".into(),
                            ..Default::default()
                        }
                    ))
                    .is_err()
            );
            continue;
        }
        assert_eq!(replica.notice(), Some("delivery unknown"));
        for notice in [json!("secondary notice"), Value::Null] {
            send(
                &mut writer,
                &serde_json::to_value(Server::Delta {
                    scope: scope.clone(),
                    cursor: cursor.clone(),
                    changes: vec![wire::Change::State {
                        connection: "ready".into(),
                        capabilities: vec![wire::PROMPT_QUEUE_CAPABILITY.to_owned()],
                        detail: json!({"notice":notice}),
                    }],
                })
                .unwrap(),
            );
            replica.apply(LinkEvent::Host(Box::new(
                serde_json::from_value(line(&mut c.reader)).unwrap(),
            )));
            let expected = if notice.is_null() {
                "delivery unknown"
            } else {
                "delivery unknown\nsecondary notice"
            };
            assert_eq!(replica.notice(), Some(expected));
        }
        assert_eq!(replica.prompt_queues["p"][0].text, "first");
        for value in [json!([{"id":"a","text":"edited"}]), Value::Null] {
            send(
                &mut c.local_writer,
                &serde_json::to_value(Server::Delta {
                    scope: scope.clone(),
                    cursor: cursor.clone(),
                    changes: vec![wire::Change::State {
                        connection: "ready".into(),
                        capabilities: vec![],
                        detail: json!({"notice":if value.is_null(){None}else{Some("Follow-up paused")},"prompt_queue":{"p":value}}),
                    }],
                })
                .unwrap(),
            );
            replica.apply(LinkEvent::Host(Box::new(
                serde_json::from_value(line(&mut c.reader)).unwrap(),
            )));
            assert_eq!(
                replica.notice(),
                (!value.is_null()).then_some("Follow-up paused")
            );
            if value.is_null() {
                assert!(!replica.prompt_queues.contains_key("p"));
            } else {
                assert_eq!(replica.prompt_queues["p"][0].text, "edited");
            }
            assert_eq!(replica.prompt_queues["s"][0].text, "first");
        }
    }
}

#[test]
fn a_scope_detail_follows_the_engine_whose_detail_the_client_holds() {
    let root = tempfile::tempdir().unwrap();
    let socket = root.path().join("new.sock");
    let remote = engine(UnixListener::bind(&socket).unwrap(), hello());
    let pool = pool(root.path(), Some(backend(&socket, Slot::Secondary)));
    for dir in ["both", "old"] {
        std::fs::create_dir(root.path().join(dir)).unwrap();
    }
    let both = scope(&root.path().join("both"));
    let old = scope(&root.path().join("old"));
    let state = |scope: &Scope, detail: &str| ScopeState {
        scope: scope.clone(),
        connection: "ready".into(),
        capabilities: vec![],
        sessions: vec![],
        asks: vec![],
        transcripts: Default::default(),
        detail: json!({"from": detail}),
        synced: Default::default(),
    };
    let cursor = wire::Cursor {
        epoch: "e".into(),
        seq: 1,
    };
    let snapshot = |scopes| {
        serde_json::to_value(Server::Snapshot {
            cursor: cursor.clone(),
            scopes,
        })
        .unwrap()
    };
    // A merge patch applies to the detail its own engine sent before.
    let patch = |scope: &Scope, from: &str| {
        serde_json::to_value(Server::Delta {
            cursor: cursor.clone(),
            scope: scope.clone(),
            changes: vec![wire::Change::State {
                connection: "ready".into(),
                capabilities: vec![],
                detail: json!({"patched": from}),
            }],
        })
        .unwrap()
    };
    let mut c = merged(pool);
    send(
        &mut c.public,
        &serde_json::to_value(Client::Subscribe {
            scope: None,
            after: None,
            terminal: false,
        })
        .unwrap(),
    );
    let (_, mut writer) = remote.recv_timeout(Duration::from_secs(10)).unwrap();
    line(&mut c.local);
    send(&mut writer, &snapshot(vec![state(&both, "new")]));
    send(
        &mut c.local_writer,
        &snapshot(vec![state(&both, "old"), state(&old, "old")]),
    );
    let joined: Server = serde_json::from_value(line(&mut c.reader)).unwrap();
    let Server::Snapshot { scopes, .. } = joined else {
        panic!("{joined:?}")
    };
    let detail = |s: &Scope| &scopes.iter().find(|x| x.scope == *s).unwrap().detail;
    assert_eq!(detail(&both), &json!({"from": "new"}));
    assert_eq!(detail(&old), &json!({"from": "old"}));
    // Each scope's patches come from the engine whose detail the client holds,
    // whichever engine admits new conversations.
    send(&mut c.local_writer, &patch(&both, "old"));
    send(&mut writer, &patch(&old, "new"));
    send(&mut writer, &patch(&both, "new"));
    send(&mut c.local_writer, &patch(&old, "old"));
    let mut seen: Vec<_> = (0..2)
        .map(|_| {
            let frame = line(&mut c.reader);
            (
                frame["scope"].clone(),
                frame["changes"][0]["detail"].clone(),
            )
        })
        .collect();
    seen.sort_by_key(|(_, detail)| detail.to_string());
    assert_eq!(
        seen,
        [
            (
                serde_json::to_value(&both).unwrap(),
                json!({"patched": "new"})
            ),
            (
                serde_json::to_value(&old).unwrap(),
                json!({"patched": "old"})
            ),
        ]
    );
    // A conversation archives on the engine that owns it, and the client's
    // detail lists the archived threads of both.
    let archive = |scope: &Scope, detail| {
        serde_json::to_value(Server::Delta {
            cursor: cursor.clone(),
            scope: scope.clone(),
            changes: vec![wire::Change::State {
                connection: "other".into(),
                capabilities: vec!["other".into()],
                detail,
            }],
        })
        .unwrap()
    };
    send(
        &mut c.local_writer,
        &archive(&both, json!({"archived": ["p1"]})),
    );
    let frame = line(&mut c.reader);
    assert_eq!(frame["changes"][0]["detail"], json!({"archived": ["p1"]}));
    assert_eq!(frame["changes"][0]["connection"], "ready", "{frame}");
    send(
        &mut writer,
        &archive(&both, json!({"archived": ["s1"], "patched": "again"})),
    );
    let frame = line(&mut c.reader);
    assert_eq!(
        frame["changes"][0]["detail"],
        json!({"archived": ["p1", "s1"], "patched": "again"})
    );
    // Palette search results arrive in that detail, so the search goes there too.
    use ox_desk_core::actions::Action;
    send(
        &mut c.public,
        &act("old", &old, Action::PaletteSearch("model".into())),
    );
    assert_eq!(line(&mut c.local)["id"], "old");
    send(
        &mut c.public,
        &act("both", &both, Action::PaletteSearch("model".into())),
    );
    let (asked, _) = remote.recv_timeout(Duration::from_secs(10)).unwrap();
    assert_eq!(asked["id"], "both");
}

/// OpenCode keeps one controller per project partition: opening an OpenCode
/// project during an update must leave the second engine nothing to hand over.
#[test]
fn an_opencode_project_opened_during_an_update_stays_with_the_primary_and_the_takeover_completes() {
    use ox_desk_core::actions::Action;
    let root = tempfile::tempdir().unwrap();
    let socket = root.path().join("new.sock");
    let remote = engine(UnixListener::bind(&socket).unwrap(), hello());
    let pool = pool(root.path(), Some(backend(&socket, Slot::Secondary)));
    let scope = Scope {
        project: root.path().canonicalize().unwrap(),
        route: Runtime::OpenCode.route(Some("fixture/model".into())),
    };
    let mut c = merged(pool);
    send(
        &mut c.public,
        &serde_json::to_value(Client::Subscribe {
            scope: Some(scope.clone()),
            after: None,
            terminal: false,
        })
        .unwrap(),
    );
    assert_eq!(line(&mut c.local)["type"], "subscribe");
    send(
        &mut c.local_writer,
        &serde_json::to_value(Server::Snapshot {
            cursor: wire::Cursor {
                epoch: "local".into(),
                seq: 1,
            },
            scopes: vec![],
        })
        .unwrap(),
    );
    // The primary's snapshot alone is the client's.
    assert_eq!(line(&mut c.reader)["type"], "snapshot");
    // A new conversation starts on the primary too.
    send(
        &mut c.public,
        &act("new", &scope, Action::SendText(None, "hello".into())),
    );
    assert_eq!(line(&mut c.local)["id"], "new");
    // So does a conversation handed over from another host.
    let runtime = serde_json::to_value(scope.route.runtime).unwrap();
    let packet = serde_json::from_value(json!({
        "id": "transfer", "target_host": "here", "repository": "r",
        "start": {"source": "s", "runtime": runtime, "request": "go on"},
        "source": {"scope": scope, "session": "s", "title": "t", "runtime": runtime,
            "route": scope.route, "source_access": null, "source_level": null,
            "decision": "host_policy", "selection": {"total": 0, "carried": 0, "omitted": 0,
                "items": [], "cut": [], "ranges": [], "window": 0, "window_known": false}},
        "carried": [], "child_ceiling": null,
    }))
    .unwrap();
    send(
        &mut c.public,
        &serde_json::to_value(Client::ReceiveRemoteHandoff {
            id: "handoff".into(),
            scope: scope.clone(),
            packet: Box::new(packet),
        })
        .unwrap(),
    );
    assert_eq!(line(&mut c.local)["id"], "handoff");
    assert!(
        remote.recv_timeout(Duration::from_millis(500)).is_err(),
        "the second engine opened an OpenCode route"
    );
    // The primary holds the project's OpenCode partition and the second engine
    // none, so the takeover has nothing to refuse.
    let partition = root.path().join("opencode/key/state");
    std::fs::create_dir_all(&partition).unwrap();
    std::fs::write(partition.join("opencode.db"), "primary").unwrap();
    let other = root.path().join(super::absorb::SECONDARY);
    std::fs::create_dir_all(&other).unwrap();
    std::fs::write(
        other.join(crate::durable::LEDGER),
        json!({"scopes": [{"scope": scope, "sessions": [], "pending": []}], "reserved": 4096})
            .to_string(),
    )
    .unwrap();
    super::absorb::check(root.path(), &other).unwrap();
    super::absorb::merge(root.path(), &other).unwrap();
    assert!(!other.join("opencode").exists());
    assert_eq!(
        std::fs::read_to_string(partition.join("opencode.db")).unwrap(),
        "primary"
    );
}

/// A merged client keeps its connection when the engines disagree, sees every
/// engine's row updates, and a send to a known conversation leaves no record.
#[test]
fn a_merged_connection_survives_a_conflict_and_shows_every_row_update() {
    use ox_desk_core::actions::Action;
    let root = tempfile::tempdir().unwrap();
    let socket = root.path().join("new.sock");
    let remote = engine(UnixListener::bind(&socket).unwrap(), hello());
    let pool = pool(root.path(), Some(backend(&socket, Slot::Secondary)));
    let scope = scope(root.path());
    let cursor = wire::Cursor {
        epoch: "e".into(),
        seq: 1,
    };
    let mut c = merged(pool.clone());
    send(
        &mut c.public,
        &serde_json::to_value(Client::Subscribe {
            scope: None,
            after: None,
            terminal: false,
        })
        .unwrap(),
    );
    let (_, mut writer) = remote.recv_timeout(Duration::from_secs(10)).unwrap();
    line(&mut c.local);
    let empty = serde_json::to_value(Server::Snapshot {
        cursor: cursor.clone(),
        scopes: vec![],
    })
    .unwrap();
    send(&mut writer, &empty);
    send(&mut c.local_writer, &empty);
    assert_eq!(line(&mut c.reader)["type"], "snapshot");

    // A send to a conversation the primary owns goes there with no new record.
    pool.owners
        .bind(&scope, "native", "known", Slot::Primary)
        .unwrap();
    send(
        &mut c.public,
        &act(
            "again",
            &scope,
            Action::SendText(Some("known".into()), "more".into()),
        ),
    );
    assert_eq!(line(&mut c.local)["id"], "again");
    assert_eq!(pool.owners.owner(&scope, "request", "again").unwrap(), None);

    // The second engine reports opening the primary's conversation: that request
    // fails, and the connection stays.
    send(
        &mut writer,
        &serde_json::to_value(Server::Opened {
            id: "clash".into(),
            scope: scope.clone(),
            thread: "known".into(),
        })
        .unwrap(),
    );
    let error = line(&mut c.reader);
    assert_eq!(error["type"], "error", "{error}");
    assert_eq!(error["id"], "clash");

    // A row update for a conversation no engine has claimed still shows.
    let row = wire::SessionView {
        id: "fresh".into(),
        title: "fresh".into(),
        parent: None,
        status: "running".into(),
        updated_at: 1,
        capabilities: vec![],
        detail: json!({}),
    };
    send(
        &mut writer,
        &serde_json::to_value(Server::Delta {
            cursor: wire::Cursor {
                epoch: "e".into(),
                seq: 2,
            },
            scope: scope.clone(),
            changes: vec![wire::Change::Session { session: row }],
        })
        .unwrap(),
    );
    let delta = line(&mut c.reader);
    assert_eq!(delta["changes"][0]["session"]["id"], "fresh", "{delta}");
}

/// OpenCode workers start on the primary, like every OpenCode route, and a
/// message's thread prefix is resolved across both engines.
#[test]
fn opencode_workers_and_message_prefixes_find_their_engine() {
    use ox_desk_core::origin::WorkerStart;
    let root = tempfile::tempdir().unwrap();
    let socket = root.path().join("new.sock");
    let remote = engine(UnixListener::bind(&socket).unwrap(), hello());
    let pool = pool(root.path(), Some(backend(&socket, Slot::Secondary)));
    let scope = scope(root.path());
    pool.owners
        .bind(&scope, "native", "claude:api:abc123", Slot::Secondary)
        .unwrap();
    pool.owners
        .bind(&scope, "native", "claude:api:abd456", Slot::Primary)
        .unwrap();
    let mut c = merged(pool.clone());
    let next_remote = || remote.recv_timeout(Duration::from_secs(10)).unwrap();
    let opencode = |parent: &str| {
        WorkerStart::parse_command(parent, "/worker opencode:fixture/model fix the tests")
            .unwrap()
            .unwrap()
    };
    // A gateway whose first worker is OpenCode is served by the primary.
    let fresh = ExternalCaller {
        project: root.path().join("fresh"),
        ..caller(root.path())
    };
    send(
        &mut c.public,
        &serde_json::to_value(Client::WorkerLaunch {
            id: "first".into(),
            caller: fresh.clone(),
            start: opencode("parent"),
        })
        .unwrap(),
    );
    assert_eq!(line(&mut c.local)["id"], "first");
    assert_eq!(
        pool.owners.gateway_owner(&fresh).unwrap(),
        Some(Slot::Primary)
    );
    // One whose workers run on the second engine is told to try again later.
    pool.owners
        .bind_gateway(&caller(root.path()), Slot::Secondary)
        .unwrap();
    send(
        &mut c.public,
        &serde_json::to_value(Client::WorkerLaunch {
            id: "later".into(),
            caller: caller(root.path()),
            start: opencode("parent"),
        })
        .unwrap(),
    );
    let reply = line(&mut c.reader);
    assert_eq!(reply["id"], "later");
    assert!(
        reply["error"].as_str().unwrap().contains("OpenCode"),
        "{reply}"
    );
    // So is a parent on the second engine starting an OpenCode worker.
    send(
        &mut c.public,
        &act(
            "worker",
            &scope,
            ox_desk_core::actions::Action::StartWorker(opencode("claude:api:abc123")),
        ),
    );
    let reply = line(&mut c.reader);
    assert_eq!(
        (reply["type"].as_str(), reply["id"].as_str()),
        (Some("error"), Some("worker"))
    );
    // Or hands its conversation to OpenCode, with the button or a command.
    let handoff = ox_desk_core::handoff::HandoffStart::parse_command(
        "claude:api:abc123",
        "/handoff opencode:fixture/model carry on",
    )
    .unwrap()
    .unwrap();
    for (id, action) in [
        (
            "handoff",
            ox_desk_core::actions::Action::StartHandoff(handoff),
        ),
        (
            "typed",
            ox_desk_core::actions::Action::SendText(
                Some("claude:api:abc123".into()),
                "/worker opencode:fixture/model fix the tests".into(),
            ),
        ),
    ] {
        send(&mut c.public, &act(id, &scope, action));
        let reply = line(&mut c.reader);
        assert_eq!(
            (reply["type"].as_str(), reply["id"].as_str()),
            (Some("error"), Some(id))
        );
    }
    // Its other messages reach it.
    send(
        &mut c.public,
        &act(
            "plain",
            &scope,
            ox_desk_core::actions::Action::SendText(
                Some("claude:api:abc123".into()),
                "fix the tests".into(),
            ),
        ),
    );
    assert_eq!(next_remote().0["id"], "plain");
    // A unique prefix reaches the engine that runs the conversation.
    let message = |id: &str, thread: &str| {
        serde_json::to_value(Client::MessageSession {
            id: id.into(),
            thread: thread.into(),
            text: "hello".into(),
        })
        .unwrap()
    };
    send(&mut c.public, &message("unique", "claude:api:abc"));
    assert_eq!(next_remote().0["id"], "unique");
    // A prefix of conversations on both engines is ambiguous.
    send(&mut c.public, &message("both", "claude:api:ab"));
    let reply = line(&mut c.reader);
    assert_eq!(reply["id"], "both");
    assert!(
        reply["error"].as_str().unwrap().contains("ambiguous"),
        "{reply}"
    );
}

/// Either engine may ask a desktop to relay a handoff history read: both learn
/// the desktop relays, again after the second engine reconnects, and each page
/// goes back to the engine that asked for it.
#[test]
fn handoff_history_reads_are_relayed_for_both_engines() {
    let root = tempfile::tempdir().unwrap();
    let socket = root.path().join("new.sock");
    let remote = engine(UnixListener::bind(&socket).unwrap(), hello());
    let pool = pool(root.path(), Some(backend(&socket, Slot::Secondary)));
    let mut c = merged(pool);
    let next_remote = || remote.recv_timeout(Duration::from_secs(10)).unwrap();
    send(
        &mut c.public,
        &serde_json::to_value(Client::WatchHandoffReads {
            proof: "proof".into(),
        })
        .unwrap(),
    );
    assert_eq!(line(&mut c.local)["type"], "watch_handoff_reads");
    let (watch, mut writer) = next_remote();
    assert_eq!(watch["type"], "watch_handoff_reads");
    let relay = |token: &str| {
        serde_json::to_value(Server::RelayHandoffRead {
            token: token.into(),
            transfer: "transfer".into(),
            target_host: "here".into(),
            page: wire::HandoffPage {
                ancestor: None,
                item: None,
                after: None,
                limit: None,
            },
        })
        .unwrap()
    };
    let finish = |token: &str| {
        serde_json::to_value(Client::FinishHandoffRead {
            token: token.into(),
            result: Ok(json!({"items": []})),
        })
        .unwrap()
    };
    send(&mut writer, &relay("second"));
    assert_eq!(line(&mut c.reader)["token"], "second");
    send(&mut c.local_writer, &relay("first"));
    assert_eq!(line(&mut c.reader)["token"], "first");
    send(&mut c.public, &finish("second"));
    assert_eq!(next_remote().0["token"], "second");
    send(&mut c.public, &finish("first"));
    assert_eq!(line(&mut c.local)["token"], "first");
    // A restarted second engine hears again that this client relays.
    writer.shutdown(std::net::Shutdown::Both).unwrap();
    let again = (0..3)
        .map(|_| next_remote().0)
        .find(|frame| frame["type"] == "watch_handoff_reads");
    assert!(again.is_some());
}

/// If the second engine disconnects after a merged Subscribe before sending its
/// Snapshot, the bridge falls back to the primary's snapshot and flushes any
/// buffered primary deltas immediately instead of stalling Desktop/Mobile.
#[test]
fn disconnecting_secondary_releases_pending_primary_snapshot_and_deltas() {
    let root = tempfile::tempdir().unwrap();
    let socket = root.path().join("new.sock");
    let remote = engine(UnixListener::bind(&socket).unwrap(), hello());
    let pool = pool(root.path(), Some(backend(&socket, Slot::Secondary)));
    let mut c = merged(pool);
    let scope = scope(root.path());

    // Case 1: primary sends Snapshot + Delta while waiting on secondary, then secondary closes.
    send(
        &mut c.public,
        &serde_json::to_value(Client::Subscribe {
            scope: Some(scope.clone()),
            terminal: false,
            after: None,
        })
        .unwrap(),
    );
    assert_eq!(line(&mut c.local)["type"], "subscribe");
    let (sub, writer) = remote.recv_timeout(Duration::from_secs(10)).unwrap();
    assert_eq!(sub["type"], "subscribe");

    let primary_snap = serde_json::to_value(Server::Snapshot {
        cursor: wire::Cursor {
            seq: 1,
            epoch: "primary".into(),
        },
        scopes: vec![ScopeState {
            scope: scope.clone(),
            connection: "ready".into(),
            capabilities: vec![],
            sessions: vec![wire::SessionView {
                id: "primary-thread".into(),
                title: "Primary".into(),
                status: "idle".into(),
                updated_at: 1,
                parent: None,
                capabilities: vec![],
                detail: json!({"owned": true}),
            }],
            asks: vec![],
            transcripts: Default::default(),
            detail: json!({}),
            synced: Default::default(),
        }],
    })
    .unwrap();
    send(&mut c.local_writer, &primary_snap);
    let primary_delta = serde_json::to_value(Server::Delta {
        cursor: wire::Cursor {
            seq: 2,
            epoch: "primary".into(),
        },
        scope: scope.clone(),
        changes: vec![wire::Change::Session {
            session: wire::SessionView {
                id: "primary-thread".into(),
                title: "Primary updated".into(),
                status: "running".into(),
                updated_at: 2,
                parent: None,
                capabilities: vec![],
                detail: json!({"owned": true}),
            },
        }],
    })
    .unwrap();
    send(&mut c.local_writer, &primary_delta);

    // Secondary dies before sending its Snapshot.
    writer.shutdown(std::net::Shutdown::Both).unwrap();
    drop(writer);

    let got_snap = line(&mut c.reader);
    assert_eq!(got_snap["type"], "snapshot", "{got_snap}");
    assert_eq!(got_snap["scopes"][0]["sessions"][0]["id"], "primary-thread");
    let got_delta = line(&mut c.reader);
    assert_eq!(got_delta["type"], "delta", "{got_delta}");
    assert_eq!(
        got_delta["changes"][0]["session"]["title"],
        "Primary updated"
    );
}

/// In-flight merged ListProcesses and FleetSummary requests must release the
/// primary's reply immediately if the second engine disconnects before answering.
#[test]
fn disconnecting_secondary_releases_in_flight_processes_and_fleet_replies() {
    let root = tempfile::tempdir().unwrap();
    let socket = root.path().join("new.sock");
    let remote = engine(UnixListener::bind(&socket).unwrap(), hello());
    let pool = pool(root.path(), Some(backend(&socket, Slot::Secondary)));
    let mut c = merged(pool);

    send(
        &mut c.public,
        &serde_json::to_value(Client::ListProcesses {
            id: "proc-req".into(),
        })
        .unwrap(),
    );
    let local_proc = line(&mut c.local);
    let local_proc_id = local_proc["id"].as_str().unwrap().to_owned();
    let (remote_proc, writer) = remote.recv_timeout(Duration::from_secs(10)).unwrap();
    assert_eq!(remote_proc["type"], "list_processes");

    send(
        &mut c.public,
        &serde_json::to_value(Client::FleetSummary {
            id: "fleet-req".into(),
        })
        .unwrap(),
    );
    let local_fleet = line(&mut c.local);
    let local_fleet_id = local_fleet["id"].as_str().unwrap().to_owned();
    let (remote_fleet, _) = remote.recv_timeout(Duration::from_secs(10)).unwrap();
    assert_eq!(remote_fleet["type"], "fleet_summary");

    // Primary answers ListProcesses before secondary disconnects; FleetSummary arrives after.
    send(
        &mut c.local_writer,
        &serde_json::to_value(Server::Processes {
            id: local_proc_id,
            processes: vec![],
        })
        .unwrap(),
    );

    writer.shutdown(std::net::Shutdown::Both).unwrap();
    drop(writer);

    let got_proc = line(&mut c.reader);
    assert_eq!(got_proc["type"], "processes", "{got_proc}");
    assert_eq!(got_proc["id"], "proc-req");

    send(
        &mut c.local_writer,
        &serde_json::to_value(Server::FleetSummary {
            id: local_fleet_id,
            summary: FleetSummary::default(),
        })
        .unwrap(),
    );
    let got_fleet = line(&mut c.reader);
    assert_eq!(got_fleet["type"], "fleet_summary", "{got_fleet}");
    assert_eq!(got_fleet["id"], "fleet-req");
}
