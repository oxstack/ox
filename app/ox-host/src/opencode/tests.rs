use super::*;
use serde_json::json;
use std::{
    io::{BufRead as _, BufReader, Write as _},
    net::{SocketAddr, TcpListener},
    os::unix::fs::PermissionsExt as _,
    path::Path,
};

// Production's SocketGuard prepares the host state with mode 0700.
fn private_tempdir() -> tempfile::TempDir {
    tempfile::Builder::new()
        .permissions(std::fs::Permissions::from_mode(0o700))
        .tempdir()
        .unwrap()
}

fn owner(root: &Path, host: &str, alias: &str) -> Owner {
    Owner::new(host.into(), root, alias.into()).unwrap()
}

#[test]
fn partitions_by_host_project_and_billing_route() {
    let root = private_tempdir();
    let other = private_tempdir();
    let first = owner(root.path(), "host", "provider/model");
    let profiles: HashSet<_> = [
        first.clone(),
        owner(root.path(), "other-host", "provider/model"),
        owner(other.path(), "host", "provider/model"),
        owner(root.path(), "host", "other/model"),
    ]
    .into_iter()
    .map(|owner| Profile::prepare(root.path(), owner).unwrap().data_home())
    .collect();
    assert_eq!(profiles.len(), 4);
    assert!(profiles.contains(&Profile::prepare(root.path(), first).unwrap().data_home()));
}

struct Exchange {
    method: &'static str,
    path: &'static str,
    authenticated: bool,
    status: &'static str,
    headers: &'static str,
    request: Option<Value>,
    reply: String,
}

fn json_reply(method: &'static str, path: &'static str, body: Value) -> Exchange {
    Exchange {
        method,
        path,
        status: "200 OK",
        authenticated: true,
        headers: "Content-Type: application/json",
        request: None,
        reply: body.to_string(),
    }
}

