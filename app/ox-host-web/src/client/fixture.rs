//! Invoked by tests/native_client.py against a disposable host reached by its key.
use super::*;
use ox_desk_core::host_protocol::{Client as Frame, Server, VERSION};
use std::{
    collections::BTreeMap, env, fs, io::Write, os::unix::fs::OpenOptionsExt as _, path::PathBuf,
};

fn read(stream: &mut std::io::BufReader<UnixStream>) -> Server {
    ox_desk_core::host_protocol::read_frame(stream).unwrap()
}

fn handshake(client: &PairedClient) -> (String, std::io::BufReader<UnixStream>, Vec<String>) {
    let socket = runtime().unwrap().block_on(client.session()).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    let mut stream = std::io::BufReader::new(socket);
    writeln!(
        stream.get_mut(),
        "{}",
        serde_json::to_string(&Frame::Hello { version: VERSION }).unwrap()
    )
    .unwrap();
    let Server::Hello {
        host: Some(host),
        version: VERSION,
        capabilities,
        ..
    } = read(&mut stream)
    else {
        panic!("expected compatible host");
    };
    (host.id.unwrap(), stream, capabilities)
}

#[test]
#[ignore = "launched by the signed desktop and phone file preview fixture"]
fn paired_phone_file_preview() {
    use ox_desk_core::host_protocol::{WORKSPACE_FILE_PNG, read_workspace_file};
    let root = PathBuf::from(env::var_os("OX_TEST_NATIVE_DIR").unwrap());
    let origin = env::var("OX_TEST_ORIGIN").unwrap();
    let invite =
        Invitation::parse(&origin, &fs::read_to_string(root.join("code")).unwrap()).unwrap();
    let phone = runtime()
        .unwrap()
        .block_on(register_phone(
            invite,
            "Preview phone",
            &ClientIdentity::new(Some("ios"), None),
        ))
        .unwrap();
    let client = PairedClient::new(&origin, &phone).unwrap();
    let modern = env::var("OX_TEST_PNG_CAPABILITY").unwrap() == "1";
    let project = root.join("Beta");
    for name in ["sample.md", ".", "input.png"] {
        let (_, mut input, caps) = handshake(&client);
        assert_eq!(caps.iter().any(|cap| cap == WORKSPACE_FILE_PNG), modern);
        let mut output = input.get_ref().try_clone().unwrap();
        let file = read_workspace_file(
            &mut input,
            &mut output,
            &caps,
            "mobile-file",
            project.clone(),
            project.join(name),
            None,
        )
        .unwrap();
        match name {
            "sample.md" => assert_eq!(file.content.as_deref(), Some("Gilded observations.")),
            "." => {
                assert!(file.is_directory);
                assert!(
                    file.content
                        .unwrap()
                        .lines()
                        .any(|entry| entry == "sample.md")
                );
            }
            _ => {
                assert!(file.is_binary);
                assert_eq!(
                    file.png.map(|png| png.into_bytes()),
                    modern.then(|| fs::read(project.join("input.png")).unwrap())
                );
            }
        }
    }
}

