use super::*;
use crate::{
    admin::{Grants, WORKER_HOST, host_invitation},
    state::{Enrollment, Purpose},
};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD as B64};
use p256::{
    ecdsa::{Signature, SigningKey, signature::Signer},
    elliptic_curve::rand_core::OsRng,
};

const HOST_ID: &str = "b302b350-a07d-435d-bb7b-b675156681db";
const SOURCE: &str = "74b2c731-b9f0-4b05-8672-3c42062b190a";

fn strip(chunks: &[&[u8]]) -> String {
    let mut output = Output::default();
    for chunk in chunks {
        output.push_bytes(chunk);
    }
    output.take(true).0
}

#[test]
fn output_drops_terminal_sequences_even_when_split_across_reads() {
    assert_eq!(
        strip(&[b"\x1b[1;32mgreen\x1b[0m plain\r\n"]),
        "green plain\n"
    );
    // A title (OSC) ended by BEL and by ESC \, and a sequence split in two.
    assert_eq!(
        strip(&[b"\x1b]0;title\x07a\x1b]2;t\x1b\\b\x1b[3", b"8;5;1mc"]),
        "abc"
    );
    // A lone carriage return redraws the line; it reads as a new line.
    assert_eq!(strip(&[b"10%\r50%\r100%\n"]), "10%\n50%\n100%\n");
    // Other control characters go, tabs stay.
    assert_eq!(strip(&[b"a\x07\tb\x08c"]), "a\tbc");
}

#[test]
fn output_keeps_the_newest_megabyte_and_reads_in_whole_characters() {
    let mut output = Output::default();
    output.push_bytes(&vec![b'x'; OUTPUT_BUFFER_BYTES + 10]);
    let (text, dropped, more) = output.take(false);
    assert_eq!(dropped, 10);
    assert_eq!(text.len(), MAX_READ_BYTES);
    assert!(more);
    // A read that would end inside a character ends before it.
    let mut output = Output::default();
    let mut bytes = vec![b'a'; MAX_READ_BYTES - 1];
    bytes.extend("é".as_bytes());
    output.push_bytes(&bytes);
    let (text, _, more) = output.take(false);
    assert_eq!(text.len(), MAX_READ_BYTES - 1);
    assert!(more);
    assert_eq!(output.take(false).0, "é");
}

#[test]
fn a_character_split_across_chunks_waits_for_its_last_byte() {
    let mut output = Output::default();
    output.push_bytes(b"a\xc3");
    // The first byte of "é" stays until the second arrives.
    assert_eq!(output.take(false), ("a".into(), 0, false));
    output.push_bytes(b"\xa9");
    assert_eq!(output.take(false), ("é".into(), 0, false));
    // Four-byte characters, one byte at a time.
    for byte in "🙂".bytes().take(3) {
        output.push_bytes(&[byte]);
        assert_eq!(output.take(false).0, "");
    }
    output.push_bytes(&["🙂".as_bytes()[3]]);
    assert_eq!(output.take(false).0, "🙂");
    // Once the shell has ended nothing more comes, so the rest is returned.
    output.push_bytes(b"z\xe2\x82");
    assert_eq!(output.take(true).0, "z\u{fffd}");
}

#[test]
fn the_idle_timeout_can_be_changed_or_turned_off() {
    assert_eq!(idle_timeout_from(None), Some(IDLE_TIMEOUT));
    assert_eq!(idle_timeout_from(Some("")), Some(IDLE_TIMEOUT));
    assert_eq!(idle_timeout_from(Some("0")), None);
    assert_eq!(
        idle_timeout_from(Some(" 240 ")),
        Some(Duration::from_secs(240 * 60))
    );
    assert_eq!(idle_timeout_from(Some("soon")), Some(IDLE_TIMEOUT));
}

#[test]
fn the_shell_caps_can_be_raised_or_removed() {
    assert_eq!(cap_from(None, SHELLS_PER_LINK), Some(SHELLS_PER_LINK));
    assert_eq!(cap_from(Some(" "), SHELLS_PER_HOST), Some(SHELLS_PER_HOST));
    assert_eq!(cap_from(Some("0"), SHELLS_PER_LINK), None);
    assert_eq!(cap_from(Some(" 12 "), SHELLS_PER_LINK), Some(12));
    assert_eq!(cap_from(Some("-1"), SHELLS_PER_LINK), Some(SHELLS_PER_LINK));
    assert_eq!(
        cap_from(Some("many"), SHELLS_PER_HOST),
        Some(SHELLS_PER_HOST)
    );
}

