//! Opt-in end-to-end test driven by app/tests/opencode_host_runtime.py.
use ox_host::opencode::{
    Decision, Error, Event, Events, Owner, Profile,
    runtime::{Phase, RouteRuntime, Snapshot},
};
use std::{
    env, fs,
    path::PathBuf,
    thread,
    time::{Duration, Instant},
};
use uuid::Uuid;

fn wait_for(mut predicate: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(15);
    while !predicate() {
        assert!(
            Instant::now() < deadline,
            "stock OpenCode fixture timed out"
        );
        thread::sleep(Duration::from_millis(25));
    }
}

fn event(stream: &mut Events, kind: &str) -> Event {
    loop {
        let event = stream.read_event().unwrap().expect("event stream ended");
        if event.name == kind {
            return event;
        }
    }
}

fn text(snapshot: &Snapshot, role: &str, expected: &str) -> usize {
    snapshot
        .transcript
        .items
        .iter()
        .filter(|item| item.role == role && item.text == expected)
        .count()
}

fn terminal(runtime: &mut RouteRuntime, owner: &Owner, id: Uuid) -> Snapshot {
    let mut result = None;
    wait_for(|| {
        let snapshot = runtime.read(owner, id).unwrap();
        if snapshot.session.status != "running" && snapshot.session.status != "needs_input" {
            result = Some(snapshot);
        }
        result.is_some()
    });
    result.unwrap()
}