#[test]
#[ignore = "launched by the isolated native client fixture"]
fn native_desktop() {
    let origin = env::var("OX_TEST_ORIGIN").unwrap();
    let root = PathBuf::from(env::var_os("OX_TEST_NATIVE_DIR").unwrap());
    let invite =
        Invitation::parse(&origin, &fs::read_to_string(root.join("code")).unwrap()).unwrap();
    let rt = runtime().unwrap();
    let credential = rt.block_on(register(invite, "Native fixture")).unwrap();
    let client = PairedClient::new(&origin, &credential).unwrap();
    let handshake = || handshake(&client);
    let (id, mut stream, _) = handshake();
    assert_eq!(id, fs::read_to_string(root.join("host-id")).unwrap().trim());
    writeln!(
        stream.get_mut(),
        "{}",
        serde_json::to_string(&Frame::WatchCatalog).unwrap()
    )
    .unwrap();
    assert!(matches!(read(&mut stream), Server::Snapshot { .. }));
    drop(stream);
    assert_eq!(handshake().0, id);
    let settings = |action| rt.block_on(client.settings(action)).unwrap();
    let initial_policy = settings(json!({"action":"host_mode_policy"}));
    assert_eq!(initial_policy["policy"], "follow_interface");
    let before = settings(json!({"action":"host_profile"}));
    let edit = json!({"action":"host_profile","edit":{
        "before":before, "after":{"name":"Studio","labels":["big","linux","big"]}
    }});
    let profile = settings(edit.clone());
    assert_eq!(profile["labels"], json!(["big", "linux"]));
    let conflict = rt.block_on(client.settings(edit)).unwrap_err();
    assert_eq!(
        conflict.kind(),
        std::io::ErrorKind::AlreadyExists,
        "stale host edit"
    );
    let (_, mut catalog, _) = handshake();
    writeln!(
        catalog.get_mut(),
        "{}",
        serde_json::to_string(&Frame::WatchHost).unwrap()
    )
    .unwrap();
    let Server::HostStatus { host } = read(&mut catalog) else {
        panic!("expected host details");
    };
    assert_eq!(host.name.as_deref(), Some("Studio"));
    assert_eq!(host.labels, ["big", "linux"]);
    let metrics = host.resources.unwrap();
    assert!(metrics.total_memory > 0 && metrics.available_memory <= metrics.total_memory);
    assert_eq!(metrics.os, std::env::consts::OS);
    drop(catalog);
    let devices = settings(json!({"action":"devices"}));
    assert_eq!(devices["devices"][0]["class"], "desktop");
    let snapshot = settings(json!({"action":"read_rows"}));
    assert_eq!(
        settings(
            json!({"action":"import_keys","revision":snapshot["revisions"]["keys"], "keys":[{
                "name":"BRAVE_SEARCH_API_KEY","scope":"https://api.search.brave.com/","value":"fixture-native-brave"
            }]})
        )["status"],
        "applied"
    );
    let route = ox_desk_core::store::Route::CODEX_SUBSCRIPTION;
    let project = root.join("workspace");
    assert_eq!(
        settings(json!({"action":"choose_project","route":route,"path":project}))["project"],
        project.to_str().unwrap()
    );
    check_workspace_preview(&client, &root, &project);
    if env::var_os("OX_TEST_STOCK_TURNS").is_some() {
        for (runtime, alias) in [("claude", "fixture/demo"), ("codex", "garden/demo")] {
            let path = root.join("workspace").join(runtime);
            fs::create_dir(&path).unwrap();
            let scope = json!({"project":path,"route":{"runtime":runtime,"billing":{"api":alias}}});
            settings(json!({"action":"choose_project","route":scope["route"],"path":path}));
            stock_turn(|| handshake().1, scope.clone(), &path, None, false);
            settings(json!({"action":"host_mode_policy","set":"always_write"}));
            let policy_path = root.join("workspace").join(format!("{runtime}-policy"));
            fs::create_dir(&policy_path).unwrap();
            let policy_scope = json!({"project": policy_path, "route":scope["route"]});
            settings(
                json!({"action":"choose_project","route":policy_scope["route"],"path":policy_path}),
            );
            stock_turn(
                || handshake().1,
                policy_scope,
                &policy_path,
                Some(if runtime == "codex" {
                    "workspace"
                } else {
                    "accept_edits"
                }),
                false,
            );
            settings(json!({"action":"host_mode_policy","set":"yolo_asks_every_time"}));
            let reviewed_path = root.join("workspace").join(format!("{runtime}-review"));
            fs::create_dir(&reviewed_path).unwrap();
            let reviewed_scope = json!({"project":reviewed_path,"route":scope["route"]});
            settings(
                json!({"action":"choose_project","route":reviewed_scope["route"],"path":reviewed_path}),
            );
            stock_turn(
                || handshake().1,
                reviewed_scope,
                &reviewed_path,
                Some(if runtime == "codex" {
                    "yolo"
                } else {
                    "bypass_permissions"
                }),
                true,
            );
            settings(json!({"action":"host_mode_policy","set":"follow_interface"}));
        }
        settings(json!({"action":"host_mode_policy","set":"follow_interface"}));
    }
    let home = PathBuf::from(env::var_os("HOME").unwrap());
    rt.block_on(async {
        for request in [
            json!({"preset": "shell"}),
            json!({"preset": "shell", "version": 2}),
            json!({"preset": "shell", "protocols": {
                "versions": [1],
                "capabilities": ["binary-viewport-rich-delta"],
            }}),
            // The last client before compressed viewports.
            json!({"preset": "shell", "protocols": {
                "versions": [2],
                "capabilities": ["binary-viewport-rich-delta"],
                "immediate_start": true,
            }}),
        ] {
            let request = request.to_string();
            let proof = client.proof("terminal", Some(&request)).await.unwrap();
            let mut socket = client
                .websocket("operator", json!({ "proof": proof, "request": request }))
                .await
                .unwrap();
            let frame = tokio::time::timeout(Duration::from_secs(10), socket.next())
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            let Message::Text(text) = frame else {
                panic!("expected an error for an unsupported terminal protocol");
            };
            assert!(matches!(
                serde_json::from_str::<Control>(&text).unwrap(),
                Control::Error { error } if error.contains("no common terminal protocol")
            ));
        }
    });
    rt.block_on(async {
        use ox_terminal_grid::ViewportUpdate;
        let request = json!({
            "preset": "shell",
            "protocols": {
                "versions": [1, 2, 3, 4],
                "capabilities": ["binary-viewport-rich-delta", "zstd-binary-viewport-rich-delta", "future-codec"],
                "immediate_start": true
            }
        })
        .to_string();
        let proof = client.proof("terminal", Some(&request)).await.unwrap();
        let mut socket = client
            .websocket("operator", json!({ "proof": proof, "request": request }))
            .await
            .unwrap();
        async fn frame(socket: &mut Socket) -> Message {
            tokio::time::timeout(Duration::from_secs(10), socket.next())
                .await
                .unwrap()
                .unwrap()
                .unwrap()
        }
        let Message::Text(selection) = frame(&mut socket).await else {
            panic!("expected terminal protocol selection");
        };
        assert!(matches!(
            serde_json::from_str::<Control>(&selection).unwrap(),
            Control::Selected { version: 3, capability, features }
                if capability == "zstd-binary-viewport-rich-delta"
                    && features == ["scroll-to-bottom", "replace-text"]
        ));
        let Message::Text(running) = frame(&mut socket).await else {
            panic!("expected terminal startup");
        };
        assert!(matches!(
            serde_json::from_str::<Control>(&running).unwrap(),
            Control::Running { running: true }
        ));
        let Message::Text(session) = frame(&mut socket).await else {
            panic!("expected terminal session information");
        };
        assert!(matches!(
            serde_json::from_str::<Control>(&session).unwrap(),
            Control::Session { .. }
        ));
        let Message::Binary(initial) = frame(&mut socket).await else {
            panic!("expected initial terminal viewport");
        };
        let mut stream = crate::stream_compression::Decompressor::new().unwrap();
        let mut viewport = |bytes: &[u8]| {
            WireViewport::decode(&stream.message(bytes, MAX_OUTPUT_BYTES).unwrap()).unwrap()
        };
        let initial = viewport(&initial);
        assert_eq!(initial.sequence, 1);
        assert!(matches!(initial.update, ViewportUpdate::Full(_)));

        let (rows, cols) = (
            crate::terminal_protocol::MAX_ROWS,
            crate::terminal_protocol::MAX_COLS,
        );
        socket
            .send(Message::text(
                serde_json::to_string(&Input::Resize { rows, cols }).unwrap(),
            ))
            .await
            .unwrap();
        let mut sequence = initial.sequence;
        loop {
            let Message::Binary(bytes) = frame(&mut socket).await else {
                panic!("expected resized terminal viewport");
            };
            let viewport = viewport(&bytes);
            sequence += 1;
            assert_eq!(viewport.sequence, sequence);
            if matches!(viewport.update, ViewportUpdate::Full(grid) if grid.size == (rows, cols)) {
                break;
            }
        }

        socket
            .send(Message::text(
                serde_json::to_string(&Input::Resync).unwrap(),
            ))
            .await
            .unwrap();
        loop {
            let Message::Binary(bytes) = frame(&mut socket).await else {
                panic!("expected resynced terminal viewport");
            };
            let viewport = viewport(&bytes);
            sequence += 1;
            assert_eq!(viewport.sequence, sequence);
            if matches!(viewport.update, ViewportUpdate::Full(grid) if grid.size == (rows, cols)) {
                break;
            }
        }
    });
    let home_operator = rt
        .block_on(client.operator(OpenTerminal::HostShell))
        .unwrap();
    let next_typed = |operator: &Operator| {
        rt.block_on(async {
            tokio::time::timeout(Duration::from_secs(10), operator.next())
                .await
                .expect("timed out waiting for the terminal")
                .expect("terminal disconnected")
        })
    };
    assert!(matches!(
        next_typed(&home_operator),
        Event::Running { running: true }
    ));
    assert!(home_operator.run().is_err());
    home_operator
        .keys("pwd -P > .ox-terminal-cwd; exit 0\r")
        .unwrap();
    while !matches!(next_typed(&home_operator), Event::Exit { exit: Some(0) }) {}
    assert_eq!(
        fs::read_to_string(home.join(".ox-terminal-cwd"))
            .unwrap()
            .trim(),
        home.canonicalize().unwrap().to_str().unwrap()
    );

    let (input, events) = rt
        .block_on(client.terminal(OpenTerminal::Shell {
            project: project.clone(),
        }))
        .unwrap();
    let next = || events.recv_timeout(Duration::from_secs(10)).unwrap();
    assert!(matches!(next(), Event::Running { running: true }));
    input
        .send(Input::Keys {
            text: "pwd -P > .ox-terminal-cwd; exit 7\r".into(),
        })
        .unwrap();
    while !matches!(next(), Event::Exit { exit: Some(7) }) {}
    assert_eq!(
        fs::read_to_string(project.join(".ox-terminal-cwd"))
            .unwrap()
            .trim(),
        project.canonicalize().unwrap().to_str().unwrap()
    );

    // A running program receives separate key frames before any Return.
    let operator = rt
        .block_on(client.operator(OpenTerminal::Shell {
            project: project.clone(),
        }))
        .unwrap();
    assert!(matches!(
        next_typed(&operator),
        Event::Running { running: true }
    ));
    let scrollback = "older line\\n".repeat(34);
    operator
        .keys(&format!(
            "stty -icanon -echo min 1 time 0; \
             printf '\\033[?1h\\033[?2004h\\nSCROLL-ORIGIN\\n{scrollback}\\033[31;44m界\\033[0m\\nKEYS-%s\\n' READY; \
             dd bs=1 count=29 of=.ox-terminal-keys 2>/dev/null; exit 0\r"
        ))
        .unwrap();
    loop {
        match next_typed(&operator) {
            Event::Viewport(viewport)
                if viewport
                    .grid
                    .contents()
                    .lines()
                    .any(|line| line == "KEYS-READY") =>
            {
                let cell = viewport
                    .grid
                    .rows
                    .iter()
                    .flat_map(|row| &row.cells)
                    .find(|cell| cell.text == "界")
                    .expect("colored wide glyph");
                assert!(cell.foreground.is_some());
                assert!(cell.background.is_some());
                assert_ne!(cell.foreground, cell.background);
                assert_eq!(cell.width, crate::terminal_protocol::CellWidth::Double);
                assert!(!viewport.grid.contents().contains("SCROLL-ORIGIN"));
                assert!(viewport.grid.cursor.is_some());
                break;
            }
            Event::Exit { .. } | Event::Error { .. } => {
                panic!("terminal exited before the input reader was ready")
            }
            _ => {}
        }
    }
    operator.scroll(-36).unwrap();
    loop {
        match next_typed(&operator) {
            Event::Viewport(viewport) if viewport.grid.contents().contains("SCROLL-ORIGIN") => {
                assert!(!viewport.grid.contents().contains("KEYS-READY"));
                assert_eq!(viewport.scrolled_back, Some(true));
                break;
            }
            Event::Exit { .. } | Event::Error { .. } => panic!("terminal exited during scrollback"),
            _ => {}
        }
    }
    // The live end is reachable without typing, which the reader below would see.
    operator
        .operate(Input::ScrollToBottom { scrolled_rows: 0 })
        .unwrap();
    loop {
        match next_typed(&operator) {
            Event::Viewport(viewport) if viewport.grid.contents().contains("KEYS-READY") => {
                assert!(!viewport.grid.contents().contains("SCROLL-ORIGIN"));
                assert_eq!(viewport.scrolled_back, Some(false));
                break;
            }
            Event::Exit { .. } | Event::Error { .. } => panic!("terminal exited during input"),
            _ => {}
        }
    }
    operator.scroll(-36).unwrap();
    loop {
        match next_typed(&operator) {
            Event::Viewport(viewport) if viewport.grid.contents().contains("SCROLL-ORIGIN") => {
                assert!(!viewport.grid.contents().contains("KEYS-READY"));
                assert_eq!(viewport.scrolled_back, Some(true));
                break;
            }
            Event::Exit { .. } | Event::Error { .. } => panic!("terminal exited during scrollback"),
            _ => {}
        }
    }
    operator.keys("é").unwrap();
    loop {
        match next_typed(&operator) {
            Event::Viewport(viewport) if viewport.grid.contents().contains("KEYS-READY") => {
                assert!(!viewport.grid.contents().contains("SCROLL-ORIGIN"));
                assert_eq!(viewport.scrolled_back, Some(false));
                break;
            }
            Event::Exit { .. } | Event::Error { .. } => panic!("terminal exited during input"),
            _ => {}
        }
    }
    operator
        .key(crate::terminal_protocol::TerminalKey {
            name: "up".into(),
            ..Default::default()
        })
        .unwrap();
    operator
        .operate(Input::KeySequence {
            events: vec![
                crate::terminal_protocol::TerminalKey {
                    name: "backspace".into(),
                    ..Default::default()
                },
                crate::terminal_protocol::TerminalKey {
                    name: "delete".into(),
                    additional_presses: 1,
                    ..Default::default()
                },
            ],
        })
        .unwrap();
    operator.paste("a\nb").unwrap();
    while !matches!(next_typed(&operator), Event::Exit { exit: Some(0) }) {}
    assert_eq!(
        fs::read(project.join(".ox-terminal-keys")).unwrap(),
        "é\x1bOA\x7f\x1b[3~\x1b[3~\x1b[200~a\nb\x1b[201~".as_bytes()
    );
    // Enable opt-in terminal confirmation to verify the Claude sign-in review
    // path; dropping it after the preview starts no process and leaves the grant
    // untouched.
    let confirmed = rt
        .block_on(client.settings(json!({
            "action": "confirm_terminal_start",
            "enabled": true,
        })))
        .unwrap();
    assert_eq!(confirmed["confirm_terminal_start"], true);
    let claude = rt
        .block_on(client.operator(OpenTerminal::ClaudeLogin))
        .unwrap();
    let Some(Event::Review { review, .. }) = rt.block_on(claude.next()) else {
        panic!("expected the Claude sign-in review");
    };
    assert!(review.ends_with("login claude"), "{review}");
    drop(claude);
    let _ = rt.block_on(client.settings(json!({
        "action": "confirm_terminal_start",
        "enabled": false,
    })));
    rt.block_on(client.revoke_self()).unwrap();
    assert!(rt.block_on(client.session()).is_err());
    assert!(
        rt.block_on(
            client.settings(ox_desk_core::settings_protocol::workspace_preview::request(
                Some(true)
            ))
        )
        .is_err()
    );
    credential.discard_key().unwrap();
}

