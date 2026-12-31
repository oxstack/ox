//! Claude Code's stdio control protocol and model-independent transcript updates.
use super::{invalid, required};
use crate::{
    asks::{Ask, Choice, Decision, LockScreenDecisions, Question},
    runtime::RequestId,
    transcript::item::Item,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashSet},
    io,
};

#[derive(Clone, Debug, Eq, Hash, PartialEq, Deserialize)]
pub struct Scope {
    pub session_id: String,
    pub parent_tool_use_id: Option<String>,
}
#[derive(Clone, Debug, Deserialize)]
pub struct Init {
    pub session_id: String,
    pub cwd: String,
    pub model: String,
    #[serde(rename = "permissionMode")]
    pub permission_mode: String,
    pub tools: Vec<String>,
    pub slash_commands: Vec<String>,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DeltaTarget {
    Text,
    Thinking,
}

#[derive(Clone, Debug)]
pub enum Event {
    Init(Init),
    SubscriptionLimit {
        session_id: String,
        info: crate::usage::reported::ClaudeLimit,
    },
    Title {
        session_id: String,
        name: String,
    },
    ControlReply(ControlReply),
    Ask(Permission),
    BashApprovalDirectory {
        request_id: String,
        tool_use_id: String,
        command: String,
        cwd: std::path::PathBuf,
    },
    CancelAsk(String),
    UnsupportedRequest {
        request_id: String,
        subtype: String,
    },
    Item {
        scope: Scope,
        id: String,
        item: Item,
        completed: bool,
        output: Option<String>,
    },
    Delta {
        scope: Scope,
        id: String,
        target: DeltaTarget,
        text: String,
    },
    Result(TurnResult),
    /// The model that produced a top-level assistant message, as the stream reports it.
    /// Subagent messages are excluded: they may run another model by design.
    Model {
        session_id: String,
        model: String,
    },
    /// Token usage reported on an assistant message frame.
    Usage {
        scope: Scope,
        message_id: String,
        usage: MessageUsage,
    },
}
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
pub struct MessageUsage {
    #[serde(default)]
    pub input_tokens: u64,
    #[serde(default)]
    pub output_tokens: u64,
    #[serde(default)]
    pub cache_read_input_tokens: u64,
    #[serde(default)]
    pub cache_creation_input_tokens: u64,
}
impl MessageUsage {
    pub fn has_tokens(&self) -> bool {
        self.input_tokens > 0
            || self.output_tokens > 0
            || self.cache_read_input_tokens > 0
            || self.cache_creation_input_tokens > 0
    }
    pub fn to_counts(&self) -> crate::usage::TokenCounts {
        let input = self
            .input_tokens
            .saturating_add(self.cache_creation_input_tokens)
            .saturating_add(self.cache_read_input_tokens);
        let output = self.output_tokens;
        let total = input.saturating_add(output);
        crate::usage::TokenCounts {
            total_tokens: i64::try_from(total).unwrap_or(i64::MAX),
            input_tokens: i64::try_from(input).unwrap_or(i64::MAX),
            output_tokens: i64::try_from(output).unwrap_or(i64::MAX),
            cached_input_tokens: i64::try_from(self.cache_read_input_tokens).unwrap_or(i64::MAX),
            reasoning_output_tokens: 0,
        }
    }
}
#[derive(Clone, Debug, Deserialize)]
pub struct TurnResult {
    pub session_id: String,
    pub subtype: String,
    pub is_error: bool,
    #[serde(default)]
    pub errors: Vec<String>,
    /// The turn's final text. Claude Code reports a failed request that never reached the
    /// model, such as "Not logged in · Please run /login", as `subtype: "success"` with
    /// `is_error: true` and the reason here, not in `errors`.
    #[serde(default)]
    pub result: Option<String>,
    pub stop_reason: Option<String>,
    /// Turn-level aggregate token usage when present on the result frame.
    #[serde(default)]
    pub usage: Option<MessageUsage>,
    /// Per-model usage, including the context window Claude Code used.
    #[serde(default, rename = "modelUsage")]
    pub model_usage: std::collections::BTreeMap<String, ModelUsage>,
}
impl TurnResult {
    /// What the user should read when the turn failed.
    pub fn error_message(&self) -> String {
        let errors: Vec<&str> = self
            .errors
            .iter()
            .map(|e| e.trim())
            .filter(|e| !e.is_empty())
            .collect();
        if !errors.is_empty() {
            return errors.join("\n");
        }
        if let Some(result) = self
            .result
            .as_deref()
            .map(str::trim)
            .filter(|r| !r.is_empty())
        {
            return result.to_owned();
        }
        match self.subtype.as_str() {
            "success" | "" => "Claude Code reported an error without details.".to_owned(),
            subtype => format!("Claude turn ended ({subtype})"),
        }
    }
}
#[derive(Clone, Debug, Default, Deserialize)]
pub struct ModelUsage {
    #[serde(default, rename = "contextWindow")]
    pub context_window: Option<u64>,
    #[serde(default, rename = "inputTokens")]
    pub input_tokens: u64,
    #[serde(default, rename = "outputTokens")]
    pub output_tokens: u64,
    #[serde(default, rename = "cacheReadInputTokens")]
    pub cache_read_input_tokens: u64,
    #[serde(default, rename = "cacheCreationInputTokens")]
    pub cache_creation_input_tokens: u64,
}
impl ModelUsage {
    pub fn to_message_usage(&self) -> MessageUsage {
        MessageUsage {
            input_tokens: self.input_tokens,
            output_tokens: self.output_tokens,
            cache_read_input_tokens: self.cache_read_input_tokens,
            cache_creation_input_tokens: self.cache_creation_input_tokens,
        }
    }
}
#[derive(Clone, Debug)]
pub struct ControlReply {
    pub request_id: String,
    pub payload: Result<Value, String>,
}
impl ControlReply {
    pub fn capabilities(&self) -> Option<Capabilities> {
        serde_json::from_value(self.payload.as_ref().ok()?.clone()).ok()
    }
}
#[derive(Clone, Debug, Deserialize)]
pub struct Capabilities {
    pub claude_code_version: Option<String>,
    pub current_permission_mode: Option<String>,
    #[serde(default)]
    pub capabilities: Vec<String>,
    pub commands: Vec<Command>,
    pub models: Vec<Model>,
    pub account: Account,
}
#[derive(Clone, Debug, Deserialize)]
pub struct Command {
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(rename = "argumentHint", default)]
    pub argument_hint: String,
    #[serde(default)]
    pub builtin: bool,
}
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Model {
    pub value: String,
    pub display_name: String,
    pub resolved_model: Option<String>,
    #[serde(default)]
    pub supported_effort_levels: Vec<String>,
}
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Account {
    pub email: Option<String>,
    pub subscription_type: Option<String>,
    pub token_source: Option<String>,
    pub api_key_source: Option<String>,
    pub api_provider: Option<String>,
}