#[test]
#[ignore = "requires a stock OpenCode binary and the loopback gateway fixture"]
fn reconciles_stock_sessions_approvals_and_restart() {
    let path = |name: &str| PathBuf::from(env::var_os(name).unwrap());
    let ox = path("OX_TEST_OPENCODE_GATEWAY");
    let project = path("OX_TEST_OPENCODE_PROJECT");
    let state = path("OX_TEST_OPENCODE_STATE");
    let owner = Owner::new("test-host".into(), &project, "fixture/local".into()).unwrap();
    let other_route =
        Owner::new("test-host".into(), &project, "fixture/wrong-route".into()).unwrap();
    let other_project = project.parent().unwrap().join("other");
    let wrong_project =
        Owner::new("test-host".into(), &other_project, "fixture/local".into()).unwrap();
    let search = env::var_os("PATH").unwrap();
    let start = || {
        RouteRuntime::start(
            &ox,
            Profile::prepare(&state, owner.clone()).unwrap(),
            &search,
            None,
        )
        .unwrap()
    };
    let first = Uuid::new_v4();
    let second = Uuid::new_v4();
    let mut runtime = start();
    assert!(
        RouteRuntime::start(
            &ox,
            Profile::prepare(&state, owner.clone()).unwrap(),
            &search,
            None
        )
        .is_err()
    );
    for (id, title) in [(first, "first"), (second, "second")] {
        runtime.create(&owner, id, title, None).unwrap();
        runtime.create(&owner, id, title, None).unwrap();
    }
    assert_eq!(runtime.sessions(&owner).unwrap().len(), 2);
    assert!(matches!(
        runtime.read(&other_route, first),
        Err(Error::OwnerMismatch)
    ));
    assert!(matches!(
        runtime.read(&wrong_project, first),
        Err(Error::OwnerMismatch)
    ));
    assert!(matches!(
        runtime.read(&owner, Uuid::new_v4()),
        Err(Error::UnknownSession)
    ));

    let mut stream = runtime.events(&owner, first).unwrap();
    event(&mut stream, "server.connected");
    assert_eq!(
        runtime
            .send(&owner, first, 1, "reconnect", None)
            .unwrap()
            .phase,
        Phase::Pending
    );
    assert!(matches!(
        runtime.send(&owner, first, 1, "replacement", None),
        Err(Error::ConflictingSend)
    ));
    assert!(matches!(
        runtime.send(&owner, first, 2, "overlap", None),
        Err(Error::TurnInProgress)
    ));
    event(&mut stream, "message.part.delta");
    drop(stream);
    fs::write(project.join("allow-stream"), b"").unwrap();
    let final_turn = terminal(&mut runtime, &owner, first);
    assert_eq!(final_turn.receipt.unwrap().phase, Phase::Completed);
    assert_eq!(text(&final_turn, "assistant", "first restored"), 1);
    assert_eq!(text(&final_turn, "user", "reconnect"), 1);
    let newest = runtime.history(&owner, first, 1, None).unwrap();
    assert_eq!(newest.transcript.items, final_turn.transcript.items[1..]);
    let previous = runtime
        .history(&owner, first, 1, newest.before.as_deref())
        .unwrap();
    assert_eq!(previous.transcript.items, final_turn.transcript.items[..1]);
    assert!(previous.before.is_none());
    assert_eq!(
        runtime
            .send(&owner, first, 1, "reconnect", None)
            .unwrap()
            .phase,
        Phase::Completed
    );

    // The project's ordinary Bash rule asks. A command-specific override allows.
    for (sequence, prompt, decision) in [
        (2, "allow", Decision::AllowOnce),
        (3, "deny", Decision::Reject),
    ] {
        let mut stream = runtime.events(&owner, first).unwrap();
        event(&mut stream, "server.connected");
        runtime.send(&owner, first, sequence, prompt, None).unwrap();
        event(&mut stream, "permission.asked");
        drop(stream);
        let snapshot = runtime.read(&owner, first).unwrap();
        assert_eq!(snapshot.session.status, "needs_input");
        assert_eq!(snapshot.asks.len(), 1);
        let ask = &snapshot.asks[0];
        let target = project.join(format!("{prompt}.txt"));
        assert!(!target.exists());
        assert_eq!(
            ask.command.as_ref().unwrap().command,
            format!("printf OK >> {prompt}.txt")
        );
        assert_eq!(
            runtime.read(&owner, first).unwrap().asks[0].token,
            ask.token
        );
        assert!(matches!(
            runtime.answer(&owner, second, &ask.id, &ask.token, decision),
            Err(Error::UnknownPermission)
        ));
        assert!(matches!(
            runtime.answer(&owner, first, &ask.id, "forged", decision),
            Err(Error::UnknownPermission)
        ));
        assert!(matches!(
            runtime.answer(&wrong_project, first, &ask.id, &ask.token, decision),
            Err(Error::OwnerMismatch)
        ));
        runtime
            .answer(&owner, first, &ask.id, &ask.token, decision)
            .unwrap();
        assert!(matches!(
            runtime.answer(&owner, first, &ask.id, &ask.token, decision),
            Err(Error::UnknownPermission)
        ));
        assert!(terminal(&mut runtime, &owner, first).asks.is_empty());
        if prompt == "allow" {
            assert_eq!(fs::read(&target).unwrap(), b"OK");
        } else {
            assert!(!target.exists());
        }
    }

    let mut stream = runtime.events(&owner, first).unwrap();
    event(&mut stream, "server.connected");
    runtime
        .send(&owner, first, 4, "cancel approval", None)
        .unwrap();
    event(&mut stream, "permission.asked");
    drop(stream);
    let ask = runtime.read(&owner, first).unwrap().asks.remove(0);
    assert_eq!(
        runtime.stop(&owner, first, 4).unwrap().phase,
        Phase::Stopped
    );
    assert!(runtime.read(&owner, first).unwrap().asks.is_empty());
    assert!(matches!(
        runtime.answer(&owner, first, &ask.id, &ask.token, Decision::AllowOnce),
        Err(Error::UnknownPermission)
    ));
    assert!(!project.join("cancel.txt").exists());
    runtime
        .send(&owner, first, 5, "cancel approval", None)
        .unwrap();
    assert_eq!(
        runtime.stop(&owner, first, 5).unwrap().phase,
        Phase::Stopped
    );
    assert!(!project.join("cancel.txt").exists());

    let mut stream = runtime.events(&owner, second).unwrap();
    event(&mut stream, "server.connected");
    runtime
        .send(&owner, second, 1, "cancel approval", None)
        .unwrap();
    event(&mut stream, "permission.asked");
    drop(stream);
    let pre_restart = runtime.read(&owner, second).unwrap().asks.remove(0);
    drop(runtime);

    let mut restarted = start();
    assert_eq!(restarted.sessions(&owner).unwrap().len(), 2);
    let ready = restarted.read(&owner, first).unwrap();
    assert_eq!(ready.session.id, first.to_string());
    assert_eq!(ready.receipt.unwrap().phase, Phase::Stopped);
    assert_eq!(text(&ready, "assistant", "first restored"), 1);
    let resumed = restarted.read(&owner, second).unwrap();
    assert_eq!(resumed.receipt.unwrap().phase, Phase::Stopped);
    assert!(resumed.asks.is_empty());
    assert!(matches!(
        restarted.answer(
            &owner,
            second,
            &pre_restart.id,
            &pre_restart.token,
            Decision::AllowOnce
        ),
        Err(Error::UnknownPermission)
    ));
    assert!(!project.join("cancel.txt").exists());
    assert!(matches!(
        restarted.stop(&owner, first, 4),
        Err(Error::ConflictingSend)
    ));
    assert_eq!(
        restarted
            .send(&owner, first, 5, "cancel approval", None)
            .unwrap()
            .phase,
        Phase::Stopped
    );
    restarted.send(&owner, first, 6, "next", None).unwrap();
    let ready = terminal(&mut restarted, &owner, first);
    assert_eq!(text(&ready, "assistant", "fresh"), 1, "{ready:#?}");
    assert_eq!(text(&ready, "assistant", "first restored"), 1);
    assert_eq!(ready.receipt.unwrap().phase, Phase::Completed);
    assert!(!project.join("cancel.txt").exists());

    let mut stream = restarted.events(&owner, first).unwrap();
    event(&mut stream, "server.connected");
    restarted.send(&owner, first, 7, "read tool", None).unwrap();
    event(&mut stream, "permission.asked");
    drop(stream);
    let ask = restarted.read(&owner, first).unwrap().asks.remove(0);
    assert_eq!(ask.title, "Allow read?");
    assert!(ask.detail.contains("test-read.txt"));
    restarted
        .answer(&owner, first, &ask.id, &ask.token, Decision::AllowOnce)
        .unwrap();
    let read = terminal(&mut restarted, &owner, first);
    assert_eq!(read.receipt.unwrap().phase, Phase::Completed);
    assert!(
        read.transcript.items.iter().any(|item| {
            item.role == "tool" && item.text.contains("The fixture read this file.")
        })
    );
    restarted
        .send(&owner, first, 8, "provider error", None)
        .unwrap();
    let failed = terminal(&mut restarted, &owner, first);
    assert_eq!(failed.receipt.unwrap().phase, Phase::Failed);
    assert_eq!(failed.session.status, "failed");

    restarted.send(&owner, first, 9, "automatic", None).unwrap();
    let allowed = terminal(&mut restarted, &owner, first);
    assert_eq!(allowed.receipt.unwrap().phase, Phase::Completed);
    assert!(allowed.asks.is_empty());
    assert_eq!(fs::read(project.join("automatic.txt")).unwrap(), b"OK");

    let question = Uuid::new_v4();
    restarted
        .create(&owner, question, "Question", None)
        .unwrap();
    let mut stream = restarted.events(&owner, question).unwrap();
    event(&mut stream, "server.connected");
    restarted
        .send(&owner, question, 1, "native question", None)
        .unwrap();
    event(&mut stream, "question.asked");
    let ask = restarted.read(&owner, question).unwrap().asks.remove(0);
    assert_eq!(ask.questions.len(), 2);
    assert!(ask.questions[0].multi_select);
    assert_eq!(
        ask.questions[0].options.as_ref().unwrap()[0].label,
        "Red, Blue"
    );
    let answers = vec![
        vec!["Red, Blue".to_owned(), "Custom, too".to_owned()],
        vec![],
    ];
    assert!(matches!(
        restarted.answer_question(&owner, first, &ask.id, &ask.token, Some(&answers)),
        Err(Error::UnknownPermission)
    ));
    assert!(matches!(
        restarted.answer_question(&owner, question, &ask.id, &ask.token, Some(&answers[..1])),
        Err(Error::InvalidInput(_))
    ));
    restarted
        .answer_question(&owner, question, &ask.id, &ask.token, Some(&answers))
        .unwrap();
    let reply = event(&mut stream, "question.replied");
    // OpenCode 1 echoes every answer in order. OpenCode 2 asks through a form
    // and echoes the answered fields by key, without the skipped question.
    if reply.properties["answers"].is_null() {
        assert_eq!(
            reply.properties["answer"],
            serde_json::json!({ "q0": answers[0] })
        );
    } else {
        assert_eq!(reply.properties["answers"], serde_json::json!(answers));
    }
    assert_eq!(
        terminal(&mut restarted, &owner, question)
            .receipt
            .unwrap()
            .phase,
        Phase::Completed
    );
    restarted
        .send(&owner, question, 2, "native question", None)
        .unwrap();
    event(&mut stream, "question.asked");
    let ask = restarted.read(&owner, question).unwrap().asks.remove(0);
    restarted
        .answer_question(&owner, question, &ask.id, &ask.token, None)
        .unwrap();
    event(&mut stream, "question.rejected");
    assert_eq!(
        terminal(&mut restarted, &owner, question)
            .receipt
            .unwrap()
            .phase,
        Phase::Stopped
    );

    let other = Uuid::new_v4();
    let parent = Uuid::new_v4();
    restarted.create(&owner, other, "Other", None).unwrap();
    restarted.create(&owner, parent, "Task", None).unwrap();
    let mut stream = restarted.events(&owner, other).unwrap();
    restarted.send(&owner, other, 1, "deny", None).unwrap();
    event(&mut stream, "permission.asked");
    let other_ask = restarted.read(&owner, other).unwrap().asks.remove(0);
    let mut stream = restarted.route_events(&owner).unwrap();
    event(&mut stream, "server.connected");
    restarted
        .send(&owner, parent, 1, "native task", None)
        .unwrap();
    let native_child_ask = event(&mut stream, "permission.asked");
    let mut child_ask = None;
    wait_for(|| {
        child_ask = restarted
            .read(&owner, parent)
            .unwrap()
            .asks
            .into_iter()
            .next();
        child_ask.is_some()
    });
    let child_ask = child_ask.unwrap();
    assert_eq!(
        child_ask.command.as_ref().unwrap().command,
        "printf OK >> child.txt"
    );
    assert!(matches!(
        restarted.answer(
            &owner,
            parent,
            &other_ask.id,
            &other_ask.token,
            Decision::AllowOnce
        ),
        Err(Error::UnknownPermission)
    ));
    assert!(matches!(
        restarted.answer(
            &owner,
            other,
            &child_ask.id,
            &child_ask.token,
            Decision::AllowOnce
        ),
        Err(Error::UnknownPermission)
    ));
    assert_eq!(
        restarted.stop(&owner, parent, 1).unwrap().phase,
        Phase::Stopped
    );
    // OpenCode 1 leaves the child's approval behind and the controller rejects
    // it. OpenCode 2 discards it when the child is interrupted and reports
    // only that the child's run ended.
    let child_ended = loop {
        let event = stream.read_event().unwrap().expect("event stream ended");
        if matches!(event.name.as_str(), "permission.replied" | "session.idle")
            && event.properties["sessionID"] == native_child_ask.properties["sessionID"]
        {
            break event;
        }
    };
    if child_ended.name == "permission.replied" {
        assert_eq!(
            child_ended.properties["requestID"],
            native_child_ask.properties["id"]
        );
        assert_eq!(child_ended.properties["reply"], "reject");
    }
    assert!(restarted.read(&owner, parent).unwrap().asks.is_empty());
    assert!(!project.join("child.txt").exists());
    assert!(matches!(
        restarted.answer(
            &owner,
            parent,
            &child_ask.id,
            &child_ask.token,
            Decision::AllowOnce
        ),
        Err(Error::UnknownPermission)
    ));
    assert_eq!(
        restarted.read(&owner, other).unwrap().asks[0].token,
        other_ask.token
    );
    restarted
        .answer(
            &owner,
            other,
            &other_ask.id,
            &other_ask.token,
            Decision::Reject,
        )
        .unwrap();

    let parent = Uuid::new_v4();
    restarted
        .create(&owner, parent, "Allow task", None)
        .unwrap();
    restarted
        .send(&owner, parent, 1, "native task", None)
        .unwrap();
    let mut child_ask = None;
    wait_for(|| {
        child_ask = restarted
            .read(&owner, parent)
            .unwrap()
            .asks
            .into_iter()
            .next();
        child_ask.is_some()
    });
    let child_ask = child_ask.unwrap();
    restarted
        .answer(
            &owner,
            parent,
            &child_ask.id,
            &child_ask.token,
            Decision::AllowOnce,
        )
        .unwrap();
    assert_eq!(
        terminal(&mut restarted, &owner, parent)
            .receipt
            .unwrap()
            .phase,
        Phase::Completed
    );
    assert_eq!(fs::read(project.join("child.txt")).unwrap(), b"OK");
}