fn check_workspace_preview(
    client: &PairedClient,
    root: &std::path::Path,
    project: &std::path::Path,
) {
    use ox_desk_core::host_protocol::ProjectEdit;
    use ox_desk_core::settings_protocol::workspace_preview as policy;
    let rt = runtime().unwrap();
    rt.block_on(client.edit_project(
        &ProjectEdit::Create {
            name: "Preview fixture".into(),
            repository: None,
            folders: vec![project.to_owned()],
        },
        None,
    ))
    .unwrap();
    let status = |enabled| {
        policy::parse_reply(
            rt.block_on(client.settings(policy::request(enabled)))
                .unwrap(),
        )
        .unwrap()
    };
    let (_, mut stream, capabilities) = handshake(client);
    assert!(
        capabilities
            .iter()
            .any(|c| c == ox_desk_core::host_protocol::WORKSPACE_FILE_PNG),
        "the signed peer must receive the host's PNG-read capability"
    );
    let mut preview = |project: &std::path::Path, path: &std::path::Path| {
        writeln!(
            stream.get_mut(),
            "{}",
            json!({"type": "read_workspace_file", "id": "outside-preview", "project": project, "path": path, "include_png": true})
        )
        .unwrap();
        read(&mut stream)
    };
    let outside = root.join("outside.png");
    let image = include_bytes!("../../../packaging/ox-desktop.png");
    fs::write(&outside, image).unwrap();
    let protected = PathBuf::from(env::var_os("CODEX_HOME").unwrap()).join("ox-api-keys.json");
    assert!(protected.exists());
    assert!(!status(None).enabled());
    assert!(
        matches!(preview(project, &outside), Server::Error { message, .. } if policy::is_outside_workspace(&message))
    );
    assert!(
        matches!(preview(project, &protected), Server::Error { message, .. } if message.contains("credential"))
    );
    assert!(status(Some(true)).configured);
    assert!(status(None).enabled());
    let Server::WorkspaceFile { file, .. } = preview(project, &outside) else {
        panic!("file preview did not succeed after enabling access");
    };
    assert_eq!(file.path, outside.canonicalize().unwrap());
    assert_eq!(file.png.unwrap().into_bytes(), image.as_slice());
    assert!(
        matches!(preview(project, &protected), Server::Error { message, .. } if message.contains("credential"))
    );
    assert!(
        matches!(preview(&root.join("unregistered"), &outside), Server::Error { message, .. } if message.contains("project is not available"))
    );
    assert!(!status(Some(false)).enabled());
    assert!(
        matches!(preview(project, &outside), Server::Error { message, .. } if policy::is_outside_workspace(&message))
    );
}

/// Copy one reviewed key from a real source host to an already verified
/// destination through the same signed settings calls the phone uses. The
/// source host reaches the destination by its key over loopback, so this
/// covers the host-to-host path without a relay.
#[test]
#[ignore = "launched by the isolated native key transfer fixture"]
fn native_key_copy() {
    let origin = env::var("OX_TEST_ORIGIN").unwrap();
    let root = PathBuf::from(env::var_os("OX_TEST_NATIVE_DIR").unwrap());
    let fixture: Value =
        serde_json::from_str(&fs::read_to_string(root.join("keys.json")).unwrap()).unwrap();
    let destination: Value =
        serde_json::from_str(&fs::read_to_string(root.join("destination.json")).unwrap()).unwrap();
    let invite =
        Invitation::parse(&origin, &fs::read_to_string(root.join("code")).unwrap()).unwrap();
    let rt = runtime().unwrap();
    let credential = rt.block_on(register(invite, "Native key copy")).unwrap();
    let client = PairedClient::new(&origin, &credential).unwrap();
    let settings = |action| rt.block_on(client.settings(action));
    let transfer = &fixture["transfer"];
    let unrelated = &fixture["unrelated"];
    let name = transfer["name"].as_str().unwrap();
    let scope = transfer["scope"].as_str().unwrap();
    let value = transfer["value"].as_str().unwrap();

    assert!(
        settings(json!({"action":"key_destinations"})).unwrap()["hosts"]
            .as_array()
            .unwrap()
            .is_empty(),
        "the source starts without a key destination"
    );

    // The source host itself is refused as a destination before anything is
    // saved, with the same destination control the desktop uses.
    let refused = settings(json!({
        "action":"pair_key_destination",
        "address":destination["own_url"],
        "code":""
    }))
    .unwrap_err()
    .to_string();
    assert!(refused.contains("Choose a different host"), "{refused}");
    assert!(
        settings(json!({"action":"key_destinations"})).unwrap()["hosts"]
            .as_array()
            .unwrap()
            .is_empty(),
        "a refused destination is not saved"
    );

    // Pair the real destination. This is the already verified destination the
    // review and send below use; the host identity is the receiver's own.
    let paired = settings(json!({
        "action":"pair_key_destination",
        "address":destination["address"],
        "code":""
    }))
    .unwrap();
    assert_eq!(paired["id"], destination["id"], "{paired}");
    assert_eq!(paired["origin"], destination["origin"], "{paired}");
    let host = paired["id"].as_str().unwrap().to_owned();
    let destinations = settings(json!({"action":"key_destinations"})).unwrap();
    let saved = destinations["hosts"].as_array().unwrap();
    assert_eq!(saved.len(), 1, "{destinations}");
    assert_eq!(saved[0]["id"], destination["id"]);

    let review = settings(json!({"action":"review_key_transfer","host":host})).unwrap();
    assert!(
        !review.to_string().contains(value),
        "the review reply must not expose the credential value"
    );
    let row = review["rows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["key"]["name"] == name && row["key"]["scope"] == scope)
        .expect("the selected credential is reviewable");
    assert_eq!(row["available"], true);
    assert_eq!(row["selected"], true);
    let pairing = review["pairing"].as_str().unwrap().to_owned();
    let source = review["source"].as_str().unwrap().to_owned();
    let target = review["target"].as_str().unwrap().to_owned();
    assert!(!pairing.is_empty() && !source.is_empty() && !target.is_empty());

    // A source revision change between review and send is refused rather than
    // copying an unreviewed set. The unrelated key is rotated through the same
    // signed settings path.
    let snapshot = settings(json!({"action":"read_rows"})).unwrap();
    let edit = settings(json!({
        "action":"edit_key",
        "name":unrelated["name"],
        "scope":unrelated["scope"],
        "value":"fixture-native-source-rotated",
        "revision":snapshot["revisions"]["keys"]
    }))
    .unwrap();
    assert_eq!(edit["status"], "applied", "{edit}");
    let selected = json!([{"name":name,"scope":scope}]);
    let stale = settings(json!({
        "action":"send_key_transfer",
        "host":host,
        "pairing":pairing,
        "source":source,
        "target":target,
        "selected":selected
    }))
    .unwrap_err()
    .to_string();
    assert!(stale.contains("Review the transfer again"), "{stale}");
    assert!(
        !stale.contains(value),
        "a refused send must not expose the credential value"
    );

    // Review the new source revision and send the same single key.
    let review = settings(json!({"action":"review_key_transfer","host":host})).unwrap();
    let sent = settings(json!({
        "action":"send_key_transfer",
        "host":host,
        "pairing":review["pairing"],
        "source":review["source"],
        "target":review["target"],
        "selected":[{"name":name,"scope":scope}]
    }))
    .unwrap();
    assert_eq!(sent["sent"], 1, "{sent}");
    let message = sent["message"].as_str().unwrap_or_default();
    assert!(
        message.starts_with("Sent 1 key to "),
        "unexpected receipt: {sent}"
    );
    assert!(
        !sent.to_string().contains(value),
        "the send receipt must not expose the credential value"
    );
    // The exact replies survive the harness so the Python fixture can check
    // them beside the persisted source and receiver state.
    fs::write(
        root.join("review.json"),
        serde_json::to_vec(&review).unwrap(),
    )
    .unwrap();
    fs::write(root.join("sent.json"), serde_json::to_vec(&sent).unwrap()).unwrap();

    rt.block_on(client.revoke_self()).unwrap();
    assert!(rt.block_on(client.session()).is_err());
    credential.discard_key().unwrap();
}

#[test]
#[ignore = "launched on either side of a restart by the native client fixture"]
fn native_pairing_restart() {
    let origin = env::var("OX_TEST_ORIGIN").unwrap();
    let root = PathBuf::from(env::var_os("OX_TEST_NATIVE_DIR").unwrap());
    let phase = env::var("OX_TEST_NATIVE_RESTART_PHASE").unwrap();
    let saved = root.join("fixture-credential.json");
    let rt = runtime().unwrap();
    let credential = match phase.as_str() {
        "pair" => {
            let invite =
                Invitation::parse(&origin, &fs::read_to_string(root.join("code")).unwrap())
                    .unwrap();
            let credential = rt.block_on(register(invite, "Restart fixture")).unwrap();
            let file = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&saved)
                .unwrap();
            serde_json::to_writer(file, &credential).unwrap();
            credential
        }
        "reconnect" => serde_json::from_reader(fs::File::open(&saved).unwrap()).unwrap(),
        _ => panic!("unknown native restart fixture phase"),
    };

    let client = PairedClient::new(&origin, &credential).unwrap();
    let (id, catalog, _) = handshake(&client);
    assert_eq!(id, fs::read_to_string(root.join("host-id")).unwrap().trim());
    drop(catalog);
    let response = rt
        .block_on(client.settings(json!({"action":"devices"})))
        .unwrap();
    assert_eq!(response["devices"][0]["class"], "desktop");
    if phase == "reconnect" {
        rt.block_on(client.revoke_self()).unwrap();
        assert!(rt.block_on(client.session()).is_err());
        credential.discard_key().unwrap();
        fs::remove_file(saved).unwrap();
    }
}

