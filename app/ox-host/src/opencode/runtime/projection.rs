use super::{Live, Phase, Record, Snapshot, Turn};
use crate::opencode::{HistoryEntry, HistoryPage, asks::NativeAsk};
use ox_desk_core::runtime::Access;
use ox_desk_core::{
    asks::{CommandApproval, Question},
    host_protocol::{AskView, SessionResult, SessionView, Timeline, TimelineItem},
    runtime::RequestId,
    transcript::item::{Content, Item},
};
use serde_json::{Value, json};
use std::collections::HashSet;
use uuid::Uuid;

fn latest_assistant<'a>(page: &'a HistoryPage, user: &str) -> Option<&'a HistoryEntry> {
    page.entries
        .iter()
        .rfind(|entry| entry.info["role"] == "assistant" && entry.info["parentID"] == user)
}

pub(super) fn started(page: &HistoryPage, user: &str) -> bool {
    latest_assistant(page, user).is_some()
}

pub(super) fn running_tasks(page: &HistoryPage, user: &str) -> HashSet<String> {
    page.entries
        .iter()
        .filter(|entry| entry.info["role"] == "assistant" && entry.info["parentID"] == user)
        .flat_map(|entry| &entry.parts)
        .filter(|part| {
            part["type"] == "tool" && part["tool"] == "task" && part["state"]["status"] == "running"
        })
        .filter_map(|part| {
            part["state"]["metadata"]["sessionId"]
                .as_str()
                .map(str::to_owned)
        })
        .collect()
}

pub(super) fn terminal(page: &HistoryPage, user: &str) -> Option<Phase> {
    let latest = latest_assistant(page, user)?;
    let info = &latest.info;
    if info["error"]["name"] == "MessageAbortedError" {
        return Some(Phase::Stopped);
    }
    if !info["error"].is_null() {
        return Some(Phase::Failed);
    }
    if info["time"]["completed"].is_number() {
        if info["finish"]
            .as_str()
            .is_some_and(|finish| !matches!(finish, "tool-calls" | "unknown"))
        {
            return Some(Phase::Completed);
        }
        // Stock can end the loop when the user declines a tool or question.
        // The native tool error then marks the end of this turn.
        if latest.parts.iter().any(|part| {
            part["type"] == "tool"
                && part["state"]["status"] == "error"
                && (part["state"]["error"]
                    == "The user rejected permission to use this specific tool call."
                    || (part["tool"] == "question"
                        && part["state"]["error"] == "The user dismissed this question"))
        }) {
            return Some(Phase::Stopped);
        }
    }
    None
}

pub(super) fn snapshot(
    id: Uuid,
    record: Record,
    page: HistoryPage,
    idle: bool,
    asks: Vec<AskView>,
) -> Snapshot {
    let receipt = record.turn.as_ref().map(Turn::receipt);
    let active = record
        .turn
        .as_ref()
        .filter(|turn| turn.phase.outcome().is_none());
    let mut transcript = timeline(&page);
    transcript.detail["active"] = json!(active.map(|turn| &turn.native_message));
    transcript.detail["interrupted"] =
        json!(receipt.is_some_and(|receipt| receipt.phase == Phase::Stopped));
    transcript.detail["last_finished"] = json!(record.turn.as_ref().and_then(|turn| {
        matches!(turn.phase, Phase::Completed | Phase::Failed).then_some(&turn.native_message)
    }));
    if let Some(turn) = record
        .turn
        .as_ref()
        .filter(|turn| turn.phase == Phase::Failed)
    {
        transcript.detail["error"] = json!(turn_error(&page, &turn.native_message));
    }
    Snapshot {
        session: session_view(id, &record, idle, !asks.is_empty()),
        transcript,
        asks,
        before: page.before,
        receipt,
    }
}

pub(super) fn session_view(
    id: Uuid,
    record: &Record,
    idle: bool,
    needs_input: bool,
) -> SessionView {
    let result = record.turn.as_ref().and_then(|turn| {
        Some(SessionResult {
            turn: turn.native_message.clone(),
            completed_at: record.updated_at,
            outcome: turn.phase.outcome()?,
        })
    });
    let status = if needs_input {
        "needs_input"
    } else if !idle || record.turn.is_some() && result.is_none() {
        "running"
    } else if record
        .turn
        .as_ref()
        .is_some_and(|turn| turn.phase == Phase::Failed)
    {
        "failed"
    } else {
        "idle"
    };
    SessionView {
        id: id.to_string(),
        title: record.title.clone(),
        parent: None,
        status: status.into(),
        updated_at: record.updated_at,
        capabilities: Vec::new(),
        detail: json!({
            "owned": true,
            "last_result": result,
            "access": record.access.unwrap_or(Access::Default),
        }),
    }
}