#[test]
fn a_raised_cap_lets_more_shells_open_and_no_cap_never_refuses() {
    let default = Caps {
        per_link: Some(SHELLS_PER_LINK),
        per_host: Some(SHELLS_PER_HOST),
    };
    let full = default.refuse(SHELLS_PER_LINK, SHELLS_PER_LINK).unwrap();
    assert!(full.contains(SHELLS_PER_LINK_ENV), "{full}");
    let raised = Caps {
        per_link: cap_from(Some("8"), SHELLS_PER_LINK),
        per_host: cap_from(Some("32"), SHELLS_PER_HOST),
    };
    assert_eq!(raised.refuse(SHELLS_PER_LINK, SHELLS_PER_HOST), None);
    assert!(raised.refuse(8, 8).is_some());
    let host_full = raised.refuse(1, 32).unwrap();
    assert!(host_full.contains(SHELLS_PER_HOST_ENV), "{host_full}");
    let open = Caps {
        per_link: cap_from(Some("0"), SHELLS_PER_LINK),
        per_host: cap_from(Some("0"), SHELLS_PER_HOST),
    };
    assert_eq!(open.refuse(10_000, 10_000), None);
}

struct Host {
    _dir: tempfile::TempDir,
    app: App,
}

fn host() -> Host {
    let dir = tempfile::tempdir().unwrap();
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::write(dir.path().join("host-id"), HOST_ID).unwrap();
    let mut state = State::load(dir.path()).unwrap();
    state
        .set_iroh(Some(format!("iroh://{}", "a".repeat(64))))
        .unwrap();
    let app = App {
        state: Arc::new(Mutex::new(state)),
        host: Arc::new(dir.path().join("unused.sock")),
        inventory: Default::default(),
        slots: Arc::new(tokio::sync::Semaphore::new(4)),
        jobs: None,
        moves: None,
        discovered: Default::default(),
        push_relay: None,
        terminals: Default::default(),
        shells: Default::default(),
    };
    Host { _dir: dir, app }
}

struct Link {
    id: String,
    key: SigningKey,
    headers: HeaderMap,
}

/// Link the source host to this one by an invitation granting `grants`.
fn link(host: &Host, grants: Grants) -> Link {
    let key = SigningKey::random(&mut OsRng);
    let public = B64.encode(key.verifying_key().to_encoded_point(false).as_bytes());
    let mut state = host.app.state.lock().unwrap();
    let pairing = state.invite(grants).unwrap();
    let code = pairing.url.split_once("#pair=").unwrap().1.to_owned();
    let signature: Signature = key.sign(format!("{code}.host.{SOURCE}").as_bytes());
    let token = state
        .pair(
            &code,
            &public,
            &B64.encode(signature.to_bytes()),
            "Home server",
            Enrollment {
                class: crate::admin::DeviceClass::Host,
                source: Some(SOURCE),
                client: Default::default(),
            },
        )
        .unwrap();
    let id = state.identity(&token).unwrap();
    let mut headers = HeaderMap::new();
    headers.insert(
        "cookie",
        format!("__Host-ox-device={token}").parse().unwrap(),
    );
    Link { id, key, headers }
}

async fn ask(host: &Host, link: &Link, call: Call) -> Result<Value, (StatusCode, String)> {
    let request = serde_json::to_string(&call).unwrap();
    let nonce = host
        .app
        .state
        .lock()
        .unwrap()
        .challenge(&link.id, Purpose::Worker, None)
        .unwrap();
    let digest = B64.encode(ring::digest::digest(
        &ring::digest::SHA256,
        request.as_bytes(),
    ));
    let signature: Signature = link.key.sign(format!("{nonce}.{digest}").as_bytes());
    let envelope = Envelope {
        proof: Proof {
            nonce,
            signature: B64.encode(signature.to_bytes()),
        },
        request,
    };
    handle(
        Extract(host.app.clone()),
        link.headers.clone(),
        Json(envelope),
    )
    .await
    .map(|Json(v)| v)
    .map_err(|(status, Json(body))| {
        (
            status,
            body["error"].as_str().unwrap_or_default().to_owned(),
        )
    })
}

/// Send a line and read until `expected` shows up or ten seconds pass.
async fn run(host: &Host, link: &Link, shell: &str, line: &str, expected: &str) -> String {
    let mut seen = ask(
        host,
        link,
        Call::Send {
            shell: shell.into(),
            input: format!("{line}\n"),
            wait_ms: Some(2_000),
        },
    )
    .await
    .unwrap()["output"]
        .as_str()
        .unwrap()
        .to_owned();
    let until = Instant::now() + Duration::from_secs(10);
    while !seen.contains(expected) && Instant::now() < until {
        let read = ask(
            host,
            link,
            Call::Read {
                shell: shell.into(),
                wait_ms: Some(1_000),
                screen: false,
            },
        )
        .await
        .unwrap();
        seen.push_str(read["output"].as_str().unwrap());
    }
    seen
}