#[test]
#[ignore = "launched by the isolated native continuity fixture"]
fn native_continuity_approval() {
    let origin = env::var("OX_TEST_ORIGIN").unwrap();
    let root = PathBuf::from(env::var_os("OX_TEST_NATIVE_DIR").unwrap());
    let supplied: Value =
        serde_json::from_str(&fs::read_to_string(root.join("scope.json")).unwrap()).unwrap();
    assert_eq!(
        supplied.as_object().map(|scope| scope.len()),
        Some(3),
        "the fixture supplies exactly the canonical thread, project and route"
    );
    let thread = supplied["thread"]
        .as_str()
        .filter(|thread| !thread.is_empty())
        .expect("the fixture supplies the exact canonical thread")
        .to_owned();
    assert!(
        supplied["project"].is_string(),
        "the fixture supplies the project"
    );
    assert!(
        supplied["route"].is_object(),
        "the fixture supplies the route"
    );
    let scope = json!({
        "project": supplied["project"].clone(),
        "route": supplied["route"].clone(),
    });
    let invite =
        Invitation::parse(&origin, &fs::read_to_string(root.join("code")).unwrap()).unwrap();
    let rt = runtime().unwrap();
    let credential = rt.block_on(register(invite, "Native continuity")).unwrap();
    let client = PairedClient::new(&origin, &credential).unwrap();
    let host_id = fs::read_to_string(root.join("host-id")).unwrap();
    let host_id = host_id.trim();
    let handshake = || {
        let socket = rt.block_on(client.session()).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(75)))
            .unwrap();
        let mut stream = std::io::BufReader::new(socket);
        writeln!(
            stream.get_mut(),
            "{}",
            serde_json::to_string(&Frame::Hello { version: VERSION }).unwrap()
        )
        .unwrap();
        let Server::Hello {
            host: Some(host),
            version: VERSION,
            ..
        } = read(&mut stream)
        else {
            panic!("expected compatible host");
        };
        assert_eq!(host.id.as_deref(), Some(host_id));
        stream
    };
    let subscribe = |stream: &mut std::io::BufReader<UnixStream>| {
        writeln!(
            stream.get_mut(),
            "{}",
            serde_json::to_string(&json!({
                "type": "subscribe", "scope": scope, "terminal": false, "after": null
            }))
            .unwrap()
        )
        .unwrap();
    };
    let mut stream = handshake();
    subscribe(&mut stream);
    let mut allow: Option<(Value, String, usize)> = None;
    let mut finished = false;
    while allow.is_none() || !finished {
        let frame = serde_json::to_value(read(&mut stream)).unwrap();
        assert_ne!(frame["type"], "error", "{}", frame["message"]);
        let asks = match frame["type"].as_str() {
            Some("snapshot") => {
                let state = frame["scopes"]
                    .as_array()
                    .and_then(|scopes| scopes.iter().find(|state| state["scope"] == scope))
                    .unwrap_or_else(|| {
                        panic!("host did not subscribe the supplied project and route: {scope}")
                    });
                state["asks"].as_array().cloned().unwrap_or_default()
            }
            Some("delta") => {
                assert_eq!(frame["scope"], scope, "the host scoped the change exactly");
                let changes = frame["changes"].as_array().cloned().unwrap_or_default();
                finished = allow.is_some()
                    && changes.iter().any(|change| {
                        change["kind"] == "notification"
                            && change["event"] == "finished"
                            && change["thread"].as_str() == Some(thread.as_str())
                    });
                changes
                    .iter()
                    .filter(|change| change["kind"] == "asks")
                    .flat_map(|change| change["asks"].as_array().cloned().unwrap_or_default())
                    .collect()
            }
            _ => continue,
        };
        if allow.is_none()
            && let Some(ask) = asks
                .iter()
                .find(|ask| ask["thread"].as_str() == Some(thread.as_str()))
        {
            let (id, token, choice) = stock_allow(ask);
            writeln!(
                stream.get_mut(),
                "{}",
                serde_json::to_string(&json!({
                    "type": "act",
                    "id": "continuity-allow",
                    "scope": scope,
                    "approval": &token,
                    "action": {"answer_ask": [&id, choice]},
                }))
                .unwrap()
            )
            .unwrap();
            allow = Some((id, token, choice));
        }
    }
    let (ask_id, _, _) = allow.expect("the exact thread had a pending stock approval");
    // A fresh subscription proves the host no longer lists the approval, rather
    // than only that the allowed tool happened to finish.
    drop(stream);
    let mut check = handshake();
    subscribe(&mut check);
    loop {
        let frame = serde_json::to_value(read(&mut check)).unwrap();
        assert_ne!(frame["type"], "error", "{}", frame["message"]);
        if frame["type"] != "snapshot" {
            continue;
        }
        let state = frame["scopes"]
            .as_array()
            .and_then(|scopes| scopes.iter().find(|state| state["scope"] == scope))
            .unwrap_or_else(|| {
                panic!("host did not resubscribe the supplied project and route: {scope}")
            });
        assert!(
            state["asks"]
                .as_array()
                .into_iter()
                .flatten()
                .all(|ask| ask["id"] != ask_id),
            "the allowed approval must clear"
        );
        break;
    }
    drop(check);
    rt.block_on(client.revoke_self()).unwrap();
    assert!(rt.block_on(client.session()).is_err());
    credential.discard_key().unwrap();
}