pub(super) fn timeline(page: &HistoryPage) -> Timeline {
    let items = page
        .entries
        .iter()
        .flat_map(|entry| {
            let info = &entry.info;
            let role = info["role"].as_str();
            let turn = info["parentID"].as_str().or_else(|| info["id"].as_str());
            entry.parts.iter().filter_map(move |part| {
                let turn = turn?;
                let id = part["id"].as_str()?;
                let (role, text, detail) = match (part["type"].as_str()?, role) {
                    ("text", Some("user")) if part["synthetic"] != true => {
                        let text = part["text"].as_str()?.to_owned();
                        let item = Item::UserMessage {
                            content: vec![Content {
                                text: Some(text.clone()),
                                path: None,
                            }],
                        };
                        ("user", text, json!(item))
                    }
                    ("text", Some("assistant")) if part["synthetic"] != true => {
                        ("assistant", part["text"].as_str()?.to_owned(), Value::Null)
                    }
                    ("reasoning", Some("assistant")) if part["synthetic"] != true => {
                        let text = part["text"]
                            .as_str()
                            .filter(|text| !text.is_empty())?
                            .to_owned();
                        let item = Item::Reasoning {
                            summary: vec![text.clone()],
                        };
                        ("thinking", text, json!(item))
                    }
                    ("tool", Some("assistant")) => {
                        let tool = part["tool"].as_str()?;
                        let state = &part["state"];
                        let status = state["status"].as_str().unwrap_or("pending").to_owned();
                        let output = state["output"].as_str().or_else(|| state["error"].as_str());
                        let item = Item::ToolCall {
                            status: status.clone(),
                            tool: tool.to_owned(),
                        };
                        (
                            "tool",
                            output
                                .map_or_else(|| tool.into(), |output| format!("{tool}\n{output}")),
                            json!({"item":item, "status":status, "output":output}),
                        )
                    }
                    _ => return None,
                };
                Some(TimelineItem {
                    turn: turn.into(),
                    id: id.into(),
                    role: role.into(),
                    text,
                    detail,
                    revision: 0,
                })
            })
        })
        .collect();
    let model = page
        .entries
        .iter()
        .rev()
        .filter(|entry| entry.info["role"].as_str() == Some("assistant"))
        .find_map(|entry| {
            entry.info["modelID"]
                .as_str()
                .or_else(|| entry.info["model"]["modelID"].as_str())
                .or_else(|| entry.info["model"]["id"].as_str())
                .filter(|id| !id.is_empty())
                .map(str::to_owned)
        });
    let mut detail = json!({"ready":true, "loading":false, "older":page.before.is_some()});
    if let Some(model) = model {
        detail["model"] = json!(model);
    }
    Timeline {
        items,
        detail,
        ..Default::default()
    }
}

pub(super) fn asks(
    id: Uuid,
    turn: Option<&Turn>,
    live: &mut Live,
    pending: Vec<NativeAsk>,
) -> Vec<AskView> {
    let Some(turn) = turn.filter(|turn| turn.phase == Phase::Pending) else {
        live.tokens.clear();
        live.answered.clear();
        return Vec::new();
    };
    let pending_ids: HashSet<_> = pending.iter().map(NativeAsk::id).collect();
    live.tokens
        .retain(|request, _| pending_ids.contains(request.as_str()));
    live.answered
        .retain(|request| pending_ids.contains(request.as_str()));
    pending
        .into_iter()
        .filter(|ask| !live.answered.contains(ask.id()))
        .map(|ask| {
            let request = ask.id().to_owned();
            let token = live
                .tokens
                .entry(request.clone())
                .or_insert_with(Uuid::new_v4);
            let mut view = AskView {
                command: None,
                id: RequestId::Text(request),
                token: token.to_string(),
                thread: Some(id.to_string()),
                turn: Some(turn.native_message.clone()),
                item: None,
                title: String::new(),
                detail: String::new(),
                choices: Vec::new(),
                choice_details: Vec::new(),
                questions: Vec::new(),
                held_for_parent: false,
                lock_screen: None,
            };
            match ask {
                NativeAsk::Permission(ask) => {
                    if ask.permission == "bash" {
                        view.command =
                            ask.metadata["command"]
                                .as_str()
                                .map(|command| CommandApproval {
                                    command: command.into(),
                                    cwd: ask.reviewed_workdir,
                                    decline: 2,
                                    codex_execution: None,
                                });
                    }
                    view.title = format!("Allow {}?", ask.permission);
                    view.detail = ask.patterns.join("\n");
                    view.choices =
                        vec!["Allow once".into(), "Allow always".into(), "Reject".into()];
                    view.choice_details = vec![
                        None,
                        Some("Allow matching requests for this session".into()),
                        None,
                    ];
                }
                NativeAsk::Question(ask) => {
                    view.title = "OpenCode has a question".into();
                    view.choices = vec!["Dismiss question".into()];
                    view.choice_details = vec![None];
                    view.questions = ask
                        .questions
                        .into_iter()
                        .enumerate()
                        .map(|(index, question)| Question {
                            id: index.to_string(),
                            question: question.question,
                            header: question.header,
                            is_other: question.custom.unwrap_or(true),
                            is_secret: false,
                            multi_select: question.multiple,
                            options: Some(question.options),
                        })
                        .collect();
                }
            }
            view
        })
        .collect()
}