#[derive(Clone, Debug)]
pub struct Permission {
    pub request_id: String,
    pub tool_use_id: String,
    pub agent_id: Option<String>,
    pub parent_tool_use_id: Option<String>,
    pub tool: String,
    pub description: Option<String>,
    pub input: Box<Value>,
    pub questions: Vec<Question>,
    pub permission_suggestions: Vec<Value>,
    // Set only from the transport's matching native PermissionRequest hook.
    pub(crate) cwd: Option<std::path::PathBuf>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireQuestion {
    question: String,
    header: String,
    multi_select: bool,
    options: Vec<Choice>,
}
impl Permission {
    pub(super) fn parse(row: &Value, request_id: String) -> io::Result<Self> {
        let r = &row["request"];
        let tool = required(r, "tool_name")?;
        let input = r
            .get("input")
            .filter(|v| v.is_object())
            .ok_or_else(|| invalid("Missing tool input"))?
            .clone();
        let mut questions = Vec::new();
        if tool == "AskUserQuestion" {
            let wire = Vec::<WireQuestion>::deserialize(&input["questions"])
                .map_err(|_| invalid("Invalid Claude question form"))?;
            let mut ids = HashSet::new();
            if wire.is_empty()
                || wire
                    .iter()
                    .any(|q| q.question.is_empty() || !ids.insert(&q.question))
            {
                return Err(invalid("Missing or duplicate Claude question"));
            }
            for q in wire {
                questions.push(Question {
                    id: q.question.clone(),
                    question: q.question,
                    header: q.header,
                    is_other: true,
                    is_secret: false,
                    multi_select: q.multi_select,
                    options: Some(q.options),
                });
            }
        }
        let permission_suggestions: Vec<Value> = r["permission_suggestions"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|entry| entry.is_object())
            .cloned()
            .collect();
        Ok(Self {
            request_id,
            tool_use_id: required(r, "tool_use_id")?,
            agent_id: r["agent_id"].as_str().map(str::to_owned),
            parent_tool_use_id: row["parent_tool_use_id"].as_str().map(str::to_owned),
            tool,
            description: r["description"]
                .as_str()
                .or(r["decision_reason"].as_str())
                .map(str::to_owned),
            input: Box::new(input),
            questions,
            permission_suggestions,
            cwd: None,
        })
    }
    pub fn allow(&self) -> Value {
        json!({"behavior":"allow","updatedInput":self.input})
    }
    pub fn allow_with_permissions(&self) -> Value {
        json!({
            "behavior": "allow",
            "updatedInput": self.input,
            "updatedPermissions": self.permission_suggestions
        })
    }
    pub fn deny(&self, reason: &str) -> Value {
        json!({"behavior":"deny","message":reason})
    }
    /// The SDK keys answers by the complete question. Multiple choices are joined by ", ".
    pub fn answer(&self, values: &BTreeMap<String, String>) -> io::Result<Value> {
        if self.questions.is_empty()
            || values.len() != self.questions.len()
            || self
                .questions
                .iter()
                .any(|q| values.get(&q.id).is_none_or(|s| s.trim().is_empty()))
        {
            return Err(invalid("Choose an answer for every Claude question"));
        }
        let mut reply = self.allow();
        reply["updatedInput"]["answers"] = json!(values);
        Ok(reply)
    }
    pub fn as_ask(&self, scoped_id: RequestId, display_thread: String) -> Ask {
        // Keep the action's actual arguments visible for informed consent.
        let mut detail = self.tool.clone();
        if let Some(text) = &self.description {
            detail.push('\n');
            detail.push_str(text);
        }
        if self.questions.is_empty() {
            detail.push('\n');
            detail.push_str(&serde_json::to_string_pretty(&self.input).unwrap_or_default());
        }
        let decisions = if self.questions.is_empty() {
            let mut choices = vec![Decision::new("Allow once", self.allow())];
            if !self.permission_suggestions.is_empty() {
                let (label, scope_detail) =
                    permission_suggestion_summary(&self.permission_suggestions);
                let mut persistent = Decision::new(label, self.allow_with_permissions());
                persistent.detail = Some(scope_detail);
                choices.push(persistent);
            }
            choices.push(Decision::new("Deny", self.deny("Denied by user")));
            choices
        } else {
            vec![Decision::new("Deny", self.deny("Denied by user"))]
        };
        let deny_index = decisions.len() - 1;
        let lock_screen = LockScreenDecisions {
            allow_once: 0,
            deny: deny_index,
        }
        .validate(decisions.len(), self.questions.len());
        Ask {
            reply_as_message: false,
            elicit_fields: Vec::new(),
            command: (self.tool == "Bash")
                .then(|| self.input["command"].as_str())
                .flatten()
                .map(|command| crate::asks::CommandApproval {
                    command: command.to_owned(),
                    cwd: self.cwd.clone(),
                    decline: deny_index,
                    allow_once: Some(0),
                    codex_execution: None,
                }),
            id: scoped_id,
            thread: Some(display_thread),
            turn: None,
            item: Some(self.tool_use_id.clone()),
            title: if self.questions.is_empty() {
                "Allow Claude tool call"
            } else {
                "Claude has a question"
            }
            .into(),
            detail,
            questions: self.questions.clone(),
            decisions,
            lock_screen,
            secret: None,
        }
    }
}

fn permission_suggestion_summary(suggestions: &[Value]) -> (&'static str, String) {
    let persistent_destination = suggestions.iter().any(|entry| {
        matches!(
            entry["destination"].as_str(),
            Some("localSettings" | "projectSettings" | "userSettings")
        )
    });
    let label = if persistent_destination {
        "Allow always"
    } else {
        "Allow for session"
    };
    let mut parts = Vec::new();
    for entry in suggestions {
        if let Some(rules) = entry["rules"].as_array() {
            for rule in rules {
                if let Some(tool) = rule["toolName"].as_str() {
                    match rule["ruleContent"].as_str().filter(|s| !s.is_empty()) {
                        Some(content) => parts.push(format!("{tool}({content})")),
                        None => parts.push(tool.to_owned()),
                    }
                }
            }
        } else if let Some(mode) = entry["mode"].as_str() {
            parts.push(format!("mode: {mode}"));
        } else if let Some(dirs) = entry["directories"].as_array() {
            for dir in dirs.iter().filter_map(Value::as_str) {
                parts.push(dir.to_owned());
            }
        }
    }
    let detail = if parts.is_empty() {
        if persistent_destination {
            "Apply Claude's suggested permission rule".into()
        } else {
            "Allow matching tool calls for this session".into()
        }
    } else {
        parts.join(", ")
    };
    (label, detail)
}

#[cfg(test)]
mod window_tests {
    use super::*;
    #[test]
    fn a_turn_result_reports_the_context_window_per_model() {
        let r: TurnResult = serde_json::from_value(serde_json::json!({
            "type":"result","subtype":"success","is_error":false,"session_id":"s","stop_reason":"end_turn",
            "modelUsage":{"claude-sonnet":{"inputTokens":3,"contextWindow":200000},"haiku":{"inputTokens":1}}
        }))
        .unwrap();
        assert_eq!(r.model_usage["claude-sonnet"].context_window, Some(200_000));
        assert_eq!(r.model_usage["haiku"].context_window, None);
        let old: TurnResult = serde_json::from_value(serde_json::json!({
            "subtype":"success","is_error":false,"session_id":"s","stop_reason":null
        }))
        .unwrap();
        assert!(old.model_usage.is_empty());
    }
    #[test]
    fn a_failed_success_result_reports_its_text_not_its_subtype() {
        let r: TurnResult = serde_json::from_value(serde_json::json!({
            "type":"result","subtype":"success","is_error":true,"session_id":"s",
            "result":"Not logged in · Please run /login","stop_reason":null
        }))
        .unwrap();
        assert_eq!(r.error_message(), "Not logged in · Please run /login");
        let bare: TurnResult = serde_json::from_value(serde_json::json!({
            "subtype":"success","is_error":true,"session_id":"s","stop_reason":null
        }))
        .unwrap();
        assert!(!bare.error_message().contains("(success)"));
        let max: TurnResult = serde_json::from_value(serde_json::json!({
            "subtype":"error_max_turns","is_error":true,"session_id":"s","stop_reason":null,
            "errors":["", "limit"]
        }))
        .unwrap();
        assert_eq!(max.error_message(), "limit");
    }