#[test]
#[ignore = "launched by the isolated native continuity stream fixture"]
fn native_continuity_stream() {
    let origin = env::var("OX_TEST_ORIGIN").unwrap();
    let root = PathBuf::from(env::var_os("OX_TEST_NATIVE_DIR").unwrap());
    let supplied: Value =
        serde_json::from_str(&fs::read_to_string(root.join("stream.json")).unwrap()).unwrap();
    assert_eq!(
        supplied.as_object().map(|scope| scope.len()),
        Some(2),
        "the fixture supplies exactly the project and route"
    );
    let project = PathBuf::from(
        supplied["project"]
            .as_str()
            .expect("the fixture supplies the project"),
    );
    assert!(
        supplied["route"].is_object(),
        "the fixture supplies the route"
    );
    let scope = json!({"project": project, "route": supplied["route"].clone()});
    let invite =
        Invitation::parse(&origin, &fs::read_to_string(root.join("code")).unwrap()).unwrap();
    let rt = runtime().unwrap();
    let credential = rt
        .block_on(register(invite, "Native continuity stream"))
        .unwrap();
    let client = PairedClient::new(&origin, &credential).unwrap();
    let host_id = fs::read_to_string(root.join("host-id")).unwrap();
    let host_id = host_id.trim();
    let socket = rt.block_on(client.session()).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(75)))
        .unwrap();
    let mut stream = std::io::BufReader::new(socket);
    writeln!(
        stream.get_mut(),
        "{}",
        serde_json::to_string(&Frame::Hello { version: VERSION }).unwrap()
    )
    .unwrap();
    let Server::Hello {
        host: Some(host), ..
    } = read(&mut stream)
    else {
        panic!("expected compatible host");
    };
    assert_eq!(host.id.as_deref(), Some(host_id));
    let send = |stream: &mut std::io::BufReader<UnixStream>, frame: Value| {
        writeln!(stream.get_mut(), "{frame}").unwrap()
    };
    send(
        &mut stream,
        json!({"type":"subscribe","scope":scope,"terminal":false,"after":null}),
    );
    loop {
        let frame = serde_json::to_value(read(&mut stream)).unwrap();
        assert_ne!(frame["type"], "error", "{}", frame["message"]);
        if frame["scopes"].as_array().is_some_and(|scopes| {
            scopes.iter().any(|state| {
                state["scope"] == scope
                    && state["capabilities"]
                        .as_array()
                        .is_some_and(|caps| caps.contains(&json!("start")))
            })
        }) {
            break;
        }
    }
    send(
        &mut stream,
        json!({"type":"act","id":"stream-start","scope":scope,"approval":null,
               "action":{"send_text":[null,"Marigold APPROVAL shared"]}}),
    );
    let witness = |event: &str| {
        let mut file = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(root.join("witness"))
            .unwrap();
        writeln!(file, "{event}").unwrap();
    };
    let mut thread: Option<String> = None;
    let mut asked = false;
    let mut approved = false;
    let mut first = false;
    let mut texts: BTreeMap<(String, String), String> = BTreeMap::new();
    loop {
        let frame = serde_json::to_value(read(&mut stream)).unwrap();
        assert_ne!(frame["type"], "error", "{}", frame["message"]);
        if frame["type"] == "opened" && frame["id"] == "stream-start" {
            assert_eq!(frame["scope"], scope);
            let opened = frame["thread"]
                .as_str()
                .filter(|thread| !thread.is_empty())
                .expect("the host opened the new thread");
            if let Some(thread) = &thread {
                assert_eq!(thread, opened);
            } else {
                fs::write(root.join("thread"), format!("{opened}\n")).unwrap();
                thread = Some(opened.to_owned());
            }
        }
        for change in frame["changes"].as_array().into_iter().flatten() {
            if change["kind"] == "asks" {
                for ask in change["asks"].as_array().into_iter().flatten() {
                    let Some(id) = ask["thread"].as_str() else {
                        continue;
                    };
                    if thread.is_none() {
                        fs::write(root.join("thread"), format!("{id}\n")).unwrap();
                        thread = Some(id.to_owned());
                    }
                    assert_eq!(thread.as_deref(), Some(id));
                    let _ = stock_allow(ask);
                    if !asked {
                        witness("ask");
                        asked = true;
                    }
                }
            }
            if let Some(thread) = &thread {
                if !approved
                    && change["kind"] == "notification"
                    && change["event"] == "finished"
                    && change["thread"].as_str() == Some(thread.as_str())
                {
                    assert!(
                        asked,
                        "the tool approval must precede the first completed turn"
                    );
                    assert_eq!(
                        fs::read_to_string(project.join("approved.txt"))
                            .unwrap()
                            .trim(),
                        "accepted",
                        "the desktop-approved tool wrote its marker"
                    );
                    approved = true;
                    witness("approved");
                }
                collect_stream_text(change, thread, &mut texts);
            }
        }
        if thread.is_some() {
            let text = texts.values().map(String::as_str).collect::<String>();
            if !first && text.contains("Copperstream") {
                assert!(
                    !text.contains("Sunbeam"),
                    "the first chunk arrived with the final chunk"
                );
                first = true;
                witness("first");
            }
            if first && text.contains("Copperstream Sunbeam") {
                witness("final");
                break;
            }
        }
    }
    assert!(
        asked,
        "the native client witnessed the pending stock approval"
    );
    assert!(
        approved,
        "the native client witnessed the approved tool finish"
    );
    assert!(first, "the native client witnessed the split turn");
    rt.block_on(client.revoke_self()).unwrap();
    assert!(rt.block_on(client.session()).is_err());
    credential.discard_key().unwrap();
}