fn listen(owner: Owner, exchanges: Vec<Exchange>) -> (SocketAddrV4, thread::JoinHandle<()>) {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let SocketAddr::V4(address) = listener.local_addr().unwrap() else {
        unreachable!("listening on IPv4");
    };
    listener.set_nonblocking(true).unwrap();
    let server = thread::spawn(move || {
        for exchange in exchanges {
            let deadline = Instant::now() + IO_TIMEOUT;
            let mut socket = loop {
                match listener.accept() {
                    Ok((socket, _)) => break socket,
                    Err(error)
                        if error.kind() == io::ErrorKind::WouldBlock
                            && Instant::now() < deadline =>
                    {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(error) => panic!("Missing {} {}: {error}", exchange.method, exchange.path),
                }
            };
            // On macOS an accepted socket can inherit the listener's nonblocking mode.
            socket.set_nonblocking(false).unwrap();
            socket.set_read_timeout(Some(IO_TIMEOUT)).unwrap();
            let mut reader = BufReader::new(&mut socket);
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            let mut parts = line.split_ascii_whitespace();
            assert_eq!(parts.next(), Some(exchange.method));
            let url = Url::parse(&format!("http://127.0.0.1{}", parts.next().unwrap())).unwrap();
            assert_eq!(url.path(), exchange.path);
            assert!(
                url.query_pairs()
                    .any(|(key, value)| key == "directory" && value == owner.directory())
            );
            let mut length = 0;
            let mut authorized = false;
            loop {
                line.clear();
                reader.read_line(&mut line).unwrap();
                if line.trim().is_empty() {
                    break;
                }
                if let Some((name, value)) = line.trim().split_once(':') {
                    match name.to_ascii_lowercase().as_str() {
                        "content-length" => length = value.trim().parse().unwrap(),
                        "authorization" => {
                            authorized = value.trim() == "Basic b3BlbmNvZGU6c2VjcmV0"
                        }
                        _ => {}
                    }
                }
            }
            assert_eq!(authorized, exchange.authenticated);
            if let Some(expected) = exchange.request {
                let mut body = vec![0; length];
                reader.read_exact(&mut body).unwrap();
                assert_eq!(serde_json::from_slice::<Value>(&body).unwrap(), expected);
            }
            write!(
                socket,
                "HTTP/1.1 {}\r\n{}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                exchange.status,
                exchange.headers,
                exchange.reply.len(),
                exchange.reply
            )
            .unwrap();
        }
    });
    (address, server)
}

fn startup(profile: &Profile) -> Vec<Exchange> {
    vec![
        json_reply(
            "GET",
            "/global/health",
            json!({"healthy": true, "version": "fixture-other-version"}),
        ),
        json_reply(
            "GET",
            "/path",
            json!({
                "directory": profile.owner().project(),
                "state": profile.state_home().join("opencode"),
                "config": profile.config_home().join("opencode"),
            }),
        ),
        json_reply("GET", "/session/status", json!({})),
        Exchange {
            authenticated: false,
            status: "401 Unauthorized",
            ..json_reply("GET", "/session/status", Value::Null)
        },
        json_reply("GET", "/permission", json!([])),
        json_reply(
            "POST",
            "/session",
            json!({
                "directory": profile.owner().project(), "id": "ses_owned",
            }),
        ),
    ]
}

#[test]
fn ephemeral_profile_never_grants_tools() {
    let tmp = private_tempdir();
    let scope = owner(tmp.path(), "host", "provider/model");
    let profile = Profile::prepare(tmp.path(), scope.clone())
        .unwrap()
        .tool_free();
    assert!(bootstrap::tools_credential(&profile).unwrap().is_none());
    let mut script = startup(&profile);
    script.last_mut().unwrap().request = Some(
        json!({"title":"test","permission":[{"permission":"*","pattern":"*","action":"deny"}]}),
    );
    let (address, server) = listen(scope.clone(), script);
    let mut adapter = Adapter::connect(profile, address, "secret".into()).unwrap();
    adapter.create(&scope, "test", None).unwrap();
    adapter.contract = Contract::Api;
    assert_eq!(
        adapter.rules(Access::Yolo).unwrap(),
        json!([{"action":"*","resource":"*","effect":"deny"}])
    );
    server.join().unwrap();
}

#[test]
fn accepts_a_different_version_with_the_same_scoped_session_contract() {
    let tmp = private_tempdir();
    let project = tmp.path().join("project #1");
    std::fs::create_dir(&project).unwrap();
    let first = owner(&project, "host", "provider/model");
    let foreign = owner(&project, "other-host", "provider/model");
    let profile = Profile::prepare(tmp.path(), first.clone()).unwrap();
    let mut script = startup(&profile);
    let mut prompt = json_reply("POST", "/session/ses_owned/prompt_async", Value::Null);
    prompt.status = "204 No Content";
    prompt.reply.clear();
    prompt.request = Some(json!({
        "messageID": "msg_1", "model": {"providerID": "ox", "modelID": "provider/model"},
        "parts": [{"type": "text", "text": "hello"}],
    }));
    script.push(prompt);
    let mut history = json_reply(
        "GET",
        "/session/ses_owned/message",
        json!([{
            "info": {"sessionID": "ses_owned", "id": "msg_1"},
            "parts": [{"sessionID": "ses_owned", "messageID": "msg_1", "text": "hello"}],
        }]),
    );
    history.headers = "Content-Type: application/json\r\nX-Next-Cursor: previous";
    script.push(history);
    script.push(Exchange {
        method: "GET", path: "/event", status: "200 OK", headers: "Content-Type: text/event-stream", request: None, authenticated: true,
        reply: concat!(
            "data: {\"id\":\"evt_connected\",\"type\":\"server.connected\",\"properties\":{}}\n\n",
            "data: {\"id\":\"evt_other\",\"type\":\"message.part.delta\",\"properties\":{\"sessionID\":\"ses_other\"}}\n\n",
            "data: {\"id\":\"evt_own\",\"type\":\"message.part.delta\",\"properties\":{\"sessionID\":\"ses_owned\"}}\n\n",
        ).into(),
    });
    let (address, server) = listen(first.clone(), script);
    let adapter = Adapter::connect(profile, address, "secret".into()).unwrap();
    let session = adapter.create(&first, "test", None).unwrap();
    assert!(matches!(
        adapter.history(&foreign, &session, 20, None),
        Err(Error::OwnerMismatch)
    ));
    assert!(matches!(
        adapter.history(&first, &session, 0, None),
        Err(Error::InvalidInput(_))
    ));
    adapter
        .push_text(&first, &session, "msg_1", "hello", None)
        .unwrap();
    let page = adapter.history(&first, &session, 1, None).unwrap();
    assert_eq!(page.before.as_deref(), Some("previous"));
    assert_eq!(page.entries[0].parts[0]["text"], "hello");
    let mut stream = adapter.events(&first, &session).unwrap();
    assert_eq!(
        stream.read_event().unwrap().unwrap().name,
        "server.connected"
    );
    assert_eq!(stream.read_event().unwrap().unwrap().id, "evt_own");
    assert!(stream.read_event().unwrap().is_none());
    server.join().unwrap();
}

#[test]
fn requires_the_owning_child_profile() {
    let tmp = private_tempdir();
    let other_state = private_tempdir();
    let scope = owner(tmp.path(), "host", "provider/model");
    let intended = Profile::prepare(tmp.path(), scope.clone()).unwrap();
    let foreign = Profile::prepare(other_state.path(), scope.clone()).unwrap();
    let mut script = startup(&foreign);
    script.truncate(2);
    let (address, server) = listen(scope, script);
    assert!(matches!(
        Adapter::connect(intended, address, "secret".into()),
        Err(Error::OwnerMismatch)
    ));
    server.join().unwrap();
}

#[test]
fn fences_an_ambiguous_stop_until_the_exact_stale_ask_is_gone() {
    let tmp = private_tempdir();
    let scope = owner(tmp.path(), "host", "provider/model");
    let profile = Profile::prepare(tmp.path(), scope.clone()).unwrap();
    let mut script = startup(&profile);
    let owned = json!({"id": "per_owned", "sessionID": "ses_owned", "permission": "bash", "patterns": ["fixture"]});
    let foreign = json!({"id": "per_other", "sessionID": "ses_other", "permission": "bash", "patterns": ["fixture"]});
    let mut failed_abort = json_reply("POST", "/session/ses_owned/abort", Value::Null);
    failed_abort.status = "500 Internal Server Error";
    script.extend([
        failed_abort,
        json_reply("POST", "/session/ses_owned/abort", json!(true)),
        json_reply("GET", "/session/status", json!({})),
        json_reply("GET", "/permission", json!([owned, foreign])),
        Exchange {
            request: Some(json!({"reply": "reject"})),
            ..json_reply("POST", "/permission/per_owned/reply", json!(true))
        },
        json_reply("GET", "/permission", json!([foreign])),
        json_reply("GET", "/permission", json!([foreign])),
    ]);
    let (address, server) = listen(scope.clone(), script);
    let mut adapter = Adapter::connect(profile, address, "secret".into()).unwrap();
    let session = adapter.create(&scope, "test", None).unwrap();
    assert!(matches!(
        adapter.cancel(&scope, &session),
        Err(Error::NativeStatus {
            status: StatusCode::INTERNAL_SERVER_ERROR,
            ..
        })
    ));
    assert!(matches!(
        adapter.push_text(&scope, &session, "msg_1", "hello", None),
        Err(Error::BlockedByCancellation)
    ));
    assert!(matches!(
        adapter.answer(&scope, &session, "per_owned", Decision::AllowOnce),
        Err(Error::BlockedByCancellation)
    ));
    adapter.cancel(&scope, &session).unwrap();
    assert!(matches!(
        adapter.answer(&scope, &session, "per_other", Decision::AllowOnce),
        Err(Error::UnknownPermission)
    ));
    server.join().unwrap();
}

#[test]
fn reports_the_missing_authenticated_status_operation() {
    let root = private_tempdir();
    let scope = owner(root.path(), "host", "provider/model");
    let profile = Profile::prepare(root.path(), scope.clone()).unwrap();
    let mut script = startup(&profile);
    script.truncate(3);
    script[2].status = "404 Not Found";
    let (address, server) = listen(scope, script);
    let error = Adapter::connect(profile, address, "secret".into())
        .err()
        .unwrap();
    assert_eq!(
        error.to_string(),
        "OpenCode could not read session status (HTTP 404 Not Found)"
    );
    server.join().unwrap();
}

#[test]
fn reports_an_incompatible_permissions_reply() {
    let root = private_tempdir();
    let scope = owner(root.path(), "host", "provider/model");
    let profile = Profile::prepare(root.path(), scope.clone()).unwrap();
    let mut script = startup(&profile);
    script.truncate(5);
    script[4].reply = json!({"permissions": []}).to_string();
    let (address, server) = listen(scope, script);
    let error = Adapter::connect(profile, address, "secret".into())
        .err()
        .unwrap();
    assert_eq!(
        error.to_string(),
        "Installed OpenCode returned an incompatible response while attempting to list pending permissions"
    );
    server.join().unwrap();
}

#[test]
fn requires_authentication_for_session_status() {
    let root = private_tempdir();
    let scope = owner(root.path(), "host", "provider/model");
    let profile = Profile::prepare(root.path(), scope.clone()).unwrap();
    let mut script = startup(&profile);
    script.truncate(4);
    script[3].status = "200 OK";
    let (address, server) = listen(scope, script);
    let error = Adapter::connect(profile, address, "secret".into())
        .err()
        .unwrap();
    assert_eq!(
        error.to_string(),
        "Installed OpenCode did not require authentication for session status"
    );
    server.join().unwrap();
}

#[test]
fn event_timeout_tracks_inactivity_instead_of_the_age_of_the_stream() {
    let root = private_tempdir();
    let scope = owner(root.path(), "host", "provider/model");
    let profile = Profile::prepare(root.path(), scope.clone()).unwrap();
    let (address, startup_server) = listen(scope.clone(), startup(&profile));
    let mut adapter = Adapter::connect(profile, address, "secret".into()).unwrap();
    adapter.create(&scope, "test", None).unwrap();
    startup_server.join().unwrap();

    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    let idle = Duration::from_millis(600);
    adapter.origin.set_port(Some(port)).unwrap();
    adapter.client = Client::builder().no_proxy().timeout(idle).build().unwrap();
    let server = thread::spawn(move || {
        let (mut socket, _) = listener.accept().unwrap();
        socket.set_read_timeout(Some(IO_TIMEOUT)).unwrap();
        let mut request = BufReader::new(&mut socket);
        let mut line = String::new();
        request.read_line(&mut line).unwrap();
        assert!(line.starts_with("GET /event?"));
        loop {
            line.clear();
            if request.read_line(&mut line).unwrap() == 0 || line == "\r\n" {
                break;
            }
        }
        write!(
            socket,
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n"
        )
        .unwrap();
        for id in 0..4 {
            write!(
                socket,
                "data: {{\"id\":\"{id}\",\"type\":\"server.heartbeat\",\"properties\":{{}}}}\n\n"
            )
            .unwrap();
            thread::sleep(Duration::from_millis(240));
        }
        thread::sleep(idle);
    });
    let mut events = adapter.route_events(&scope).unwrap();
    let started = Instant::now();
    for id in 0..4 {
        assert_eq!(events.read_event().unwrap().unwrap().id, id.to_string());
    }
    assert!(started.elapsed() > idle);
    assert!(matches!(events.read_event(), Err(Error::Io(_))));
    server.join().unwrap();
}

/// The answers of the real OpenCode 2.4.4 server, cut to what the adapter
/// reads. That server answers the OpenCode 1 health path with its web page.
fn api_startup(profile: &Profile) -> Vec<Exchange> {
    vec![
        Exchange {
            headers: "Content-Type: text/html",
            ..json_reply("GET", "/global/health", Value::Null)
        },
        json_reply("GET", "/api/info", json!({"version": "fixture"})),
        json_reply(
            "GET",
            "/api/location",
            json!({"directory": profile.owner().project()}),
        ),
        json_reply(
            "GET",
            "/api/config",
            json!([
                {"type": "document", "info": {}},
                {"type": "directory", "path": profile.config_home().join(".ox-open-fixture")},
            ]),
        ),
        json_reply("GET", "/api/session/active", json!({"data": {}})),
        Exchange {
            authenticated: false,
            status: "401 Unauthorized",
            ..json_reply("GET", "/api/session/active", Value::Null)
        },
        json_reply(
            "GET",
            "/api/permission/request",
            json!({"location": {}, "data": []}),
        ),
    ]
}

#[test]
fn speaks_the_api_contract_when_the_server_offers_it() {
    let tmp = private_tempdir();
    let project = tmp.path().join("project #1");
    std::fs::create_dir(&project).unwrap();
    let first = owner(&project, "host", "provider/model");
    let profile = Profile::prepare(tmp.path(), first.clone()).unwrap();
    // The owner holds the canonical path, which on macOS is not the one the
    // temporary directory was created under.
    let project = first.project().to_owned();
    let mut script = api_startup(&profile);
    let mut create = json_reply(
        "POST",
        "/api/session",
        json!({"data": {"id": "ses_owned", "location": {"directory": project}}}),
    );
    create.request = Some(json!({
        "title": "test", "model": {"providerID": "ox", "id": "provider/model"},
    }));
    script.push(create);
    let mut prompt = json_reply(
        "POST",
        "/api/session/ses_owned/prompt",
        json!({"data": {"id": "msg_1", "sessionID": "ses_owned", "type": "user"}}),
    );
    prompt.request = Some(json!({"id": "msg_1", "text": "hello"}));
    script.push(prompt);
    // One record of the page is the end of a run, so the adapter reads on for
    // the missing message and then looks behind the cursor.
    script.push(json_reply(
        "GET",
        "/api/session/ses_owned/message",
        json!({
            "data": [
                {"id": "msg_3", "type": "idle", "outcome": "succeeded"},
                {"id": "msg_2", "type": "assistant", "finish": "stop",
                 "time": {"created": 2, "completed": 3},
                 "content": [{"type": "text", "text": "done"}]},
            ],
            "cursor": {"next": "after-2"},
        }),
    ));
    script.push(json_reply(
        "GET",
        "/api/session/ses_owned/message",
        json!({
            "data": [{"id": "msg_1", "type": "user", "text": "hello", "time": {"created": 1}}],
            "cursor": {"next": "after-1"},
        }),
    ));
    script.push(json_reply(
        "GET",
        "/api/session/ses_owned/message",
        json!({"data": [], "cursor": {"next": null}}),
    ));
    script.push(json_reply(
        "GET",
        "/api/session/active",
        json!({"data": {"ses_child": {"type": "running"}, "ses_other": {"type": "running"}}}),
    ));
    script.push(json_reply(
        "GET",
        "/api/session/ses_child",
        json!({"data": {"id": "ses_child", "parentID": "ses_owned",
                        "location": {"directory": project}}}),
    ));
    script.push(json_reply(
        "GET",
        "/api/session/ses_other",
        json!({"data": {"id": "ses_other", "location": {"directory": project}}}),
    ));
    script.push(Exchange {
        method: "GET",
        path: "/api/event",
        status: "200 OK",
        headers: "Content-Type: text/event-stream",
        request: None,
        authenticated: true,
        reply: concat!(
            "data: {\"id\":\"evt_1\",\"type\":\"server.connected\",\"data\":{}}\n\n",
            ": heartbeat\n\n",
            "data: {\"id\":\"evt_2\",\"type\":\"model.updated\",\"data\":{}}\n\n",
            "data: {\"id\":\"evt_3\",\"type\":\"session.text.delta\",\"data\":{\"sessionID\":\"ses_other\",\"assistantMessageID\":\"msg_9\",\"ordinal\":0,\"delta\":\"no\"}}\n\n",
            "data: {\"id\":\"evt_4\",\"type\":\"session.text.delta\",\"data\":{\"sessionID\":\"ses_owned\",\"assistantMessageID\":\"msg_2\",\"ordinal\":0,\"delta\":\"do\"}}\n\n",
        )
        .into(),
    });
    let (address, server) = listen(first.clone(), script);
    let adapter = Adapter::connect(profile, address, "secret".into()).unwrap();
    let session = adapter.create(&first, "test", None).unwrap();
    adapter
        .push_text(&first, &session, "msg_1", "hello", None)
        .unwrap();
    let page = adapter.history(&first, &session, 2, None).unwrap();
    assert_eq!(page.before, None);
    let [user, assistant] = page.entries.as_slice() else {
        panic!("{:?}", page.entries);
    };
    assert_eq!(user.info["role"], "user");
    assert_eq!(user.parts[0]["text"], "hello");
    assert_eq!(assistant.info["parentID"], "msg_1");
    assert_eq!(assistant.parts[0]["id"], "prt_2_0");
    // A running child session keeps its parent's turn open. Another running
    // session does not.
    assert!(!adapter.is_idle(&first, &session).unwrap());
    let mut stream = adapter.events(&first, &session).unwrap();
    assert_eq!(
        stream.read_event().unwrap().unwrap().name,
        "server.connected"
    );
    let delta = stream.read_event().unwrap().unwrap();
    assert_eq!(delta.name, "message.part.delta");
    assert_eq!(delta.properties["partID"], "prt_2_0");
    assert_eq!(delta.properties["delta"], "do");
    assert!(stream.read_event().unwrap().is_none());
    server.join().unwrap();
}

#[test]
fn keeps_the_route_closed_when_the_server_offers_neither_contract() {
    let tmp = private_tempdir();
    let first = owner(tmp.path(), "host", "provider/model");
    let profile = Profile::prepare(tmp.path(), first.clone()).unwrap();
    let page = |path| Exchange {
        headers: "Content-Type: text/html",
        ..json_reply("GET", path, Value::Null)
    };
    let (address, server) = listen(first, vec![page("/global/health"), page("/api/info")]);
    assert!(matches!(
        Adapter::connect(profile, address, "secret".into()),
        Err(Error::IncompatibleReply("check server health"))
    ));
    server.join().unwrap();
}

#[test]
fn v1_shell_approval_resolves_the_directory_from_its_own_tool_input() {
    let ask: PermissionRequest = serde_json::from_value(json!({
        "id": "per_1", "sessionID": "ses_1", "permission": "bash", "patterns": ["sudo -k"],
        "metadata": {"command": "sudo -k", "workdir": "/unverified"},
        "tool": {"messageID": "msg_1", "callID": "toolu_1"}
    }))
    .unwrap();
    let mut found: HistoryEntry = serde_json::from_value(json!({
        "info": {"id": "msg_1", "sessionID": "ses_1"},
        "parts": [{
            "id": "prt_1", "type": "tool", "tool": "bash", "callID": "toolu_1",
            "messageID": "msg_1", "sessionID": "ses_1",
            "state": {"status": "running", "input": {"command": "sudo -k"}}
        }]
    }))
    .unwrap();
    let project = std::path::Path::new("/project");
    let workdir =
        |found: &HistoryEntry| v1_shell_directory(&ask, "msg_1", "toolu_1", found, project);
    assert_eq!(workdir(&found), Some("/project".into()));
    found.parts[0]["state"]["input"]["workdir"] = json!("/work");
    assert_eq!(workdir(&found), Some("/work".into()));
    found.parts[0]["state"]["input"]["workdir"] = json!("other");
    assert_eq!(workdir(&found), None);
    found.parts[0]["state"]["input"] = json!({"command": "sudo -v", "workdir": "/work"});
    assert_eq!(workdir(&found), None);
    assert_eq!(
        v1_shell_directory(&ask, "msg_1", "other", &found, project),
        None
    );
}

#[test]
fn v1_native_reject_requires_a_true_acknowledgment() {
    let tmp = private_tempdir();
    let owner = owner(tmp.path(), "host", "provider/model");
    let profile = Profile::prepare(tmp.path(), owner.clone()).unwrap();
    let mut script = startup(&profile);
    script.pop().unwrap(); // The last fixture exchange creates a session.
    for acknowledged in [false, true] {
        let mut reply = json_reply("POST", "/permission/per_1/reply", json!(acknowledged));
        reply.request = Some(json!({"reply": "reject"}));
        script.push(reply);
    }
    let (address, server) = listen(owner, script);
    let adapter = Adapter::connect(profile, address, "secret".into()).unwrap();
    assert!(matches!(
        adapter.reply("ses_owned", "per_1", Decision::Reject),
        Err(Error::InvalidResponse(_))
    ));
    adapter
        .reply("ses_owned", "per_1", Decision::Reject)
        .unwrap();
    server.join().unwrap();
}

#[test]
fn v2_native_reject_requires_a_no_content_acknowledgment() {
    let tmp = private_tempdir();
    let owner = owner(tmp.path(), "host", "provider/model");
    let profile = Profile::prepare(tmp.path(), owner.clone()).unwrap();
    let mut script = api_startup(&profile);
    for status in ["200 OK", "204 No Content"] {
        script.push(Exchange {
            method: "POST",
            path: "/api/session/ses_owned/permission/per_1/reply",
            authenticated: true,
            status,
            headers: "Content-Type: application/json",
            request: Some(json!({"decision": "reject"})),
            reply: String::new(),
        });
    }
    let (address, server) = listen(owner, script);
    let adapter = Adapter::connect(profile, address, "secret".into()).unwrap();
    assert!(
        adapter
            .reply("ses_owned", "per_1", Decision::Reject)
            .is_err()
    );
    adapter
        .reply("ses_owned", "per_1", Decision::Reject)
        .unwrap();
    server.join().unwrap();
}

#[test]
fn v1_and_v2_send_image_attachments_and_v2_preserves_assistant_tokens() {
    use ox_desk_core::mentions::ImageInput;
    let img = ImageInput::Clipboard("image/png".into(), "data:image/png;base64,AQID".into());

    // OpenCode 1: prompt_async carries file part with data URL.
    {
        let tmp = private_tempdir();
        let owner = owner(tmp.path(), "host", "provider/model");
        let profile = Profile::prepare(tmp.path(), owner.clone()).unwrap();
        let mut script = startup(&profile);
        let mut prompt = json_reply("POST", "/session/ses_owned/prompt_async", Value::Null);
        prompt.status = "204 No Content";
        prompt.request = Some(json!({
            "messageID": "msg_img1",
            "model": {"providerID": "ox", "modelID": "provider/model"},
            "parts": [
                {"type": "text", "text": "describe this"},
                {
                    "type": "file",
                    "mime": "image/png",
                    "filename": "Pasted PNG",
                    "url": "data:image/png;base64,AQID"
                }
            ]
        }));
        script.push(prompt);
        let (address, server) = listen(owner.clone(), script);
        let adapter = Adapter::connect(profile, address, "secret".into()).unwrap();
        let session = adapter.create(&owner, "img", None).unwrap();
        adapter
            .push_message(
                &owner,
                &session,
                "msg_img1",
                "describe this",
                std::slice::from_ref(&img),
                None,
            )
            .unwrap();
        server.join().unwrap();
    }

    // OpenCode 2: /api/session/{id}/prompt carries files array, and history preserves assistant tokens.
    {
        let tmp = private_tempdir();
        let project = tmp.path().join("proj");
        std::fs::create_dir(&project).unwrap();
        let owner = owner(&project, "host", "provider/model");
        let profile = Profile::prepare(tmp.path(), owner.clone()).unwrap();
        let project = owner.project().to_owned();
        let mut script = api_startup(&profile);
        script.push(json_reply(
            "POST",
            "/api/session",
            json!({"data": {"id": "ses_owned", "location": {"directory": project}}}),
        ));
        let mut prompt = json_reply(
            "POST",
            "/api/session/ses_owned/prompt",
            json!({"data": {"id": "msg_img2", "sessionID": "ses_owned", "type": "user"}}),
        );
        prompt.request = Some(json!({
            "id": "msg_img2",
            "text": "",
            "files": [{
                "uri": "data:image/png;base64,AQID",
                "name": "Pasted PNG",
                "source": {"type": "inline"}
            }]
        }));
        script.push(prompt);
        script.push(json_reply(
            "GET",
            "/api/session/ses_owned/message",
            json!({
                "data": [
                    {
                        "id": "msg_2",
                        "type": "assistant",
                        "finish": "stop",
                        "time": {"created": 2, "completed": 3},
                        "tokens": {"input": 420, "output": 80, "reasoning": 10, "cache": {"read": 100, "write": 20}},
                        "content": [{"type": "text", "text": "A tiny PNG."}]
                    },
                    {
                        "id": "msg_img2",
                        "type": "user",
                        "text": "",
                        "files": [{"mime": "image/png", "name": "Pasted PNG", "data": "AQID", "source": {"type": "inline"}}],
                        "time": {"created": 1}
                    }
                ],
                "cursor": {"next": null}
            }),
        ));
        let (address, server) = listen(owner.clone(), script);
        let adapter = Adapter::connect(profile, address, "secret".into()).unwrap();
        let session = adapter.create(&owner, "img2", None).unwrap();
        adapter
            .push_message(&owner, &session, "msg_img2", "", &[img], None)
            .unwrap();
        let page = adapter.history(&owner, &session, 10, None).unwrap();
        assert_eq!(page.entries.len(), 2);
        assert_eq!(page.entries[0].parts.len(), 2);
        assert_eq!(page.entries[0].parts[1]["type"], "file");
        assert_eq!(page.entries[1].info["tokens"]["input"], 420);
        assert_eq!(page.entries[1].info["tokens"]["cache"]["read"], 100);
        server.join().unwrap();
    }
}