    #[test]
    fn permission_suggestions_add_persistent_allow_choice_and_shift_deny_index() {
        let suggestions = json!([{
            "type": "addRules",
            "rules": [{"toolName": "Bash", "ruleContent": "cargo test:*"}],
            "behavior": "allow",
            "destination": "session"
        }]);
        let row = json!({
            "type": "control_request",
            "request_id": "perm-2",
            "request": {
                "subtype": "can_use_tool",
                "tool_use_id": "toolu_2",
                "tool_name": "Bash",
                "input": {"command": "cargo test --locked"},
                "permission_suggestions": suggestions
            }
        });
        let perm = Permission::parse(&row, "perm-2".into()).unwrap();
        let ask = perm.as_ask(RequestId::Text("scoped".into()), "thread-1".into());
        assert_eq!(ask.decisions().len(), 3);
        assert_eq!(ask.decisions()[0].label, "Allow once");
        assert!(ask.decisions()[0].detail.is_none());
        assert_eq!(ask.decisions()[1].label, "Allow for session");
        assert_eq!(
            ask.decisions()[1].detail.as_deref(),
            Some("Bash(cargo test:*)")
        );
        assert_eq!(
            ask.decisions()[1].answer.0["updatedPermissions"],
            suggestions
        );
        assert_eq!(ask.decisions()[2].label, "Deny");
        assert_eq!(ask.command.as_ref().unwrap().decline, 2);
        assert_eq!(ask.command.as_ref().unwrap().allow_once, Some(0));
        assert!(ask.lock_screen().is_none());

        let always_row = json!({
            "type": "control_request",
            "request_id": "perm-3",
            "request": {
                "subtype": "can_use_tool",
                "tool_use_id": "toolu_3",
                "tool_name": "Edit",
                "input": {"file_path": "/tmp/a.rs"},
                "permission_suggestions": [{
                    "type": "setMode",
                    "mode": "acceptEdits",
                    "destination": "localSettings"
                }]
            }
        });
        let always = Permission::parse(&always_row, "perm-3".into())
            .unwrap()
            .as_ask(RequestId::Text("scoped-2".into()), "thread-1".into());
        assert_eq!(always.decisions()[1].label, "Allow always");
        assert_eq!(
            always.decisions()[1].detail.as_deref(),
            Some("mode: acceptEdits")
        );
    }
}
