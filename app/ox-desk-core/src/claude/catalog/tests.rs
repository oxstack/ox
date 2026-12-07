#[cfg(test)]
use super::*;
use serde_json::json;
use std::os::unix::fs::symlink;

const ID: &str = "01234567-abcd-4567-abcd-0123456789ab";

#[test]
fn roots_are_read_only_and_duplicates_require_an_explicit_origin() {
    let tmp = tempfile::tempdir().unwrap();
    let project = tmp.path().canonicalize().unwrap().join("p.a_b");
    let other = project.with_file_name("p-a-b");
    fs::create_dir(&project).unwrap();
    fs::create_dir(&other).unwrap();
    let profiles = Profiles {
        subscription: tmp.path().join("native"),
        api: tmp.path().join("api"),
    };
    assert!(profiles.list(&project).unwrap().is_empty());
    assert!(!profiles.subscription.exists());
    let key = project
        .to_string_lossy()
        .replace(|c: char| !c.is_ascii_alphanumeric(), "-");
    for profile in [&profiles.subscription, &profiles.api] {
        let dir = profile.join("projects").join(&key);
        fs::create_dir_all(&dir).unwrap();
        let row = json!({"type":"user","cwd":project,"sessionId":ID,"message":{"role":"user","content":"First prompt"}});
        let path = dir.join(format!("{ID}.jsonl"));
        fs::write(&path,format!("{row}\n{{\"type\":\"ai-title\",\"sessionId\":\"{ID}\",\"aiTitle\":\"Stock-generated title\"}}\n{{\"type\":\"custom-title\",\"sessionId\":\"{ID}\",\"customTitle\":\"Named thread\"}}\n{{\"partial\":")).unwrap();
        symlink(path, dir.join("00000000-0000-4000-8000-000000000000.jsonl")).unwrap();
    }
    assert!(profiles.list(&other).unwrap().is_empty());
    let rows = profiles.list(&project).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].origin, Origin::Ambiguous);
    assert!(rows[0].history(|_| panic!()).is_err());
    let one = profiles
        .session(&project, ID, Origin::Subscription)
        .unwrap();
    assert_eq!(one.title, "Named thread");
    assert_eq!(one.native_title.as_deref(), Some("Named thread"));
    assert_eq!(one.preview, "First prompt");
    let mut frames = vec![];
    one.history(|v| {
        frames.push(v);
        Ok(())
    })
    .unwrap();
    assert_eq!(frames.len(), 1);
    assert_eq!(frames[0]["session_id"], ID);
    assert!(
        profiles
            .session(&project, "../escape", Origin::Api)
            .is_err()
    );
}

#[test]
fn concurrent_windows_cannot_rebind_a_session() {
    let root = tempfile::tempdir().unwrap();
    let bindings = Bindings::new(root.path().join("desktop/claude-routes.json"));
    let project = root.path();
    std::thread::scope(|scope| {
        let workers: Vec<_> = ["vendor/a", "vendor/b"]
            .into_iter()
            .map(|alias| {
                let bindings = bindings.clone();
                scope.spawn(move || bindings.bind(project, project, ID, alias))
            })
            .collect();
        let results: Vec<_> = workers.into_iter().map(|w| w.join().unwrap()).collect();
        assert_eq!(results.iter().filter(|r| r.is_ok()).count(), 1);
        assert_eq!(
            results.into_iter().find_map(Result::err).unwrap().kind(),
            io::ErrorKind::AlreadyExists
        );
    });
    let alias = bindings.alias(project, project, ID).unwrap().unwrap();
    bindings.bind(project, project, ID, &alias).unwrap();
    bindings
        .record(project, project, ID, &alias, Some("vendor/next"))
        .unwrap();
    assert!(
        bindings
            .record(project, project, ID, &alias, Some("another/next"))
            .is_err()
    );
    bindings.bind(project, project, ID, &alias).unwrap();
    assert_eq!(
        bindings
            .selected_model(project, project, ID, &alias)
            .unwrap()
            .as_deref(),
        Some("vendor/next")
    );
    assert_eq!(
        bindings.alias(project, project, ID).unwrap().as_ref(),
        Some(&alias)
    );
    let different = project.join("other");
    fs::create_dir(&different).unwrap();
    assert_eq!(bindings.alias(project, &different, ID).unwrap(), None);
}