fn log(host: &Host) -> String {
    let dir = host.app.state.lock().unwrap().dir().to_owned();
    std::fs::read_to_string(dir.join(LOG)).unwrap_or_default()
}

#[tokio::test]
async fn a_read_returns_output_that_was_already_waiting() {
    let host = host();
    let link = link(&host, host_invitation(false, true).unwrap());
    let opened = ask(&host, &link, Call::Open { cwd: None }).await.unwrap();
    let shell = opened["shell"].as_str().unwrap().to_owned();
    run(&host, &link, &shell, "echo ready", "ready").await;
    // Output arrives and the shell goes quiet before anyone reads.
    let held = host.app.shells.0.lock().unwrap()[&shell].clone();
    held.output.lock().unwrap().push_bytes(b"already here\n");
    tokio::time::sleep(QUIET * 2).await;
    let began = Instant::now();
    let reply = ask(
        &host,
        &link,
        Call::Read {
            shell: shell.clone(),
            wait_ms: Some(MAX_WAIT_MS),
            screen: false,
        },
    )
    .await
    .unwrap();
    assert!(reply["output"].as_str().unwrap().contains("already here"));
    assert!(
        began.elapsed() < Duration::from_secs(5),
        "{:?}",
        began.elapsed()
    );
}

#[tokio::test]
async fn withdrawing_the_grant_ends_a_shell_a_call_is_still_waiting_on() {
    let host = host();
    let link = link(&host, host_invitation(false, true).unwrap());
    let opened = ask(&host, &link, Call::Open { cwd: None }).await.unwrap();
    let shell = opened["shell"].as_str().unwrap().to_owned();
    run(&host, &link, &shell, "echo ready", "ready").await;
    let held = host.app.shells.0.lock().unwrap()[&shell].clone();
    let began = Instant::now();
    // A read that would wait its full 20 seconds holds the shell meanwhile.
    let waiting = ask(
        &host,
        &link,
        Call::Read {
            shell: shell.clone(),
            wait_ms: Some(MAX_WAIT_MS),
            screen: false,
        },
    );
    let withdraw = async {
        tokio::time::sleep(Duration::from_millis(300)).await;
        let state = &host.app.state;
        let grant = state
            .lock()
            .unwrap()
            .worker_grant(&link.id)
            .unwrap()
            .clone();
        state
            .lock()
            .unwrap()
            .command_access(&link.id, &grant, false)
            .unwrap();
        host.app.shells.end_denied(state);
        // The terminal is given up at once, not when the read lets go.
        assert!(held.pty.lock().unwrap().is_none());
    };
    let (reply, ()) = tokio::join!(waiting, withdraw);
    assert_eq!(reply.unwrap()["running"], false);
    assert!(
        began.elapsed() < Duration::from_secs(10),
        "{:?}",
        began.elapsed()
    );
}