#[test]
#[ignore = "launched by the isolated native continuity stop fixture"]
fn native_continuity_stop() {
    let origin = env::var("OX_TEST_ORIGIN").unwrap();
    let root = PathBuf::from(env::var_os("OX_TEST_NATIVE_DIR").unwrap());
    let supplied: Value =
        serde_json::from_str(&fs::read_to_string(root.join("scope.json")).unwrap()).unwrap();
    assert_eq!(
        supplied.as_object().map(|scope| scope.len()),
        Some(3),
        "the fixture supplies exactly the canonical thread, project and route"
    );
    let thread = supplied["thread"]
        .as_str()
        .filter(|thread| !thread.is_empty())
        .expect("the fixture supplies the exact canonical thread")
        .to_owned();
    let project = PathBuf::from(
        supplied["project"]
            .as_str()
            .expect("the fixture supplies the project"),
    );
    assert!(
        supplied["route"].is_object(),
        "the fixture supplies the route"
    );
    let scope = json!({"project": project, "route": supplied["route"].clone()});
    let invite =
        Invitation::parse(&origin, &fs::read_to_string(root.join("code")).unwrap()).unwrap();
    let rt = runtime().unwrap();
    let credential = rt
        .block_on(register(invite, "Native continuity stop"))
        .unwrap();
    let client = PairedClient::new(&origin, &credential).unwrap();
    let host_id = fs::read_to_string(root.join("host-id")).unwrap();
    let host_id = host_id.trim();
    let socket = rt.block_on(client.session()).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(75)))
        .unwrap();
    let mut stream = std::io::BufReader::new(socket);
    writeln!(
        stream.get_mut(),
        "{}",
        serde_json::to_string(&Frame::Hello { version: VERSION }).unwrap()
    )
    .unwrap();
    let Server::Hello {
        host: Some(host), ..
    } = read(&mut stream)
    else {
        panic!("expected compatible host");
    };
    assert_eq!(host.id.as_deref(), Some(host_id));
    let send = |stream: &mut std::io::BufReader<UnixStream>, frame: Value| {
        writeln!(stream.get_mut(), "{frame}").unwrap()
    };
    let next = |stream: &mut std::io::BufReader<UnixStream>| {
        let frame = serde_json::to_value(read(stream)).unwrap();
        assert_ne!(frame["type"], "error", "{}", frame["message"]);
        frame
    };
    let witness = |event: &str| {
        let mut file = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(root.join("witness"))
            .unwrap();
        writeln!(file, "{event}").unwrap();
    };
    let confirm = |name: &str| {
        // Python drives the real desktop at both stages, so the gate keeps the
        // confirmed YOLO and pending Stop witness order deterministic.
        let gate = root.join(name);
        let deadline = std::time::Instant::now() + Duration::from_secs(60);
        while !gate.exists() {
            assert!(
                std::time::Instant::now() < deadline,
                "the desktop never confirmed {name}"
            );
            std::thread::sleep(Duration::from_millis(50));
        }
    };
    send(
        &mut stream,
        json!({"type":"subscribe","scope":scope,"terminal":false,"after":null}),
    );
    let finished = |frame: &Value| {
        frame["changes"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|change| {
                change["kind"] == "notification"
                    && change["event"] == "finished"
                    && change["thread"].as_str() == Some(thread.as_str())
            })
    };
    let asks = |frame: &Value| -> Option<Vec<Value>> {
        if let Some(state) = scope_state(frame, &scope) {
            return Some(state["asks"].as_array().cloned().unwrap_or_default());
        }
        frame["changes"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|change| change["kind"] == "asks")
            .map(|change| change["asks"].as_array().cloned().unwrap_or_default())
    };
    // The stream fixture created this thread; opening it here proves the host
    // kept it and the signed client can drive its mode and turns.
    loop {
        let frame = next(&mut stream);
        if scope_state(&frame, &scope).is_some_and(|state| {
            state["sessions"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|session| session["id"].as_str() == Some(thread.as_str()))
        }) {
            break;
        }
    }
    send(
        &mut stream,
        json!({"type":"act","id":"confirm-yolo","scope":scope,"approval":null,
               "action":{"set_access":[thread,"bypass_permissions"]}}),
    );
    loop {
        let frame = next(&mut stream);
        if session_access(&frame, &scope, &thread).as_deref() == Some("bypass_permissions") {
            break;
        }
    }
    witness("yolo");
    send(
        &mut stream,
        json!({"type":"act","id":"yolo-turn","scope":scope,"approval":null,
               "action":{"send_text":[thread,"APPROVAL verify confirmed full access"]}}),
    );
    loop {
        let frame = next(&mut stream);
        assert!(
            asks(&frame)
                .into_iter()
                .flatten()
                .all(|ask| ask["thread"].as_str() != Some(thread.as_str())),
            "the confirmed YOLO turn asked for approval"
        );
        if finished(&frame) {
            break;
        }
    }
    assert_eq!(
        fs::read_to_string(project.join("approved.txt"))
            .unwrap()
            .trim(),
        "accepted",
        "the confirmed YOLO mode ran the stock tool without an approval"
    );
    witness("yolo-approved");
    confirm("default");
    send(
        &mut stream,
        json!({"type":"act","id":"restore-default","scope":scope,"approval":null,
               "action":{"set_access":[thread,"default"]}}),
    );
    loop {
        let frame = next(&mut stream);
        if session_access(&frame, &scope, &thread).as_deref() == Some("default") {
            break;
        }
    }
    witness("default");
    send(
        &mut stream,
        json!({"type":"act","id":"stop-turn","scope":scope,"approval":null,
               "action":{"send_text":[thread,"APPROVAL manual stop"]}}),
    );
    loop {
        let frame = next(&mut stream);
        if let Some(ask) = asks(&frame)
            .into_iter()
            .flatten()
            .find(|ask| ask["thread"].as_str() == Some(thread.as_str()))
        {
            assert_eq!(ask["title"], "Allow Claude tool call");
            break;
        }
    }
    witness("ask-stop");
    confirm("stop");
    send(
        &mut stream,
        json!({"type":"act","id":"stop-now","scope":scope,"approval":null,
               "action":{"stop":thread}}),
    );
    let mut finished_turn = false;
    let mut stopped = false;
    let mut cleared = false;
    loop {
        let frame = next(&mut stream);
        finished_turn |= finished(&frame);
        stopped |= session_outcome(&frame, &scope, &thread).as_deref() == Some("stopped");
        cleared |= asks(&frame).is_some_and(|asks| {
            asks.iter()
                .all(|ask| ask["thread"].as_str() != Some(thread.as_str()))
        });
        if finished_turn && stopped && cleared {
            break;
        }
    }
    assert!(
        !project.join("approved.txt").exists(),
        "the stopped tool ran"
    );
    witness("stopped");
    rt.block_on(client.revoke_self()).unwrap();
    assert!(rt.block_on(client.session()).is_err());
    credential.discard_key().unwrap();
}