#[test]
fn unicode_project_route_and_nested_history_match_the_stock_record() {
    use serde_json::json;
    let root = tempfile::tempdir().unwrap();
    let project = root.path().canonicalize().unwrap().join("with-😀");
    fs::create_dir(&project).unwrap();
    let profiles = Profiles {
        subscription: root.path().join("native"),
        api: root.path().join("relay"),
    };
    let prefix = project
        .parent()
        .unwrap()
        .to_string_lossy()
        .replace(|c: char| !c.is_ascii_alphanumeric(), "-");
    let directory = profiles
        .api
        .join("projects")
        .join(format!("{prefix}-with---"));
    let children = directory.join(ID).join("subagents");
    fs::create_dir_all(&children).unwrap();
    let user = json!({"type":"user","sessionId":ID,"cwd":project,"message":{"role":"user","content":"Ask a child"}});
    let assistant = json!({"type":"assistant","sessionId":ID,"cwd":project,"requestedModel":"acme/code","message":{"role":"assistant","model":"code","content":[{"type":"tool_use","name":"Agent","id":"call-child","input":{}}]}});
    let result = json!({"type":"user","sessionId":ID,"cwd":project,"toolUseResult":{"agentId":"a0","description":"Review"},"message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"call-child","content":"Launched."}]}});
    fs::write(
        directory.join(format!("{ID}.jsonl")),
        format!("{user}\n{assistant}\n{result}\n"),
    )
    .unwrap();
    let child = json!({"type":"assistant","agentId":"a0","isSidechain":true,"sessionId":ID,"cwd":project,"message":{"role":"assistant","content":[{"type":"text","text":"Child answer"}]}});
    fs::write(children.join("agent-a0.jsonl"), child.to_string()).unwrap();
    let session = profiles.session(&project, ID, Origin::Api).unwrap();
    assert_eq!(session.model.as_deref(), Some("acme/code"));
    let mut frames = vec![];
    session
        .history(|row| {
            frames.push(row);
            Ok(())
        })
        .unwrap();
    assert_eq!(frames[2]["tool_use_result"]["agentId"], "a0");
    assert_eq!(frames[3]["subtype"], "task_started");
    assert_eq!(frames[4]["parent_tool_use_id"], "call-child");
    assert_eq!(frames[4]["session_id"], ID);
}

#[test]
fn first_launch_binding_uses_the_same_identity_before_and_after_relay_creation() {
    let root = tempfile::tempdir().unwrap();
    let project = root.path().canonicalize().unwrap();
    let profile = project.join("not-created/claude");
    let bindings = Bindings::new(project.join("private/routes.json"));
    bindings.bind(&project, &profile, ID, "test/alias").unwrap();
    assert!(!profile.exists());
    fs::create_dir_all(&profile).unwrap();
    assert_eq!(
        bindings.alias(&project, &profile, ID).unwrap().as_deref(),
        Some("test/alias")
    );
}

#[test]
fn billing_evidence_is_from_the_origin_even_when_the_tui_switched_models() {
    let project = Path::new("/project");
    let mut header = Header {
        id: ID,
        cwd: None,
        first: None,
        title: None,
        ai_title: None,
        saw_assistant: false,
        model: None,
    };
    let sample = |model| json!({"type":"assistant","sessionId":ID,"cwd":project,"requestedModel":model,"message":{"model":"provider-code"}});
    header.observe(sample("alpha/code"));
    header.observe(sample("beta/code"));
    assert_eq!(header.model.as_deref(), Some("alpha/code"));
}

#[test]
fn global_catalog_keeps_both_origins_and_validates_each_unopened_project() {
    let root = tempfile::tempdir().unwrap();
    let profiles = Profiles {
        subscription: root.path().join("subscription"),
        api: root.path().join("api"),
    };
    let projects = [root.path().join("First"), root.path().join("Other")];
    for p in &projects {
        fs::create_dir(p).unwrap();
    }
    for p in &projects {
        for home in [&profiles.subscription, &profiles.api] {
            let dir = home.join("projects").join(project_key(p));
            fs::create_dir_all(&dir).unwrap();
            let row = json!({"type":"user","cwd":p,"sessionId":ID,"message":{"role":"user","content":"Original question"}});
            fs::write(dir.join(format!("{ID}.jsonl")), format!("{row}\n")).unwrap();
            fs::write(
                dir.join("66666666-aaaa-4444-bbbb-000000000000.jsonl"),
                b"{invalid",
            )
            .unwrap();
            let wrong = dir.join("77777777-aaaa-4444-bbbb-000000000000.jsonl");
            let other = json!({"type":"user","cwd":"/unrelated","sessionId":"77777777-aaaa-4444-bbbb-000000000000","message":{"role":"user","content":"wrong cwd"}});
            fs::write(wrong, format!("{other}\n")).unwrap();
        }
    }
    let found = profiles.all().unwrap();
    assert_eq!(found.len(), 4);
    for p in &projects {
        for origin in [Origin::Api, Origin::Subscription] {
            assert!(
                found
                    .iter()
                    .any(|s| &s.project == p && s.origin == origin && s.id == ID)
            );
        }
    }
}

#[test]
fn the_project_is_the_first_rows_cwd_so_a_cd_or_a_subagent_directory_is_not_a_change() {
    let root = tempfile::tempdir().unwrap();
    let project = root.path().canonicalize().unwrap().join("home");
    let elsewhere = root.path().canonicalize().unwrap().join("worktree");
    fs::create_dir_all(&project).unwrap();
    fs::create_dir_all(&elsewhere).unwrap();
    let profiles = Profiles {
        subscription: root.path().join("native"),
        api: root.path().join("relay"),
    };
    let key = project
        .to_string_lossy()
        .replace(|c: char| !c.is_ascii_alphanumeric(), "-");
    let directory = profiles.subscription.join("projects").join(key);
    let children = directory.join(ID).join("subagents");
    fs::create_dir_all(&children).unwrap();
    let row = |kind: &str, cwd: &Path, id: &str, text: &str| json!({"type":kind,"cwd":cwd,"sessionId":id,"message":{"role":kind,"content":text}});
    let journal = [
        row("user", &project, ID, "start here"),
        row("assistant", &project, ID, "ok"),
        // The session ran `cd` into another directory: later rows follow it.
        row("user", &elsewhere, ID, "now there"),
        row("assistant", &elsewhere, ID, "done"),
        // Another session's row in the same file is ignored whatever its cwd.
        row("user", Path::new("/unrelated"), "77777777-aaaa-4444-bbbb-000000000000", "x"),
        json!({"type":"user","cwd":elsewhere,"sessionId":ID,"toolUseResult":{"agentId":"a1","description":"Look"},
            "message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"call-1","content":"ok"}]}}),
    ]
    .map(|r| r.to_string())
    .join("\n");
    fs::write(directory.join(format!("{ID}.jsonl")), journal + "\n").unwrap();
    // Subagents start in their own directory.
    let child = json!({"type":"assistant","agentId":"a1","isSidechain":true,"sessionId":ID,"cwd":elsewhere,
        "message":{"role":"assistant","content":[{"type":"text","text":"found"}]}});
    fs::write(children.join("agent-a1.jsonl"), child.to_string()).unwrap();

    let session = profiles
        .session(&project, ID, Origin::Subscription)
        .unwrap();
    assert_eq!(session.project, project);
    assert_eq!(profiles.list(&project).unwrap().len(), 1);
    let mut rows = vec![];
    session
        .history(|r| {
            rows.push(r);
            Ok(())
        })
        .unwrap();
    // Four main rows, the tool result, the task marker and the child's row.
    assert_eq!(rows.len(), 7);
    assert!(rows.iter().any(|r| r["agent_id"] == "a1"));

    // The safety intent stands: a journal whose first row is in another project is rejected.
    let other = directory.join("99999999-aaaa-4444-bbbb-000000000000.jsonl");
    fs::write(
        &other,
        row(
            "user",
            &elsewhere,
            "99999999-aaaa-4444-bbbb-000000000000",
            "hi",
        )
        .to_string(),
    )
    .unwrap();
    assert!(
        profiles
            .session(
                &project,
                "99999999-aaaa-4444-bbbb-000000000000",
                Origin::Subscription
            )
            .is_err()
    );
}

#[test]
fn tail_and_older_pages_reproduce_full_history_with_utf8_and_huge_lines() {
    use std::collections::HashSet;
    let root = tempfile::tempdir().unwrap();
    let project = root.path().canonicalize().unwrap().join("proj");
    fs::create_dir_all(&project).unwrap();
    let profiles = Profiles {
        subscription: root.path().join("native"),
        api: root.path().join("relay"),
    };
    let dir = profiles
        .subscription
        .join("projects")
        .join(project_key(&project));
    fs::create_dir_all(&dir).unwrap();
    let journal = dir.join(format!("{ID}.jsonl"));

    let mut body = String::new();
    let pad = "日本語・🚀・café ".repeat(120); // ~2.8 KiB UTF-8 payload
    for turn in 0..450 {
        let user_uuid = format!("00000000-0000-4000-8000-{:012}", turn * 4);
        let asst_uuid = format!("00000000-0000-4000-8000-{:012}", turn * 4 + 1);
        let user_text = if turn == 180 {
            // Single > 512 KiB user line in the middle of the file.
            format!("huge-user-{turn}: {}", "漢".repeat(220_000))
        } else {
            format!("user-{turn}: {pad}")
        };
        body.push_str(&format!(
            "{}\n",
            json!({
                "type": "user",
                "uuid": user_uuid,
                "cwd": project,
                "sessionId": ID,
                "message": {"role": "user", "content": user_text}
            })
        ));
        if turn % 5 == 0 {
            // Include a tool_use / tool_result pair spanning turns across boundaries.
            let tool_id = format!("toolu_{turn}");
            let tool_uuid = format!("00000000-0000-4000-8000-{:012}", turn * 4 + 2);
            let res_uuid = format!("00000000-0000-4000-8000-{:012}", turn * 4 + 3);
            body.push_str(&format!(
                "{}\n{}\n",
                json!({
                    "type": "assistant",
                    "uuid": tool_uuid,
                    "cwd": project,
                    "sessionId": ID,
                    "message": {
                        "id": format!("msg_tool_{turn}"),
                        "role": "assistant",
                        "content": [{"type": "tool_use", "id": tool_id, "name": "Bash", "input": {"command": format!("echo {turn}")}}]
                    }
                }),
                json!({
                    "type": "user",
                    "uuid": res_uuid,
                    "cwd": project,
                    "sessionId": ID,
                    "toolUseResult": {"stdout": format!("out-{turn}"), "exitCode": 0},
                    "message": {
                        "role": "user",
                        "content": [{"type": "tool_result", "tool_use_id": tool_id, "content": format!("out-{turn}")}]
                    }
                }),
            ));
        }
        let asst_text = if turn == 449 {
            // Single > 512 KiB assistant line at the very end of the file.
            format!("huge-tail-{turn}: {}", "é".repeat(320_000))
        } else {
            format!("assistant-{turn}: {pad}")
        };
        body.push_str(&format!(
            "{}\n",
            json!({
                "type": "assistant",
                "uuid": asst_uuid,
                "cwd": project,
                "sessionId": ID,
                "message": {
                    "id": format!("msg_{turn}"),
                    "role": "assistant",
                    "content": [{"type": "text", "text": asst_text}]
                }
            })
        ));
        if turn % 10 == 0 {
            body.push_str(&format!(
                "{}\n",
                json!({"type": "progress", "sessionId": ID, "step": turn})
            ));
        }
    }
    assert!(body.len() > 2 * 1024 * 1024, "expected > 2 MiB journal");
    fs::write(&journal, &body).unwrap();

    let session = profiles
        .session(&project, ID, Origin::Subscription)
        .unwrap();
    let mut full = Vec::new();
    session
        .history(|v| {
            full.push(v);
            Ok(())
        })
        .unwrap();

    let mut cursor = HistoryCursor::default();
    let mut pages = Vec::new();
    let mut tail = Vec::new();
    let chunk = session
        .history_tail_from(&mut cursor, &HashSet::new(), false, |v| {
            tail.push(v);
            Ok(())
        })
        .unwrap();
    assert!(chunk.start > 0, "multi-MB journal should page from tail");
    assert!(tail.len() < full.len(), "tail should be a strict suffix");
    pages.push(tail);

    let mut offset = chunk.start;
    let mut page_count = 1;
    while offset > 0 {
        let mut page = Vec::new();
        let older = session
            .history_older(offset, |v| {
                page.push(v);
                Ok(())
            })
            .unwrap();
        assert!(older.start < offset, "offset must strictly decrease");
        pages.push(page);
        offset = older.start;
        page_count += 1;
    }
    assert!(page_count >= 4, "expected multiple pages, got {page_count}");

    let stitched: Vec<Value> = pages.into_iter().rev().flatten().collect();
    assert_eq!(stitched, full);
}

#[test]
fn metadata_only_tail_steps_backward_to_visible_rows_and_tracks_eof() {
    use std::collections::HashSet;
    let root = tempfile::tempdir().unwrap();
    let project = root.path().canonicalize().unwrap().join("proj");
    fs::create_dir_all(&project).unwrap();
    let profiles = Profiles {
        subscription: root.path().join("native"),
        api: root.path().join("relay"),
    };
    let dir = profiles
        .subscription
        .join("projects")
        .join(project_key(&project));
    fs::create_dir_all(&dir).unwrap();
    let journal = dir.join(format!("{ID}.jsonl"));

    let mut body = format!(
        "{}\n{}\n",
        json!({"type":"user","uuid":"u1","cwd":project,"sessionId":ID,"message":{"role":"user","content":"hello"}}),
        json!({"type":"assistant","uuid":"a1","cwd":project,"sessionId":ID,"message":{"id":"m1","role":"assistant","content":[{"type":"text","text":"world"}]}})
    );
    let meta = format!(
        "{}\n",
        json!({"type":"progress","sessionId":ID,"payload":"x".repeat(1024)})
    );
    while body.len() < 700 * 1024 {
        body.push_str(&meta);
    }
    fs::write(&journal, &body).unwrap();

    let session = profiles
        .session(&project, ID, Origin::Subscription)
        .unwrap();
    let mut cursor = HistoryCursor::default();
    let mut initial = Vec::new();
    let chunk = session
        .history_tail_from(&mut cursor, &HashSet::new(), false, |v| {
            initial.push(v);
            Ok(())
        })
        .unwrap();
    assert_eq!(chunk.start, 0);
    assert_eq!(initial.len(), 2);

    // Appending a new row after the metadata tail must read only the newly appended row.
    use std::io::Write;
    let mut f = fs::OpenOptions::new().append(true).open(&journal).unwrap();
    writeln!(
        f,
        "{}",
        json!({"type":"user","uuid":"u2","cwd":project,"sessionId":ID,"message":{"role":"user","content":"after"}})
    )
    .unwrap();
    let mut appended = Vec::new();
    assert!(
        session
            .history_from(&mut cursor, |v| {
                appended.push(v);
                Ok(())
            })
            .unwrap()
    );
    assert_eq!(appended.len(), 1);
    assert_eq!(appended[0]["uuid"], "u2");
}

#[test]
fn tail_read_rejects_a_large_journal_whose_head_project_changed() {
    use std::collections::HashSet;
    let root = tempfile::tempdir().unwrap();
    let project = root.path().canonicalize().unwrap().join("proj");
    let elsewhere = root.path().canonicalize().unwrap().join("other");
    fs::create_dir_all(&project).unwrap();
    fs::create_dir_all(&elsewhere).unwrap();
    let profiles = Profiles {
        subscription: root.path().join("native"),
        api: root.path().join("relay"),
    };
    let dir = profiles
        .subscription
        .join("projects")
        .join(project_key(&project));
    fs::create_dir_all(&dir).unwrap();
    let journal = dir.join(format!("{ID}.jsonl"));

    let tail_row = format!(
        "{}\n",
        json!({"type":"user","uuid":"u","cwd":project,"sessionId":ID,"message":{"role":"user","content":"a".repeat(2048)}})
    );
    let mut body = tail_row.repeat(320); // > 640 KiB
    fs::write(&journal, &body).unwrap();
    let session = profiles
        .session(&project, ID, Origin::Subscription)
        .unwrap();

    // Rewrite line 1 with a different cwd while keeping the tail > 512 KiB away intact.
    let bad_head = format!(
        "{}\n",
        json!({"type":"user","uuid":"u0","cwd":elsewhere,"sessionId":ID,"message":{"role":"user","content":"hijacked"}})
    );
    body.insert_str(0, &bad_head);
    fs::write(&journal, &body).unwrap();

    let err = session
        .history_tail_from(
            &mut HistoryCursor::default(),
            &HashSet::new(),
            false,
            |_| Ok(()),
        )
        .err()
        .expect("head project mismatch must be rejected on tail read");
    assert_eq!(err.kind(), io::ErrorKind::InvalidData);
}