#[tokio::test]
async fn a_commands_only_link_runs_a_shell_and_loses_it_when_the_grant_goes() {
    let host = host();
    let link = link(&host, host_invitation(false, true).unwrap());
    let grant = host
        .app
        .state
        .lock()
        .unwrap()
        .worker_grant(&link.id)
        .unwrap()
        .clone();
    // Commands never imply workers.
    assert!(grant.may_run_commands);
    assert!(!grant.may_launch && !grant.may_sync_memory && !grant.may_accept_moves);

    let opened = ask(&host, &link, Call::Open { cwd: None }).await.unwrap();
    let shell = opened["shell"].as_str().unwrap().to_owned();
    assert_eq!(opened["limits"]["shells_per_link"], SHELLS_PER_LINK);
    assert_eq!(opened["limits"]["shells_per_host"], SHELLS_PER_HOST);
    let output = run(&host, &link, &shell, "echo linked-$((40+2))", "linked-42").await;
    assert!(output.contains("linked-42"), "{output:?}");
    assert!(!output.contains('\x1b'), "{output:?}");
    // The receiving host keeps a record of what was run.
    let record = log(&host);
    assert!(record.contains(r#""event":"open""#), "{record}");
    assert!(record.contains("echo linked-$((40+2))"), "{record}");
    assert!(record.contains(SOURCE), "{record}");
    let listed = ask(&host, &link, Call::List).await.unwrap();
    assert_eq!(listed["shells"][0]["shell"], shell);

    // Turning the grant off ends the open shell and refuses every call.
    let state = &host.app.state;
    state
        .lock()
        .unwrap()
        .command_access(&link.id, &grant, false)
        .unwrap();
    host.app.shells.end_denied(state);
    assert_eq!(host.app.shells.len(), 0);
    assert!(log(&host).contains("grant withdrawn"));
    let refused = ask(
        &host,
        &link,
        Call::Read {
            shell: shell.clone(),
            wait_ms: None,
            screen: false,
        },
    )
    .await
    .unwrap_err();
    assert_eq!(refused.0, StatusCode::FORBIDDEN);

    // On again: a new shell; revoking the link ends it too.
    let off = state
        .lock()
        .unwrap()
        .worker_grant(&link.id)
        .unwrap()
        .clone();
    state
        .lock()
        .unwrap()
        .command_access(&link.id, &off, true)
        .unwrap();
    let again = ask(&host, &link, Call::Open { cwd: None }).await.unwrap();
    let again = again["shell"].as_str().unwrap().to_owned();
    let closed = ask(
        &host,
        &link,
        Call::Close {
            shell: again.clone(),
        },
    )
    .await
    .unwrap();
    assert_eq!(closed["closed"], true);
    ask(
        &host,
        &link,
        Call::Open {
            cwd: Some("/".into()),
        },
    )
    .await
    .unwrap();
    assert_eq!(host.app.shells.len(), 1);
    state.lock().unwrap().revoke(&link.id).unwrap();
    host.app.shells.end_denied(state);
    assert_eq!(host.app.shells.len(), 0);
}

#[tokio::test]
async fn a_worker_link_runs_no_commands_and_limits_hold() {
    let host = host();
    // Workers never imply commands.
    let workers = link(&host, WORKER_HOST);
    let refused = ask(&host, &workers, Call::Open { cwd: None })
        .await
        .unwrap_err();
    assert_eq!(refused.0, StatusCode::FORBIDDEN);
    assert!(log(&host).is_empty());

    let both = link(&host, host_invitation(true, true).unwrap());
    let relative = ask(
        &host,
        &both,
        Call::Open {
            cwd: Some("tmp".into()),
        },
    )
    .await
    .unwrap_err();
    assert_eq!(relative.0, StatusCode::BAD_REQUEST);
    for _ in 0..SHELLS_PER_LINK {
        ask(&host, &both, Call::Open { cwd: None }).await.unwrap();
    }
    let full = ask(&host, &both, Call::Open { cwd: None })
        .await
        .unwrap_err();
    assert_eq!(full.0, StatusCode::TOO_MANY_REQUESTS);
    let shell = ask(&host, &both, Call::List).await.unwrap()["shells"][0]["shell"]
        .as_str()
        .unwrap()
        .to_owned();
    let large = ask(
        &host,
        &both,
        Call::Send {
            shell,
            input: "x".repeat(MAX_INPUT_BYTES + 1),
            wait_ms: None,
        },
    )
    .await
    .unwrap_err();
    assert_eq!(large.0, StatusCode::PAYLOAD_TOO_LARGE);
    // Another link cannot reach these shells.
    let other = link(&host, host_invitation(false, true).unwrap());
    assert_eq!(
        ask(&host, &other, Call::List).await.unwrap()["shells"],
        json!([])
    );
}

#[test]
fn an_unknown_call_is_refused_and_calls_read_back() {
    for call in [
        Call::Open { cwd: None },
        Call::Send {
            shell: "s".into(),
            input: "ls\n".into(),
            wait_ms: Some(10),
        },
        Call::Read {
            shell: "s".into(),
            wait_ms: None,
            screen: true,
        },
        Call::Close { shell: "s".into() },
        Call::List,
    ] {
        let wire = serde_json::to_string(&call).unwrap();
        assert_eq!(serde_json::from_str::<Call>(&wire).unwrap(), call);
    }
    assert!(serde_json::from_str::<Call>(r#"{"action":"exec","command":"ls"}"#).is_err());
    assert!(serde_json::from_str::<Call>(r#"{"action":"open","user":"root"}"#).is_err());
}

#[test]
fn opens_at_the_same_time_cannot_pass_the_cap_together() {
    let registry = Registry::default();
    let caps = Caps {
        per_link: Some(2),
        per_host: Some(3),
    };
    // Two shells of one link are starting: a third has no place, before any
    // of them is in the registry.
    let first = registry.reserve("a", caps).unwrap();
    let second = registry.reserve("a", caps).unwrap();
    assert!(
        registry
            .reserve("a", caps)
            .unwrap_err()
            .contains("2 shells")
    );
    let other = registry.reserve("b", caps).unwrap();
    assert!(
        registry
            .reserve("c", caps)
            .unwrap_err()
            .contains("3 linked shells")
    );
    // A shell that failed to start gives its place back.
    drop(second);
    drop(other);
    let again = registry.reserve("a", caps).unwrap();
    drop((first, again));
    assert!(registry.1.lock().unwrap().is_empty());
}