fn turn_error(page: &HistoryPage, user: &str) -> String {
    let fallback = "OpenCode reported a turn failure.";
    let Some(error) = latest_assistant(page, user).map(|entry| &entry.info["error"]) else {
        return fallback.into();
    };
    if let Some(message) = error["data"]["message"]
        .as_str()
        .or_else(|| error["message"].as_str())
        .or_else(|| error.as_str())
        .map(str::trim)
        .filter(|message| !message.is_empty())
    {
        return message.to_owned();
    }
    if let Some(name) = error["name"]
        .as_str()
        .map(str::trim)
        .filter(|name| !name.is_empty() && *name != "UnknownError")
    {
        return format!("OpenCode error: {name}");
    }
    fallback.into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::opencode::{PermissionRequest, Session};

    #[test]
    fn projection_surfaces_reasoning_parts_real_errors_and_allow_always() {
        let page = HistoryPage {
            entries: vec![
                HistoryEntry {
                    info: json!({"id": "msg_1", "sessionID": "ses_1", "role": "user"}),
                    parts: vec![json!({
                        "id": "prt_1", "sessionID": "ses_1", "messageID": "msg_1",
                        "type": "text", "text": "Why did tests fail?"
                    })],
                },
                HistoryEntry {
                    info: json!({
                        "id": "msg_2", "sessionID": "ses_1", "role": "assistant",
                        "parentID": "msg_1",
                        "error": {"name": "APIError", "data": {"message": "Upstream quota exhausted"}}
                    }),
                    parts: vec![
                        json!({
                            "id": "prt_2_r", "sessionID": "ses_1", "messageID": "msg_2",
                            "type": "reasoning", "text": "Checking cargo output"
                        }),
                        json!({
                            "id": "prt_2_t", "sessionID": "ses_1", "messageID": "msg_2",
                            "type": "text", "text": "Unable to continue."
                        }),
                    ],
                },
            ],
            before: None,
        };
        let record = Record {
            native: "ses_1".into(),
            title: "Test".into(),
            updated_at: 10,
            turn: Some(Turn {
                sequence: 1,
                digest: "d".into(),
                native_message: "msg_1".into(),
                phase: Phase::Failed,
            }),
            access: None,
        };
        let snap = snapshot(Uuid::new_v4(), record, page, true, vec![]);
        assert_eq!(snap.transcript.detail["error"], "Upstream quota exhausted");
        assert_eq!(snap.transcript.items.len(), 3);
        assert_eq!(snap.transcript.items[1].role, "thinking");
        assert_eq!(snap.transcript.items[1].text, "Checking cargo output");
        assert_eq!(
            snap.transcript.items[1].detail,
            json!(Item::Reasoning {
                summary: vec!["Checking cargo output".into()]
            })
        );

        let mut live = Live::new(Session::test_stub("ses_1"));
        let turn = Turn {
            sequence: 2,
            digest: "d2".into(),
            native_message: "msg_3".into(),
            phase: Phase::Pending,
        };
        let views = asks(
            Uuid::new_v4(),
            Some(&turn),
            &mut live,
            vec![NativeAsk::Permission(PermissionRequest {
                id: "per_1".into(),
                session_id: "ses_1".into(),
                permission: "bash".into(),
                patterns: vec!["cargo test".into()],
                tool: None,
                metadata: json!({"command": "cargo test"}),
                reviewed_workdir: None,
            })],
        );
        assert_eq!(views.len(), 1);
        assert_eq!(views[0].choices, ["Allow once", "Allow always", "Reject"]);
        assert!(views[0].choice_details[0].is_none());
        assert!(views[0].choice_details[1].is_some());
        assert!(views[0].choice_details[2].is_none());
        assert_eq!(views[0].command.as_ref().unwrap().decline, 2);
    }
}