#[test]
#[ignore = "launched by the isolated native continuity terminal fixture"]
fn native_continuity_terminal() {
    let origin = env::var("OX_TEST_ORIGIN").unwrap();
    let root = PathBuf::from(env::var_os("OX_TEST_NATIVE_DIR").unwrap());
    let supplied: Value =
        serde_json::from_str(&fs::read_to_string(root.join("terminal.json")).unwrap()).unwrap();
    assert_eq!(
        supplied.as_object().map(|scope| scope.len()),
        Some(3),
        "the fixture supplies exactly the canonical thread, project and route"
    );
    let thread = supplied["thread"]
        .as_str()
        .filter(|thread| !thread.is_empty())
        .expect("the fixture supplies the exact canonical thread")
        .to_owned();
    let project = PathBuf::from(
        supplied["project"]
            .as_str()
            .expect("the fixture supplies the project"),
    );
    assert!(
        supplied["route"].is_object(),
        "the fixture supplies the route"
    );
    let scope: Scope = serde_json::from_value(json!({
        "project": &project,
        "route": supplied["route"].clone(),
    }))
    .unwrap();
    assert_eq!(scope.project, project);
    assert_eq!(scope.route.runtime, ox_desk_core::runtime::Runtime::Claude);
    assert_eq!(
        scope.route.billing,
        ox_desk_core::runtime::Billing::Api("fixture/demo".into()),
        "the terminal resumes the stock Claude billing route the fixture named"
    );
    let wire_scope = serde_json::to_value(&scope).unwrap();
    let invite =
        Invitation::parse(&origin, &fs::read_to_string(root.join("code")).unwrap()).unwrap();
    let rt = runtime().unwrap();
    let credential = rt
        .block_on(register(invite, "Native continuity terminal"))
        .unwrap();
    let client = PairedClient::new(&origin, &credential).unwrap();
    let host_id = fs::read_to_string(root.join("host-id")).unwrap();
    let host_id = host_id.trim();
    let witness = |event: &str| {
        let mut file = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(root.join("witness"))
            .unwrap();
        writeln!(file, "{event}").unwrap();
    };
    // The same signed session stream the phone keeps open. Subscribe and open
    // the exact thread before the terminal, then read it across the handoff.
    let socket = rt.block_on(client.session()).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(75)))
        .unwrap();
    let mut stream = std::io::BufReader::new(socket);
    writeln!(
        stream.get_mut(),
        "{}",
        serde_json::to_string(&Frame::Hello { version: VERSION }).unwrap()
    )
    .unwrap();
    let Server::Hello {
        host: Some(host), ..
    } = read(&mut stream)
    else {
        panic!("expected compatible host");
    };
    assert_eq!(host.id.as_deref(), Some(host_id));
    let send = |stream: &mut std::io::BufReader<UnixStream>, frame: Value| {
        writeln!(stream.get_mut(), "{frame}").unwrap()
    };
    send(
        &mut stream,
        json!({"type":"subscribe","scope":wire_scope,"terminal":false,"after":null}),
    );
    // A snapshot carries no items: ask for the thread's, as a client opening it does.
    send(
        &mut stream,
        json!({"type":"act","id":"read-items","scope":wire_scope,"approval":null,
               "action":{"read_items":[thread,null]}}),
    );
    let mut texts: BTreeMap<(String, String), String> = BTreeMap::new();
    let sendable = |frame: &Value| {
        session_rows(frame, &wire_scope).into_iter().any(|row| {
            row["id"].as_str() == Some(thread.as_str())
                && row["capabilities"].as_array().is_some_and(|caps| {
                    caps.iter()
                        .any(|cap| matches!(cap.as_str(), Some("send" | "steer")))
                })
        })
    };
    let has_text = |frame: &Value, texts: &BTreeMap<(String, String), String>, expected: &str| {
        scope_state(frame, &wire_scope)
            .and_then(|state| state["transcripts"].as_object())
            .and_then(|transcripts| transcripts.get(&thread))
            .and_then(|timeline| timeline["items"].as_array())
            .is_some_and(|items| {
                items.iter().any(|item| {
                    item["text"]
                        .as_str()
                        .is_some_and(|text| text.contains(expected))
                })
            })
            || texts
                .values()
                .map(String::as_str)
                .collect::<String>()
                .contains(expected)
    };
    let same_scope = |frame: &Value, label: &str| {
        if frame["scope"]
            .as_object()
            .is_some_and(|scope| !scope.is_empty())
        {
            assert_eq!(frame["scope"], wire_scope, "{label}");
        }
    };
    let mut original = false;
    let mut idle = false;
    while !original || !idle {
        let frame = serde_json::to_value(read(&mut stream)).unwrap();
        assert_ne!(frame["type"], "error", "{}", frame["message"]);
        same_scope(&frame, "the host kept the exact scope");
        for change in frame["changes"].as_array().into_iter().flatten() {
            collect_stream_text(change, &thread, &mut texts);
        }
        original |= has_text(&frame, &texts, "Copperstream Sunbeam");
        idle |= sendable(&frame);
    }
    send(
        &mut stream,
        json!({"type":"act","id":"select-thread","scope":wire_scope,"approval":null,
               "action":{"select_thread":thread}}),
    );
    loop {
        let frame = serde_json::to_value(read(&mut stream)).unwrap();
        assert_ne!(frame["type"], "error", "{}", frame["message"]);
        same_scope(
            &frame,
            "the signed client opened the thread on the exact scope",
        );
        for change in frame["changes"].as_array().into_iter().flatten() {
            collect_stream_text(change, &thread, &mut texts);
        }
        if frame["type"] == "ack" && frame["id"] == "select-thread" {
            break;
        }
    }
    // Enable opt-in terminal start confirmation to verify the reviewed Run path.
    let confirmed = rt
        .block_on(client.settings(json!({
            "action": "confirm_terminal_start",
            "enabled": true,
        })))
        .unwrap();
    assert_eq!(confirmed["confirm_terminal_start"], true);
    let operator = rt
        .block_on(client.operator(OpenTerminal::NativeSession {
            scope: scope.clone(),
            thread: thread.clone(),
        }))
        .unwrap();
    let Some(Event::Review { review, cwd, .. }) = rt.block_on(operator.next()) else {
        panic!("expected the native session's exact command review");
    };
    assert_eq!(cwd, project, "the terminal runs in the scope's project");
    let native = thread
        .split(':')
        .nth(2)
        .filter(|id| !id.is_empty())
        .expect("the canonical thread carries its stock Claude session ID");
    assert!(
        review.ends_with(&format!("claude --model fixture/demo --resume {native}")),
        "the preview names the exact stock argv and route: {review}"
    );
    assert_eq!(
        operator.keys("exit 0\r").unwrap_err().kind(),
        io::ErrorKind::InvalidInput,
        "no input reaches the terminal before the reviewed Run"
    );
    witness("review");

    operator.run().unwrap();
    assert!(matches!(
        rt.block_on(operator.next()),
        Some(Event::Running { running: true })
    ));
    witness("running");
    let mut screen = String::new();
    while screen.trim().is_empty() {
        match rt.block_on(operator.next()) {
            Some(Event::Viewport(viewport)) => screen = viewport.grid.contents(),
            Some(Event::Error { error }) => panic!("the terminal failed: {error}"),
            Some(Event::Exit { .. }) => panic!("the terminal exited before drawing its screen"),
            Some(_) => {}
            None => panic!("the operator socket ended before drawing a screen"),
        }
    }
    witness("screen");
    // Disconnect leaves the PTY and its native lease with the host. Attach to
    // the exact session before explicitly closing it to return the lease.
    drop(operator);
    let sessions = rt.block_on(client.list_terminals()).unwrap();
    let session = sessions
        .into_iter()
        .find(|session| {
            session.matches(&OpenTerminal::NativeSession {
                scope: scope.clone(),
                thread: thread.clone(),
            })
        })
        .expect("the native session stays listed after disconnect");
    let resumed = rt
        .block_on(client.operator(OpenTerminal::Attach {
            session: session.id,
        }))
        .unwrap();
    let mut running = false;
    let mut session = false;
    loop {
        match rt.block_on(resumed.next()) {
            Some(Event::Running { running: true }) => running = true,
            Some(Event::Session { .. }) => session = true,
            Some(Event::Viewport(_)) if running && session => break,
            Some(Event::Error { error }) => panic!("could not reattach native terminal: {error}"),
            Some(_) => {}
            None => panic!("the operator socket ended before reattaching"),
        }
    }
    resumed.close().unwrap();
    loop {
        match rt.block_on(resumed.next()) {
            Some(Event::Exit { .. }) => break,
            Some(Event::Error { error }) => panic!("the terminal failed to close: {error}"),
            Some(_) => {}
            None => panic!("the operator socket ended before the PTY was reaped"),
        }
    }
    // The host's TerminalText releases the stock process: this same stream
    // loses the thread's send capability, then regains it only after the
    // returned lease has resumed the thread and reloaded its history.
    let mut released = false;
    loop {
        let frame = serde_json::to_value(read(&mut stream)).unwrap();
        assert_ne!(frame["type"], "error", "{}", frame["message"]);
        same_scope(&frame, "the host kept the exact scope across the handoff");
        for change in frame["changes"].as_array().into_iter().flatten() {
            collect_stream_text(change, &thread, &mut texts);
        }
        if !released {
            released = session_rows(&frame, &wire_scope).into_iter().any(|row| {
                row["id"].as_str() == Some(thread.as_str())
                    && !row["capabilities"].as_array().is_some_and(|caps| {
                        caps.iter()
                            .any(|cap| matches!(cap.as_str(), Some("send" | "steer")))
                    })
            });
        } else if sendable(&frame) && has_text(&frame, &texts, "Copperstream Sunbeam") {
            break;
        }
    }
    witness("exit");
    send(
        &mut stream,
        json!({"type":"act","id":"terminal-followup","scope":wire_scope,"approval":null,
               "action":{"send_text":[thread,"Back from native terminal"]}}),
    );
    loop {
        let frame = serde_json::to_value(read(&mut stream)).unwrap();
        assert_ne!(frame["type"], "error", "{}", frame["message"]);
        if frame["scope"]
            .as_object()
            .is_some_and(|scope| !scope.is_empty())
        {
            assert_eq!(
                frame["scope"], wire_scope,
                "the follow-up turn stayed on the exact scope"
            );
        }
        if frame["type"] == "opened"
            && let Some(id) = frame["thread"].as_str()
        {
            assert_eq!(id, thread, "the follow-up turn stayed on the same thread");
        }
        for change in frame["changes"].as_array().into_iter().flatten() {
            collect_stream_text(change, &thread, &mut texts);
        }
        let text = texts.values().map(String::as_str).collect::<String>();
        if text.contains("Back from native terminal")
            && text.contains("Fixture completed.")
            && frame["changes"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|change| {
                    change["kind"] == "notification"
                        && change["event"] == "finished"
                        && change["thread"].as_str() == Some(thread.as_str())
                })
        {
            break;
        }
    }
    witness("followup");
    rt.block_on(client.revoke_self()).unwrap();
    assert!(rt.block_on(client.session()).is_err());
    credential.discard_key().unwrap();
}

fn scope_state<'a>(frame: &'a Value, scope: &Value) -> Option<&'a Value> {
    frame["scopes"]
        .as_array()?
        .iter()
        .find(|state| state["scope"] == *scope)
}

fn session_rows<'a>(frame: &'a Value, scope: &Value) -> Vec<&'a Value> {
    let mut rows: Vec<&Value> = scope_state(frame, scope)
        .and_then(|state| state["sessions"].as_array())
        .into_iter()
        .flatten()
        .collect();
    for change in frame["changes"].as_array().into_iter().flatten() {
        match change["kind"].as_str() {
            Some("session") => rows.push(&change["session"]),
            Some("sessions") => {
                rows.extend(change["sessions"].as_array().into_iter().flatten());
            }
            _ => {}
        }
    }
    rows
}

fn session_access(frame: &Value, scope: &Value, thread: &str) -> Option<String> {
    session_rows(frame, scope)
        .into_iter()
        .find(|session| session["id"].as_str() == Some(thread))
        .and_then(|session| session["detail"]["access"].as_str())
        .map(str::to_owned)
}

fn session_outcome(frame: &Value, scope: &Value, thread: &str) -> Option<String> {
    session_rows(frame, scope)
        .into_iter()
        .find(|session| session["id"].as_str() == Some(thread))
        .and_then(|session| session["detail"]["last_result"]["outcome"].as_str())
        .map(str::to_owned)
}

fn collect_stream_text(
    change: &Value,
    thread: &str,
    texts: &mut BTreeMap<(String, String), String>,
) {
    if change["thread"].as_str() != Some(thread) {
        return;
    }
    // An item's text as the host holds it: on the wire a user, tool or thinking item
    // leaves out the text its detail holds.
    let insert = |items: &mut BTreeMap<(String, String), String>, item: &Value| {
        let mut item: ox_desk_core::host_protocol::TimelineItem =
            serde_json::from_value(item.clone()).expect("the host sent a timeline item");
        item.restore();
        items.insert((item.turn, item.id), item.text);
    };
    match change["kind"].as_str() {
        Some("transcript") => {
            texts.clear();
            for item in change["timeline"]["items"].as_array().into_iter().flatten() {
                insert(texts, item);
            }
        }
        Some("items" | "revised") => {
            for item in change["items"].as_array().into_iter().flatten() {
                insert(texts, item);
            }
        }
        Some("append") => {
            if let (Some(turn), Some(id), Some(text)) = (
                change["turn"].as_str(),
                change["id"].as_str(),
                change["text"].as_str(),
            ) {
                texts
                    .entry((turn.to_owned(), id.to_owned()))
                    .or_default()
                    .push_str(text);
            }
        }
        _ => {}
    }
}

