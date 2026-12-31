use super::{Live, Phase, Record, Snapshot, Turn};
use crate::opencode::{HistoryEntry, HistoryPage, asks::NativeAsk};
use ox_desk_core::runtime::Access;
use ox_desk_core::{
    asks::{CommandApproval, Question},
    host_protocol::{AskView, SessionResult, SessionView, Timeline, TimelineItem},
    runtime::RequestId,
    transcript::{
        item::{Content, FileChange, Item},
        review::{Reviews, diff_change, split_patch},
    },
    usage::{TokenCounts, TokenUsage},
};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashSet},
    path::PathBuf,
};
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
    usage: &mut SessionUsage,
    context_window: Option<u64>,
) -> Snapshot {
    let receipt = record.turn.as_ref().map(Turn::receipt);
    let active = record
        .turn
        .as_ref()
        .filter(|turn| turn.phase.outcome().is_none());
    let mut transcript = timeline(&page);
    usage.record_page(&page, true);
    if let Some(usage) = usage.to_token_usage(context_window) {
        transcript.detail["usage"] = json!(usage);
    }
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
    let mut session = session_view(id, &record, idle, !asks.is_empty());
    let waiting_kind = asks.first().map(|ask| {
        if !ask.questions.is_empty() && ask.secret.is_none() {
            ox_desk_core::mission_control::SessionWaitingKind::Question
        } else {
            ox_desk_core::mission_control::SessionWaitingKind::Approval
        }
    });
    let mut diff_files = HashSet::new();
    let (mut additions, mut deletions) = (0usize, 0usize);
    let mut has_screenshots = false;
    for item in &transcript.items {
        let parsed = serde_json::from_value::<Item>(item.detail["item"].clone())
            .or_else(|_| serde_json::from_value::<Item>(item.detail.clone()));
        let Ok(parsed) = parsed else {
            continue;
        };
        match parsed {
            Item::FileChange { changes, .. } => {
                for change in changes {
                    if !change.path.trim().is_empty() {
                        diff_files.insert(change.path.clone());
                    }
                    let (a, r) = change.diff_stats();
                    additions += a;
                    deletions += r;
                }
            }
            Item::UserMessage { content, .. } => {
                has_screenshots |= content.iter().any(|c| {
                    c.path.as_deref().is_some_and(|p| {
                        let lower = p.trim().to_ascii_lowercase();
                        lower.ends_with(".png")
                            || lower.ends_with(".webp")
                            || lower.ends_with(".jpg")
                            || lower.ends_with(".jpeg")
                    })
                });
            }
            Item::McpToolCall { status, tool, .. } | Item::ToolCall { status, tool } => {
                has_screenshots |=
                    status != "failed" && tool.to_ascii_lowercase().contains("screenshot");
            }
            _ => {}
        }
    }
    let diff_candidate = ox_desk_core::mission_control::MissionDiffSummary {
        files: diff_files.len(),
        additions,
        deletions,
    };
    ox_desk_core::mission_control::SessionMissionProjection {
        waiting_kind,
        diff_summary: diff_candidate.is_non_empty().then_some(diff_candidate),
        has_screenshots,
    }
    .stamp_into_detail(&mut session.detail);
    Snapshot {
        session,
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

/// Deduplicated per-message token usage retained across history pages so session
/// totals keep earlier messages that scroll past the 50-message recent window.
#[derive(Clone, Debug, Default)]
pub(super) struct SessionUsage {
    by_message: BTreeMap<String, TokenCounts>,
    last: Option<TokenCounts>,
}

impl SessionUsage {
    pub(super) fn record_page(&mut self, page: &HistoryPage, newest_page: bool) {
        let mut page_last: Option<TokenCounts> = None;
        for (index, entry) in page.entries.iter().enumerate() {
            if entry.info["role"] != "assistant" {
                continue;
            }
            let Some(counts) = parse_token_counts(&entry.info["tokens"]) else {
                continue;
            };
            let key = entry.info["id"]
                .as_str()
                .filter(|id| !id.is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| format!("anon:{index}"));
            self.by_message.insert(key, counts.clone());
            page_last = Some(counts);
        }
        if let Some(last) = page_last
            && (newest_page || self.last.is_none())
        {
            self.last = Some(last);
        }
    }

    pub(super) fn to_token_usage(&self, context_window: Option<u64>) -> Option<TokenUsage> {
        let last = self.last.clone()?;
        let mut total = TokenCounts::default();
        for counts in self.by_message.values() {
            total.add_assign(counts);
        }
        Some(TokenUsage {
            total,
            last,
            model_context_window: context_window
                .filter(|&w| w > 0)
                .and_then(|w| i64::try_from(w).ok()),
        })
    }
}

fn parse_token_counts(tokens: &Value) -> Option<TokenCounts> {
    let obj = tokens.as_object()?;
    let read_u64 = |value: Option<&Value>| -> u64 {
        value
            .and_then(|v| {
                v.as_u64().or_else(|| {
                    v.as_f64()
                        .filter(|f| f.is_finite() && *f >= 0.)
                        .map(|f| f.round() as u64)
                })
            })
            .unwrap_or(0)
    };
    let raw_input = read_u64(obj.get("input"));
    let output = read_u64(obj.get("output"));
    let reasoning = read_u64(obj.get("reasoning"));
    let cache = obj.get("cache");
    let cache_read = read_u64(cache.and_then(|c| c.get("read")));
    let cache_write = read_u64(cache.and_then(|c| c.get("write")));
    let input = raw_input
        .saturating_add(cache_read)
        .saturating_add(cache_write);
    let total = input.saturating_add(output).saturating_add(reasoning);
    if total == 0 {
        return None;
    }
    Some(TokenCounts {
        total_tokens: i64::try_from(total).unwrap_or(i64::MAX),
        input_tokens: i64::try_from(input).unwrap_or(i64::MAX),
        output_tokens: i64::try_from(output).unwrap_or(i64::MAX),
        cached_input_tokens: i64::try_from(cache_read).unwrap_or(i64::MAX),
        reasoning_output_tokens: i64::try_from(reasoning).unwrap_or(i64::MAX),
    })
}

fn normalize_tool_status(raw: Option<&str>) -> String {
    match raw {
        Some("completed") => "completed".into(),
        Some("error" | "failed") => "failed".into(),
        Some("pending" | "running" | "inProgress" | "streaming") | None => "inProgress".into(),
        Some(other) => other.into(),
    }
}

fn input_file_path(input: &Value) -> Option<&str> {
    input["filePath"]
        .as_str()
        .or_else(|| input["file_path"].as_str())
        .or_else(|| input["path"].as_str())
        .filter(|s| !s.is_empty())
}

fn project_file_changes(tool: &str, state: &Value) -> Vec<FileChange> {
    let metadata = &state["metadata"];
    let input = &state["input"];

    if let Some(files) = metadata["files"].as_array() {
        let mut out = Vec::new();
        for file in files {
            let path = file["filePath"]
                .as_str()
                .or_else(|| file["relativePath"].as_str())
                .or_else(|| file["path"].as_str())
                .or_else(|| file["file"].as_str())
                .unwrap_or_default();
            if let Some(diff) = file["diff"].as_str().filter(|d| !d.trim().is_empty()) {
                let mut parsed = split_patch(diff);
                if parsed.len() == 1 && parsed[0].path == "Patch" && !path.is_empty() {
                    parsed[0].path = path.to_owned();
                }
                out.extend(parsed);
            } else if let Some(after) = file["after"].as_str()
                && let Some(change) = diff_change(path, file["before"].as_str(), after, 1)
            {
                out.push(change);
            } else if !path.is_empty() {
                out.push(FileChange::new(path, ""));
            }
        }
        if !out.is_empty() {
            return out;
        }
    }

    if let Some(diff) = metadata["diff"].as_str().filter(|d| !d.trim().is_empty()) {
        let mut parsed = split_patch(diff);
        if parsed.len() == 1
            && parsed[0].path == "Patch"
            && let Some(path) = input_file_path(input)
        {
            parsed[0].path = path.to_owned();
        }
        if !parsed.is_empty() {
            return parsed;
        }
    }

    if let Some(filediff) = metadata["filediff"].as_object() {
        let path = filediff
            .get("file")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .or_else(|| input_file_path(input));
        if let (Some(path), Some(after)) = (path, filediff.get("after").and_then(Value::as_str)) {
            if let Some(change) = diff_change(
                path,
                filediff.get("before").and_then(Value::as_str),
                after,
                1,
            ) {
                return vec![change];
            }
            return vec![FileChange::new(path, "")];
        }
    }

    match tool {
        "edit" => {
            if let Some(path) = input_file_path(input) {
                let old = input["oldString"]
                    .as_str()
                    .or_else(|| input["old_string"].as_str());
                let new = input["newString"]
                    .as_str()
                    .or_else(|| input["new_string"].as_str());
                if let Some(new) = new
                    && let Some(change) = diff_change(path, old, new, 1)
                {
                    return vec![change];
                }
                return vec![FileChange::new(path, "")];
            }
        }
        "write" => {
            if let Some(path) = input_file_path(input) {
                if let Some(content) = input["content"].as_str()
                    && let Some(change) = diff_change(path, None, content, 1)
                {
                    return vec![change];
                }
                return vec![FileChange::new(path, "")];
            }
        }
        "apply_patch" | "patch" => {
            if let Some(patch) = input["patchText"]
                .as_str()
                .or_else(|| input["patch"].as_str())
                .filter(|p| !p.trim().is_empty())
            {
                let parsed = split_patch(patch);
                if !parsed.is_empty() {
                    return parsed;
                }
            }
        }
        _ => {}
    }

    Vec::new()
}

fn project_tool(tool: &str, state: &Value) -> (&'static str, String, Value) {
    let status = normalize_tool_status(state["status"].as_str());
    let output = state["output"]
        .as_str()
        .filter(|s| !s.is_empty())
        .or_else(|| {
            state["metadata"]["output"]
                .as_str()
                .filter(|s| !s.is_empty())
        })
        .or_else(|| state["error"].as_str());
    match tool {
        "bash" | "shell" => {
            let command = state["input"]["command"]
                .as_str()
                .unwrap_or_default()
                .to_owned();
            let cwd = state["input"]["workdir"]
                .as_str()
                .or_else(|| state["input"]["cwd"].as_str())
                .filter(|s| !s.is_empty())
                .map(PathBuf::from);
            let exit_code = state["metadata"]["exit"]
                .as_i64()
                .or_else(|| state["metadata"]["exitCode"].as_i64())
                .or_else(|| state["metadata"]["exit_code"].as_i64())
                .and_then(|n| i32::try_from(n).ok());
            let aggregated_output = output.map(str::to_owned);
            let text = format!("{command}\n{}", aggregated_output.as_deref().unwrap_or(""));
            let item = Item::CommandExecution {
                cwd,
                command,
                status: status.clone(),
                aggregated_output,
                exit_code,
            };
            (
                "tool",
                text,
                json!({
                    "item": item,
                    "output": output.unwrap_or(""),
                    "status": status,
                    "exit": exit_code,
                }),
            )
        }
        "edit" | "write" | "apply_patch" | "patch" => {
            let changes = project_file_changes(tool, state);
            let item = Item::FileChange { status, changes };
            (
                "tool",
                "File changes".into(),
                json!({
                    "item": item,
                    "output": output.unwrap_or(""),
                }),
            )
        }
        _ => {
            let item = Item::ToolCall {
                status: status.clone(),
                tool: tool.to_owned(),
            };
            (
                "tool",
                output.map_or_else(|| tool.into(), |output| format!("{tool}\n{output}")),
                json!({"item": item, "status": status, "output": output}),
            )
        }
    }
}

/// Rebuild `timeline.detail["reviews"]` from projected `Item::FileChange` / `Item::Plan`
/// entries so spliced older pages and refreshed snapshots stay in sync.
pub fn rebuild_reviews(timeline: &mut Timeline) {
    let mut reviews = Reviews::default();
    for entry in &timeline.items {
        if entry.role != "tool" {
            continue;
        }
        if let Ok(item) = serde_json::from_value::<Item>(entry.detail["item"].clone())
            && matches!(item, Item::FileChange { .. } | Item::Plan { .. })
        {
            reviews.record_item(&entry.turn, &entry.id, &item);
        }
    }
    timeline.detail["reviews"] = json!(reviews);
}

pub(super) fn timeline(page: &HistoryPage) -> Timeline {
    let mut items = Vec::new();
    // OpenCode 1 embeds the synthetic part. OpenCode 2 places it immediately before the prompt.
    let mut pending = None;
    for entry in &page.entries {
        let info = &entry.info;
        let role = info["role"].as_str();
        let Some(turn) = info["parentID"].as_str().or_else(|| info["id"].as_str()) else {
            continue;
        };
        let mut source = pending.take();
        if role == Some("user") {
            for part in &entry.parts {
                if part["synthetic"] == true
                    && let Some(context) = part["text"]
                        .as_str()
                        .and_then(|s| s.strip_prefix("<ox-context>\n"))
                {
                    if let Some(parsed) = ox_desk_core::session_message::Source::context(context) {
                        source = Some(parsed);
                    }
                    if entry.parts.iter().all(|p| p["synthetic"] == true) {
                        pending = source;
                    }
                }
            }
            let mut has_text_part = false;
            let mut file_parts: Vec<Content> = Vec::new();
            for part in &entry.parts {
                if part["type"] == "file" && part["synthetic"] != true {
                    file_parts.push(Content {
                        text: None,
                        path: part["filename"]
                            .as_str()
                            .filter(|s| !s.is_empty())
                            .map(str::to_owned),
                    });
                }
            }
            for part in &entry.parts {
                if part["type"] == "text"
                    && part["synthetic"] != true
                    && let (Some(id), Some(text)) = (part["id"].as_str(), part["text"].as_str())
                {
                    if text.is_empty() && file_parts.is_empty() {
                        continue;
                    }
                    has_text_part = true;
                    let mut content = Vec::new();
                    if !text.is_empty() {
                        content.push(Content {
                            text: Some(text.to_owned()),
                            path: None,
                        });
                    }
                    content.append(&mut file_parts);
                    let display_text = if text.is_empty() {
                        content
                            .iter()
                            .filter_map(|c| c.path.as_deref())
                            .collect::<Vec<_>>()
                            .join("\n")
                    } else {
                        text.to_owned()
                    };
                    let item = Item::UserMessage { content, source };
                    items.push(TimelineItem {
                        turn: turn.into(),
                        id: id.into(),
                        role: "user".into(),
                        text: display_text,
                        detail: json!(item),
                        revision: 0,
                    });
                }
            }
            if !has_text_part && !file_parts.is_empty() {
                let id = entry
                    .parts
                    .iter()
                    .find(|part| part["type"] == "file")
                    .and_then(|part| part["id"].as_str())
                    .unwrap_or(turn);
                let display_text = file_parts
                    .iter()
                    .filter_map(|c| c.path.as_deref())
                    .collect::<Vec<_>>()
                    .join("\n");
                let item = Item::UserMessage {
                    source,
                    content: file_parts,
                };
                items.push(TimelineItem {
                    turn: turn.into(),
                    id: id.into(),
                    role: "user".into(),
                    text: display_text,
                    detail: json!(item),
                    revision: 0,
                });
            }
            continue;
        }
        for part in &entry.parts {
            let Some(id) = part["id"].as_str() else {
                continue;
            };
            let Some(kind) = part["type"].as_str() else {
                continue;
            };
            let (item_role, text, detail) = match (kind, role) {
                ("text", Some("assistant")) if part["synthetic"] != true => {
                    let Some(text) = part["text"].as_str() else {
                        continue;
                    };
                    ("assistant", text.to_owned(), Value::Null)
                }
                ("reasoning", Some("assistant")) if part["synthetic"] != true => {
                    let Some(text) = part["text"].as_str().filter(|text| !text.is_empty()) else {
                        continue;
                    };
                    let item = Item::Reasoning {
                        summary: vec![text.to_owned()],
                    };
                    ("thinking", text.to_owned(), json!(item))
                }
                ("tool", Some("assistant")) => {
                    let Some(tool) = part["tool"].as_str() else {
                        continue;
                    };
                    project_tool(tool, &part["state"])
                }
                _ => continue,
            };
            items.push(TimelineItem {
                turn: turn.into(),
                id: id.into(),
                role: item_role.into(),
                text,
                detail,
                revision: 0,
            });
        }
    }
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
    let mut timeline = Timeline {
        items,
        detail,
        ..Default::default()
    };
    rebuild_reviews(&mut timeline);
    timeline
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
                changes: Vec::new(),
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
                secret: None,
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
                                    allow_once: Some(0),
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
    fn both_opencode_generations_keep_the_sender_without_showing_context() {
        let context = json!({"type":"text","synthetic":true,"text":"<ox-context>\nOX generated this worker status update.\nsecret\n</ox-context>"});
        let memory = json!({"type":"text","synthetic":true,"text":"<ox-context>\nExtra memory\n</ox-context>"});
        let prompt = json!({"id":"visible","type":"text","text":"hello"});
        let entry = |id: &str, parts| HistoryEntry {
            info: json!({"role":"user","id":id}),
            parts,
        };
        for mut entries in [
            vec![entry(
                "first",
                vec![context.clone(), memory.clone(), prompt.clone()],
            )],
            vec![
                entry("synthetic", vec![context.clone()]),
                entry("first", vec![memory, prompt.clone()]),
            ],
            vec![entry("first", vec![context.clone(), prompt.clone()])],
            vec![
                entry("synthetic", vec![context.clone()]),
                entry("first", vec![prompt.clone()]),
            ],
        ] {
            entries.push(entry("second", vec![prompt.clone()]));
            let t = timeline(&HistoryPage {
                entries,
                before: None,
            });
            assert_eq!(t.items.len(), 2);
            assert_eq!(t.items[0].text, "hello");
            assert_eq!(t.items[0].detail["UserMessage"]["source"], "worker");
            assert!(t.items[1].detail["UserMessage"].get("source").is_none());
        }
    }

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
        let mut session_usage = SessionUsage::default();
        let snap = snapshot(
            Uuid::new_v4(),
            record,
            page,
            true,
            vec![],
            &mut session_usage,
            None,
        );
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
        assert_eq!(views[0].command.as_ref().unwrap().allow_once, Some(0));
    }

    #[test]
    fn projection_maps_commands_file_changes_reviews_and_token_usage() {
        let page = HistoryPage {
            entries: vec![
                HistoryEntry {
                    info: json!({"id": "msg_1", "sessionID": "ses_1", "role": "user"}),
                    parts: vec![json!({
                        "id": "prt_1", "sessionID": "ses_1", "messageID": "msg_1",
                        "type": "text", "text": "Fix the bug and run tests"
                    })],
                },
                HistoryEntry {
                    info: json!({
                        "id": "msg_2", "sessionID": "ses_1", "role": "assistant",
                        "parentID": "msg_1",
                        "tokens": {
                            "input": 1000,
                            "output": 200,
                            "reasoning": 50,
                            "cache": { "read": 4000, "write": 500 }
                        }
                    }),
                    parts: vec![
                        json!({
                            "id": "prt_cmd", "sessionID": "ses_1", "messageID": "msg_2",
                            "type": "tool", "tool": "shell",
                            "state": {
                                "status": "completed",
                                "input": { "command": "cargo test", "workdir": "/work" },
                                "output": "test result: ok.",
                                "metadata": { "exit": 0 }
                            }
                        }),
                        json!({
                            "id": "prt_edit", "sessionID": "ses_1", "messageID": "msg_2",
                            "type": "tool", "tool": "edit",
                            "state": {
                                "status": "completed",
                                "input": {
                                    "filePath": "src/lib.rs",
                                    "oldString": "fn old() {}\n",
                                    "newString": "fn new() {}\n"
                                },
                                "output": "Edited src/lib.rs"
                            }
                        }),
                        json!({
                            "id": "prt_patch", "sessionID": "ses_1", "messageID": "msg_2",
                            "type": "tool", "tool": "apply_patch",
                            "state": {
                                "status": "completed",
                                "input": {},
                                "metadata": {
                                    "diff": "--- a/README.md\n+++ b/README.md\n@@ -1,1 +1,1 @@\n-old\n+new\n"
                                },
                                "output": "Patched README.md"
                            }
                        }),
                        json!({
                            "id": "prt_read", "sessionID": "ses_1", "messageID": "msg_2",
                            "type": "tool", "tool": "read",
                            "state": {
                                "status": "completed",
                                "input": { "filePath": "Cargo.toml" },
                                "output": "[package]"
                            }
                        }),
                    ],
                },
            ],
            before: None,
        };
        let record = Record {
            native: "ses_1".into(),
            title: "Fix bug".into(),
            updated_at: 20,
            turn: Some(Turn {
                sequence: 1,
                digest: "d".into(),
                native_message: "msg_1".into(),
                phase: Phase::Completed,
            }),
            access: None,
        };
        let mut session_usage = SessionUsage::default();
        let snap = snapshot(
            Uuid::new_v4(),
            record,
            page,
            true,
            vec![],
            &mut session_usage,
            Some(200_000),
        );

        // 1. TokenUsage with context window
        let usage: TokenUsage = serde_json::from_value(snap.transcript.detail["usage"].clone())
            .expect("opencode usage projected");
        // input = 1000 + 4000 + 500 = 5500, total = 5500 + 200 + 50 = 5750
        assert_eq!(usage.total.input_tokens, 5500);
        assert_eq!(usage.total.cached_input_tokens, 4000);
        assert_eq!(usage.total.output_tokens, 200);
        assert_eq!(usage.total.reasoning_output_tokens, 50);
        assert_eq!(usage.total.total_tokens, 5750);
        assert_eq!(usage.model_context_window, Some(200_000));
        assert!(usage.context_percent().unwrap() > 2.8);

        // 2. CommandExecution
        let cmd: Item =
            serde_json::from_value(snap.transcript.items[1].detail["item"].clone()).unwrap();
        assert_eq!(
            cmd,
            Item::CommandExecution {
                cwd: Some(PathBuf::from("/work")),
                command: "cargo test".into(),
                status: "completed".into(),
                aggregated_output: Some("test result: ok.".into()),
                exit_code: Some(0),
            }
        );

        // 3. FileChange from edit (generated unified diff)
        let edit: Item =
            serde_json::from_value(snap.transcript.items[2].detail["item"].clone()).unwrap();
        match edit {
            Item::FileChange { status, changes } => {
                assert_eq!(status, "completed");
                assert_eq!(changes.len(), 1);
                assert_eq!(changes[0].path, "src/lib.rs");
                assert!(changes[0].diff.contains("-fn old() {}"));
                assert!(changes[0].diff.contains("+fn new() {}"));
            }
            other => panic!("expected FileChange, got {other:?}"),
        }

        // 4. FileChange from apply_patch (metadata.diff)
        let patch: Item =
            serde_json::from_value(snap.transcript.items[3].detail["item"].clone()).unwrap();
        assert!(
            matches!(patch, Item::FileChange { ref changes, .. } if changes.len() == 1 && changes[0].path == "README.md")
        );

        // 5. Unknown tool stays ToolCall
        let read_tool: Item =
            serde_json::from_value(snap.transcript.items[4].detail["item"].clone()).unwrap();
        assert_eq!(
            read_tool,
            Item::ToolCall {
                status: "completed".into(),
                tool: "read".into(),
            }
        );

        // 6. Reviews populated from FileChange items
        let reviews: Reviews = serde_json::from_value(snap.transcript.detail["reviews"].clone())
            .expect("opencode reviews projected");
        let turn_review = reviews.get("msg_1").expect("turn review present");
        let summary = turn_review.change_summary().expect("change summary");
        assert_eq!(summary.files, 2);
        assert_eq!(summary.added, 2);
        assert_eq!(summary.removed, 2);
    }

    #[test]
    fn session_usage_preserves_older_messages_across_tail_rollover_and_load_older() {
        let assistant_entry = |id: &str, input: u64, output: u64| HistoryEntry {
            info: json!({
                "id": id,
                "sessionID": "ses_1",
                "role": "assistant",
                "tokens": { "input": input, "output": output, "reasoning": 0, "cache": { "read": 0, "write": 0 } }
            }),
            parts: vec![],
        };

        let mut usage = SessionUsage::default();

        // Initial recent page has msg_a1 and msg_a2.
        let page1 = HistoryPage {
            entries: vec![
                assistant_entry("msg_a1", 1000, 100),
                assistant_entry("msg_a2", 2000, 150),
            ],
            before: None,
        };
        usage.record_page(&page1, true);
        let u1 = usage.to_token_usage(Some(100_000)).unwrap();
        assert_eq!(u1.total.total_tokens, 3250);
        assert_eq!(u1.last.total_tokens, 2150);

        // Next tail page rolls past msg_a1, updates msg_a2 final output, and adds msg_a3.
        let page2 = HistoryPage {
            entries: vec![
                assistant_entry("msg_a2", 2000, 200),
                assistant_entry("msg_a3", 3000, 300),
            ],
            before: Some("cursor_older".into()),
        };
        usage.record_page(&page2, true);
        let u2 = usage.to_token_usage(Some(100_000)).unwrap();
        // Total retains msg_a1 (1100) + deduplicated msg_a2 (2200) + msg_a3 (3300) = 6600.
        assert_eq!(u2.total.total_tokens, 6600);
        assert_eq!(u2.total.input_tokens, 6000);
        assert_eq!(u2.total.output_tokens, 600);
        // Context window occupancy (`last`) tracks newest assistant message msg_a3.
        assert_eq!(u2.last.total_tokens, 3300);

        // Loading an older page merges msg_a0 into total without overwriting `last`.
        let older_page = HistoryPage {
            entries: vec![
                assistant_entry("msg_a0", 500, 50),
                assistant_entry("msg_a1", 1000, 100),
            ],
            before: None,
        };
        usage.record_page(&older_page, false);
        let u3 = usage.to_token_usage(Some(100_000)).unwrap();
        assert_eq!(u3.total.total_tokens, 7150);
        assert_eq!(u3.last.total_tokens, 3300);
    }
}