/// Read the stock Claude tool prompt's own decisions and choose Allow once.
fn stock_allow(ask: &Value) -> (Value, String, usize) {
    assert_eq!(
        ask["title"], "Allow Claude tool call",
        "the pending approval must be the stock Claude tool prompt"
    );
    let choice = ask["choices"]
        .as_array()
        .expect("the stock prompt lists its decisions")
        .iter()
        .position(|choice| choice.as_str() == Some("Allow once"))
        .expect("the stock prompt offers Allow once");
    let token = ask["token"]
        .as_str()
        .filter(|token| !token.is_empty())
        .expect("the pending approval has its token")
        .to_owned();
    (ask["id"].clone(), token, choice)
}

fn stock_turn(
    connect: impl Fn() -> std::io::BufReader<UnixStream>,
    scope: Value,
    project: &std::path::Path,
    expected_policy_mode: Option<&str>,
    review: bool,
) {
    fn send(stream: &mut std::io::BufReader<UnixStream>, frame: Value) {
        writeln!(stream.get_mut(), "{frame}").unwrap()
    }
    fn next(stream: &mut std::io::BufReader<UnixStream>) -> Value {
        let frame = serde_json::to_value(read(stream)).unwrap();
        assert_ne!(frame["type"], "error", "{}", frame["message"]);
        frame
    }
    let subscribe = |stream: &mut std::io::BufReader<UnixStream>| {
        stream
            .get_ref()
            .set_read_timeout(Some(Duration::from_secs(75)))
            .unwrap();
        send(
            stream,
            json!({"type":"subscribe","scope":scope,"terminal":false,"after":null}),
        );
    };
    let mut stream = connect();
    subscribe(&mut stream);
    loop {
        let msg = next(&mut stream);
        let ready = |v: &Value| {
            v["capabilities"]
                .as_array()
                .is_some_and(|a| a.contains(&json!("start")))
        };
        if msg["scopes"]
            .as_array()
            .is_some_and(|a| a.iter().any(ready))
            || msg["changes"]
                .as_array()
                .is_some_and(|a| a.iter().any(ready))
        {
            break;
        }
    }
    if let Some(expected) = expected_policy_mode {
        if review {
            send(
                &mut stream,
                json!({"type":"act","id":"select-draft-mode","scope":scope,"approval":null,"action":{"set_next_access":expected}}),
            );
        }
        let submit = |key| json!({"type":"act","id":key,"scope":scope,"approval":null,"action":{"send_text":[null,"Say hello"]}});
        let wait_for_open_ask = |stream: &mut std::io::BufReader<UnixStream>, key: &str| loop {
            let msg = next(stream);
            assert!(
                !(msg["type"] == "ack" && msg["id"] == key),
                "a held message must stay in the requesting composer's draft"
            );
            if let Some(ask) = msg["changes"]
                .as_array()
                .into_iter()
                .flatten()
                .find_map(|c| c["asks"].get(0))
            {
                assert_eq!(ask["title"], "Open this session in YOLO?");
                break ask.clone();
            }
        };
        if review {
            send(&mut stream, submit("declined-start"));
            let ask = wait_for_open_ask(&mut stream, "declined-start");
            send(
                &mut stream,
                json!({"type":"act","id":"decline-start","scope":scope,"approval":ask["token"],"action":{"answer_ask":[ask["id"],2]}}),
            );
            for replay in [false, true] {
                if replay {
                    send(&mut stream, submit("declined-start"));
                }
                loop {
                    let msg = serde_json::to_value(read(&mut stream)).unwrap();
                    if msg["id"] == "declined-start" {
                        assert_eq!(msg["type"], "error");
                        break;
                    }
                }
            }
        }
        send(&mut stream, submit("mode-start"));
        if review {
            let ask = wait_for_open_ask(&mut stream, "mode-start");
            drop(stream);
            stream = connect();
            subscribe(&mut stream);
            loop {
                let frame = next(&mut stream);
                if frame["scopes"].as_array().into_iter().flatten().any(|s| {
                    s["scope"] == scope
                        && s["asks"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .any(|a| a["id"] == ask["id"] && a["token"] == ask["token"])
                }) {
                    break;
                }
            }
            send(
                &mut stream,
                json!({"type":"act","id":"approve-mode","scope":scope,"approval":ask["token"],"action":{"answer_ask":[ask["id"],0]}}),
            );
        }
        let mut thread = None;
        let mut finished = None;
        loop {
            let frame = next(&mut stream);
            for change in frame["changes"].as_array().into_iter().flatten() {
                for row in change
                    .get("session")
                    .into_iter()
                    .chain(change["sessions"].as_array().into_iter().flatten())
                {
                    if row["detail"]["access"] == expected {
                        thread = row["id"].as_str().map(str::to_owned);
                    }
                }
                if change["kind"] == "notification" && change["event"] == "finished" {
                    finished = change["thread"].as_str().map(str::to_owned);
                }
            }
            if thread.is_some() && (!review || finished == thread) {
                break;
            }
        }
        if !review {
            return;
        }
        let thread = thread.unwrap();
        send(
            &mut stream,
            json!({"type":"act","id":"end-reviewed","scope":scope,"action":{"end_session":thread}}),
        );
        loop {
            let frame = next(&mut stream);
            if frame["type"] == "ack" && frame["id"] == "end-reviewed" {
                break;
            }
        }
        send(
            &mut stream,
            json!({"type":"act","id":"resume-reviewed","scope":scope,"action":{"send_text":[thread,"Say hello again"]}}),
        );
        let mut lowered = false;
        let mut effective = None;
        loop {
            let frame = next(&mut stream);
            for change in frame["changes"].as_array().into_iter().flatten() {
                if !lowered
                    && let Some(ask) = change["asks"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .find(|a| a["thread"] == thread)
                {
                    assert_ne!(ask["token"], Value::Null);
                    send(
                        &mut stream,
                        json!({"type":"act","id":"lower-resume","scope":scope,"approval":ask["token"],"action":{"answer_ask":[ask["id"],1]}}),
                    );
                    lowered = true;
                }
                for row in change
                    .get("session")
                    .into_iter()
                    .chain(change["sessions"].as_array().into_iter().flatten())
                {
                    if row["id"] == thread
                        && let Some(access) = row["detail"]["access"].as_str()
                    {
                        effective = Some(access.to_owned());
                    }
                }
                if change["kind"] == "notification"
                    && change["event"] == "finished"
                    && change["thread"] == thread
                {
                    // Some stock versions resume with a lower configured preset. If they
                    // restore YOLO, the new turn must wait for its own approval.
                    let mode = effective.expect("effective access on resume");
                    assert_ne!(mode, expected);
                    if expected == "bypass_permissions" {
                        assert!(lowered, "Claude should review its saved bypass mode");
                    }
                    if lowered {
                        assert_eq!(
                            mode,
                            if expected == "yolo" {
                                "auto_review"
                            } else {
                                "auto"
                            }
                        );
                    }
                    return;
                }
            }
        }
    }
    send(
        &mut stream,
        json!({"type":"act","id":"stock-start","scope":scope,"approval":null,"action":{"send_text":[null,"APPROVAL on the remote host"]}}),
    );
    let ask = loop {
        let msg = next(&mut stream);
        if let Some(ask) = msg["changes"]
            .as_array()
            .and_then(|a| a.iter().find_map(|c| c["asks"].get(0)))
        {
            break ask.clone();
        }
    };
    drop(stream);
    let mut stream = connect();
    subscribe(&mut stream);
    let pending = loop {
        let frame = next(&mut stream);
        if let Some(scopes) = frame["scopes"].as_array() {
            break scopes
                .iter()
                .find(|s| s["scope"] == scope)
                .and_then(|s| s["asks"].as_array())
                .is_some_and(|asks| {
                    asks.iter()
                        .any(|a| a["id"] == ask["id"] && a["token"] == ask["token"])
                });
        }
    };
    assert!(pending, "the same approval must survive reconnect");
    send(
        &mut stream,
        json!({"type":"act","id":"stock-accept","scope":scope,"approval":ask["token"],"action":{"answer_ask":[ask["id"],0]}}),
    );
    loop {
        let msg = next(&mut stream);
        if msg["changes"].as_array().is_some_and(|a| {
            a.iter().any(|c| {
                c["kind"] == "notification"
                    && c["event"] == "finished"
                    && c["thread"] == ask["thread"]
            })
        }) {
            break;
        }
    }
    assert_eq!(
        fs::read_to_string(project.join("approved.txt"))
            .unwrap()
            .trim(),
        "accepted"
    );
}
