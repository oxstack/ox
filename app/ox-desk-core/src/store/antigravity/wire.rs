//! ACP v1 session payloads and Antigravity's presentation of commands and checklists.
use crate::{
    runtime::Access,
    slash::Capabilities,
    store::routes_thread::{Effort, ModelInfo},
    transcript::item::{FileChange, Item},
};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashSet},
    path::PathBuf,
    sync::Arc,
};

#[derive(Default)]
pub(super) struct SessionOptions {
    modes: Option<Selector>,
    models: Option<Selector>,
    efforts: Option<Selector>,
    legacy_modes: Option<Selector>,
    legacy_models: Option<Selector>,
    commands: Option<Arc<BTreeMap<String, String>>>,
    mode_updates: u64,
}

struct Selector {
    config_id: Option<String>,
    current: String,
    values: Vec<(String, String)>,
}

impl Selector {
    fn from_config(raw: &Value) -> Option<Self> {
        // Antigravity previously omitted the discriminator for select options.
        if raw["type"].as_str().is_some_and(|kind| kind != "select") {
            return None;
        }
        let options = raw["options"].as_array()?;
        let values = options.iter().flat_map(|entry| {
            entry["options"]
                .as_array()
                .map(Vec::as_slice)
                .unwrap_or_else(|| std::slice::from_ref(entry))
        });
        Some(Self {
            config_id: Some(raw["id"].as_str()?.to_owned()),
            current: raw["currentValue"].as_str()?.to_owned(),
            values: choices(values, "value"),
        })
    }

    fn from_legacy(raw: &Value, current: &str, available: &str, id: &str) -> Option<Self> {
        Some(Self {
            config_id: None,
            current: raw[current].as_str()?.to_owned(),
            values: choices(raw[available].as_array()?.iter(), id),
        })
    }

    fn setting(
        &self,
        session: &str,
        id: &str,
        method: &'static str,
        field: &str,
    ) -> Option<(&'static str, Value)> {
        if !self.values.iter().any(|(value, _)| value == id) {
            return None;
        }
        match &self.config_id {
            Some(config) => Some((
                "session/set_config_option",
                json!({"sessionId": session, "configId": config, "value": id}),
            )),
            None => Some((method, json!({"sessionId": session, (field): id}))),
        }
    }
}

fn choices<'a>(raw: impl Iterator<Item = &'a Value>, field: &str) -> Vec<(String, String)> {
    let mut seen = HashSet::new();
    raw.filter_map(|entry| {
        let value = entry[field].as_str().filter(|value| !value.is_empty())?;
        let name = entry["name"].as_str().unwrap_or(value);
        seen.insert(value).then(|| (value.into(), name.into()))
    })
    .collect()
}

fn select_config(options: &[Value], category: &str) -> Option<Selector> {
    options
        .iter()
        .filter(|option| {
            option["category"] == category
                || (option["category"].is_null() && option["id"] == category)
        })
        .find_map(Selector::from_config)
}

fn native_access(id: &str) -> Option<Access> {
    Some(match id {
        "default" => Access::Default,
        "auto" => Access::Auto,
        "plan" => Access::Plan,
        "accept-edits" | "acceptEdits" | "accept_edits" => Access::AcceptEdits,
        "yolo"
        | "bypass"
        | "bypass-permissions"
        | "bypassPermissions"
        | "bypass_permissions"
        | "dangerously-skip-permissions"
        | "dangerouslySkipPermissions"
        | "dangerously_skip_permissions" => Access::Yolo,
        _ => return None,
    })
}

impl SessionOptions {
    pub(super) fn mode_updates(&self) -> u64 {
        self.mode_updates
    }

    pub(super) fn apply(&mut self, response: &Value) {
        let mut touched_mode = false;
        if let Some(options) = response["configOptions"].as_array() {
            // The response always carries the entire set, including unrelated options.
            self.modes = select_config(options, "mode");
            self.models = select_config(options, "model");
            self.efforts = select_config(options, "thought_level");
            touched_mode = true;
        }
        if let Some(modes) = response.get("modes") {
            self.legacy_modes =
                Selector::from_legacy(modes, "currentModeId", "availableModes", "id");
            touched_mode = true;
        }
        if let Some(models) = response.get("models") {
            self.legacy_models =
                Selector::from_legacy(models, "currentModelId", "availableModels", "modelId");
        }
        if let Some(id) = response["currentModeId"].as_str() {
            for modes in [&mut self.modes, &mut self.legacy_modes]
                .into_iter()
                .flatten()
            {
                modes.current = id.to_owned();
            }
            touched_mode = true;
        }
        if touched_mode {
            self.mode_updates = self.mode_updates.saturating_add(1);
        }
        if let Some(id) = response["currentModelId"].as_str() {
            for models in [&mut self.models, &mut self.legacy_models]
                .into_iter()
                .flatten()
            {
                models.current = id.to_owned();
            }
        }
    }

    pub(super) fn apply_commands(&mut self, commands: BTreeMap<String, String>) {
        self.commands = (!commands.is_empty()).then(|| Arc::new(commands));
    }

    fn modes(&self) -> Option<&Selector> {
        self.modes.as_ref().or(self.legacy_modes.as_ref())
    }

    fn models(&self) -> Option<&Selector> {
        self.models.as_ref().or(self.legacy_models.as_ref())
    }

    pub(super) fn access(&self) -> Option<Access> {
        native_access(&self.modes()?.current)
    }

    pub(super) fn effort(&self) -> Option<String> {
        self.efforts
            .as_ref()
            .map(|efforts| efforts.current.clone())
            .filter(|value| !value.is_empty())
    }

    pub(super) fn available_access(&self) -> Vec<Access> {
        let mut seen = HashSet::new();
        self.modes()
            .into_iter()
            .flat_map(|modes| modes.values.iter())
            .filter_map(|(id, _)| native_access(id))
            .filter(|access| seen.insert(*access))
            .collect()
    }

    #[cfg(test)]
    pub(super) fn current_mode_id(&self) -> Option<&str> {
        self.modes()
            .map(|modes| modes.current.as_str())
            .filter(|id| !id.is_empty())
    }

    #[cfg(test)]
    pub(super) fn mode_values(&self) -> &[(String, String)] {
        self.modes()
            .map(|modes| modes.values.as_slice())
            .unwrap_or(&[])
    }

    pub(super) fn capabilities(&self) -> Capabilities {
        let mut caps = Capabilities {
            provider: super::PROVIDER.into(),
            session_commands: self.commands.clone(),
            ..Capabilities::default()
        };
        let active_efforts: Vec<Effort> = self
            .efforts
            .as_ref()
            .map(|efforts| {
                efforts
                    .values
                    .iter()
                    .map(|(id, label)| Effort {
                        reasoning_effort: id.clone(),
                        description: label.clone(),
                    })
                    .collect()
            })
            .unwrap_or_default();
        let active_effort = self.effort();
        if let Some(models) = self.models() {
            caps.model.clone_from(&models.current);
            caps.models = Arc::new(
                models
                    .values
                    .iter()
                    .enumerate()
                    .map(|(rank, (id, label))| {
                        let is_active = *id == models.current;
                        (
                            id.clone(),
                            ModelInfo {
                                label: label.clone(),
                                efforts: if is_active {
                                    active_efforts.clone()
                                } else {
                                    vec![]
                                },
                                default_effort: if is_active {
                                    active_effort.clone()
                                } else {
                                    None
                                },
                                rank: u32::try_from(rank).ok(),
                                ..ModelInfo::default()
                            },
                        )
                    })
                    .collect(),
            );
        }
        caps
    }

    pub(super) fn set_access(
        &self,
        session: &str,
        access: Access,
    ) -> Option<(&'static str, Value)> {
        let modes = self.modes()?;
        let (id, _) = modes
            .values
            .iter()
            .find(|(id, _)| native_access(id) == Some(access))?;
        modes.setting(session, id, "session/set_mode", "modeId")
    }

    pub(super) fn set_model(&self, session: &str, model: &str) -> Option<(&'static str, Value)> {
        if let Some(call) = self
            .models()
            .and_then(|models| models.setting(session, model, "session/set_model", "modelId"))
        {
            return Some(call);
        }
        // `agy models` emits combined model+effort IDs (such as `gemini-4-neon-high`)
        // which appear in `models.availableModels` while `configOptions` lists base IDs.
        let legacy = self.legacy_models.as_ref()?;
        if !legacy.values.iter().any(|(value, _)| value == model) {
            return None;
        }
        if let Some(config) = self.models.as_ref().and_then(|m| m.config_id.as_deref()) {
            Some((
                "session/set_config_option",
                json!({"sessionId": session, "configId": config, "value": model}),
            ))
        } else {
            legacy.setting(session, model, "session/set_model", "modelId")
        }
    }

    pub(super) fn set_effort(&self, session: &str, effort: &str) -> Option<(&'static str, Value)> {
        self.efforts.as_ref()?.setting(
            session,
            effort,
            "session/set_config_option",
            "thought_level",
        )
    }

    pub(super) fn matches_model(&self, requested: &str) -> bool {
        if let Some(models) = &self.models {
            if models.current == requested {
                return true;
            }
            return self
                .effort()
                .is_some_and(|effort| format!("{}-{effort}", models.current) == requested);
        }
        self.legacy_models
            .as_ref()
            .is_some_and(|models| models.current == requested)
    }

    pub(super) fn confirm_legacy_access(&mut self, access: Access) {
        if let Some(modes) = &mut self.legacy_modes
            && let Some((id, _)) = modes
                .values
                .iter()
                .find(|(id, _)| native_access(id) == Some(access))
        {
            modes.current.clone_from(id);
        }
    }

    pub(super) fn confirm_legacy_model(&mut self, model: &str) {
        if let Some(models) = &mut self.legacy_models {
            models.current = model.into();
        }
    }
}

pub(super) enum Update {
    AgentText {
        message_id: Option<String>,
        text: String,
    },
    Thought {
        message_id: Option<String>,
        text: String,
    },
    Sender(crate::session_message::Source),
    UserContent {
        message_id: Option<String>,
        // None is an inline image. Never copy its bytes into transcript text.
        text: Option<String>,
    },
    Plan(String),
    Tool(ToolUpdate),
    Options(Value),
    Commands(BTreeMap<String, String>),
    Metadata {
        title: Option<String>,
    },
    Usage {
        used: u64,
        size: u64,
    },
}

pub(super) fn update(params: Value) -> Option<(String, Update)> {
    let session = params["sessionId"].as_str()?.to_owned();
    let mut data = params;
    let update = data.get_mut("update")?.take();
    let tag = update["sessionUpdate"].as_str()?;
    let decoded = match tag {
        "agent_message_chunk" | "agent_thought_chunk" | "user_message_chunk" => {
            let content = &update["content"];
            if tag == "user_message_chunk" && content["resource"]["uri"] == super::TURN_CONTEXT_URI
            {
                return Some((
                    session,
                    Update::Sender(crate::session_message::Source::context(
                        content["resource"]["text"].as_str()?,
                    )?),
                ));
            }
            let message_id = update["messageId"].as_str().map(str::to_owned);
            if tag == "user_message_chunk" && content["type"] == "image" {
                return Some((
                    session,
                    Update::UserContent {
                        message_id,
                        text: None,
                    },
                ));
            }
            let text = content_text(content)?.to_owned();
            // `agy` 1.5 replays an embedded resource as a text chunk of its own,
            // `Content of <uri>:` and the text, ahead of the operator's message.
            if tag == "user_message_chunk"
                && let Some(context) = text.strip_prefix("Content of ox://turn-context:\n")
            {
                return Some((
                    session,
                    Update::Sender(crate::session_message::Source::context(context)?),
                ));
            }
            match tag {
                "agent_message_chunk" => Update::AgentText { message_id, text },
                "agent_thought_chunk" => Update::Thought { message_id, text },
                _ => Update::UserContent {
                    message_id,
                    text: Some(text),
                },
            }
        }
        "plan" => Update::Plan(checklist(&update["entries"], "content")?),
        "tool_call" | "tool_call_update" => Update::Tool(ToolUpdate::new(update)?),
        "config_option_update" | "current_mode_update" | "current_model_update" => {
            Update::Options(update)
        }
        "available_commands_update" => {
            let mut commands = BTreeMap::new();
            for entry in update["availableCommands"].as_array()? {
                let Some(raw_name) = entry["name"]
                    .as_str()
                    .map(str::trim)
                    .filter(|name| !name.is_empty() && !name.chars().any(char::is_control))
                else {
                    continue;
                };
                let name = if raw_name.starts_with('/') {
                    raw_name.to_owned()
                } else {
                    format!("/{raw_name}")
                };
                let description = entry["description"]
                    .as_str()
                    .map(str::trim)
                    .unwrap_or("")
                    .to_owned();
                commands.insert(name, description);
            }
            Update::Commands(commands)
        }
        "session_info_update" => Update::Metadata {
            title: match update.get("title")? {
                Value::String(text) => Some(text.clone()),
                Value::Null => None,
                _ => return None,
            },
        },
        "usage_update" => Update::Usage {
            used: update["used"].as_u64()?,
            size: update["size"].as_u64()?,
        },
        _ => return None,
    };
    Some((session, decoded))
}

fn content_text(content: &Value) -> Option<&str> {
    match content["type"].as_str()? {
        "text" => content["text"].as_str(),
        "resource_link" | "image" | "audio" => content["uri"].as_str(),
        "resource" => content["resource"]["text"].as_str(),
        _ => None,
    }
}

pub(super) fn checklist(items: &Value, field: &str) -> Option<String> {
    Some(
        items
            .as_array()?
            .iter()
            .filter_map(|step| {
                let text = step[field].as_str()?;
                let mark = match step["status"].as_str() {
                    Some("completed" | "done") => "[x]",
                    Some("in_progress") => "[ ] **In progress** —",
                    _ => "[ ]",
                };
                Some(format!("- {mark} {text}"))
            })
            .collect::<Vec<_>>()
            .join("\n"),
    )
}

pub(super) struct ToolUpdate {
    id: String,
    fields: serde_json::Map<String, Value>,
}

impl ToolUpdate {
    fn new(update: Value) -> Option<Self> {
        let Value::Object(fields) = update else {
            return None;
        };
        let id = fields.get("toolCallId")?.as_str()?.to_owned();
        Some(Self { id, fields })
    }

    pub(super) fn id(&self) -> &str {
        &self.id
    }

    pub(super) fn merge(&mut self, next: Self) {
        debug_assert_eq!(self.id, next.id);
        // Null on an optional step leaves the previous field intact.
        self.fields.extend(
            next.fields
                .into_iter()
                .filter(|(_, value)| !value.is_null()),
        );
    }

    fn field(&self, name: &str) -> &Value {
        self.fields.get(name).unwrap_or(&Value::Null)
    }

    fn title(&self) -> &str {
        self.field("title")
            .as_str()
            .or_else(|| self.field("name").as_str())
            .unwrap_or("Tool")
    }

    fn reviewed_command(&self) -> Option<(String, PathBuf)> {
        if self.field("kind") != "execute" || self.id.starts_with("interaction_") {
            return None;
        }
        let raw = self.field("rawInput");
        let unambiguous = |fields: &[&str]| {
            let mut supplied = fields.iter().filter_map(|key| raw.get(*key));
            let first = supplied.next()?.as_str().filter(|text| !text.is_empty())?;
            supplied
                .all(|value| value.as_str() == Some(first))
                .then_some(first)
        };
        let command = unambiguous(&["CommandLine", "command_line", "commandLine", "command"])?;
        let cwd = unambiguous(&[
            "Cwd",
            "WorkingDirectory",
            "working_dir",
            "workingDir",
            "cwd",
        ])?;
        let cwd = PathBuf::from(cwd);
        cwd.is_absolute().then(|| (command.into(), cwd))
    }

    fn command(&self) -> Option<&str> {
        field_text(
            self.field("rawInput"),
            &["CommandLine", "command_line", "commandLine", "command"],
        )
        .or_else(|| field_text(self.field("rawOutput"), &["commandLine", "command_line"]))
    }

    fn command_label(&self) -> Option<&str> {
        self.command()
            .or_else(|| (self.field("kind") == "execute").then(|| self.title()))
    }

    fn cwd(&self) -> Option<PathBuf> {
        field_text(
            self.field("rawInput"),
            &[
                "Cwd",
                "WorkingDirectory",
                "working_dir",
                "workingDir",
                "cwd",
            ],
        )
        .or_else(|| field_text(self.field("rawOutput"), &["workingDir", "working_dir"]))
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
    }

    pub(super) fn is_plan(&self) -> bool {
        // agy publishes its checklist through the standard tool_call update stream.
        matches!(self.field("kind").as_str(), None | Some("other"))
            && (self.field("name") == "update_steps" || self.title() == "Run update_steps")
    }

    pub(super) fn plan(&self) -> Option<String> {
        checklist(&self.field("rawInput")["steps"], "title")
    }

    pub(super) fn output(&self) -> Option<String> {
        if self.command_label().is_some() {
            return None;
        }
        self.text_output()
    }

    fn text_output(&self) -> Option<String> {
        let output = self.field("rawOutput");
        if let Some(text) = field_text(output, &["combinedOutput", "combined_output"]) {
            return Some(text.to_owned());
        }
        let text = self
            .field("content")
            .as_array()?
            .iter()
            .filter_map(|part| {
                (part["type"] == "content")
                    .then(|| content_text(&part["content"]))
                    .flatten()
            })
            .collect::<Vec<_>>();
        (!text.is_empty()).then(|| text.join("\n"))
    }

    pub(super) fn item(&self) -> Item {
        let status = match self.field("status").as_str() {
            Some("in_progress") => "inProgress",
            Some(status) => status,
            None => "pending",
        };
        if let Some(command) = self.command_label() {
            let raw = self.field("rawOutput");
            return Item::CommandExecution {
                cwd: self.cwd(),
                command: command.into(),
                status: status.into(),
                aggregated_output: self.text_output(),
                exit_code: raw["exitCode"]
                    .as_i64()
                    .or_else(|| raw["exit_code"].as_i64())
                    .and_then(|value| value.try_into().ok()),
            };
        }
        let changes: Vec<FileChange> = self
            .field("content")
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|part| file_change(part, self.field("locations")))
            .collect();
        if !changes.is_empty() {
            return Item::FileChange {
                status: status.into(),
                changes,
            };
        }
        Item::ToolCall {
            status: status.into(),
            tool: self.title().into(),
        }
    }
}

fn field_text<'a>(value: &'a Value, fields: &[&str]) -> Option<&'a str> {
    fields
        .iter()
        .find_map(|field| value[*field].as_str().filter(|text| !text.is_empty()))
}

fn file_change(part: &Value, locations: &Value) -> Option<FileChange> {
    if part["type"] != "diff" {
        return None;
    }
    let path = part["path"].as_str()?;
    let old = part["oldText"].as_str();
    let new = part["newText"].as_str()?;
    let line = locations
        .as_array()
        .into_iter()
        .flatten()
        .filter(|location| old.is_some() && location["path"] == path)
        .find_map(|location| location["line"].as_u64())
        .unwrap_or(1);
    diff_change(path, old, new, line)
}

pub(super) fn diff_change(
    path: &str,
    old: Option<&str>,
    new: &str,
    line: u64,
) -> Option<FileChange> {
    crate::transcript::review::diff_change(path, old, new, line)
}

pub(super) struct Permission {
    pub session: String,
    pub tool_id: String,
    pub title: String,
    pub detail: String,
    pub command: Option<crate::asks::CommandApproval>,
    pub lock_screen: Option<crate::asks::LockScreenDecisions>,
    pub choices: Vec<PermissionChoice>,
}

pub(super) struct PermissionChoice {
    pub id: String,
    pub label: String,
    allow_once: bool,
    reject_once: bool,
    pub detail: Option<String>,
}

pub(super) fn permission(mut params: Value) -> Option<Permission> {
    let session = params["sessionId"].as_str()?.to_owned();
    let tool = ToolUpdate::new(params.get_mut("toolCall")?.take())?;
    let mut seen = HashSet::new();
    let options = params["options"].as_array()?;
    let choices: Vec<_> = options
        .iter()
        .filter_map(|option| {
            let kind = option["kind"].as_str();
            let allow_once = kind == Some("allow_once");
            let reject_once = kind == Some("reject_once");
            let id = option["optionId"].as_str()?.to_owned();
            if id.is_empty() || !seen.insert(id.clone()) {
                return None;
            }
            let label = option["name"]
                .as_str()
                .filter(|name| !name.is_empty())
                .unwrap_or(&id)
                .to_owned();
            let warning = &option["_meta"]["agy.security.warning"];
            let detail = field_text(warning, &["message", "title"]).map(str::to_owned);
            Some(PermissionChoice {
                id,
                label,
                allow_once,
                reject_once,
                detail,
            })
        })
        .collect();
    let mut rejects = choices
        .iter()
        .enumerate()
        .filter(|(_, option)| option.reject_once);
    let known_options = options.iter().all(|option| {
        matches!(
            option["kind"].as_str(),
            Some("allow_once" | "allow_always" | "reject_once" | "reject_always")
        )
    });
    let one_allow_once = options
        .iter()
        .filter(|option| option["kind"] == "allow_once")
        .count()
        == 1;
    let lock_screen = if choices.len() == 2 && choices.len() == options.len() {
        let allow_once = choices.iter().position(|option| option.allow_once);
        let deny = choices.iter().position(|option| option.reject_once);
        allow_once.zip(deny).and_then(|(allow_once, deny)| {
            crate::asks::LockScreenDecisions { allow_once, deny }.validate(choices.len(), 0)
        })
    } else {
        None
    };
    let command = match (rejects.next(), rejects.next()) {
        (Some((decline, _)), None)
            if choices.len() == options.len() && known_options && one_allow_once =>
        {
            tool.reviewed_command()
                .map(|(command, cwd)| crate::asks::CommandApproval {
                    command,
                    cwd: Some(cwd),
                    decline,
                    allow_once: choices.iter().position(|option| option.allow_once),
                    codex_execution: None,
                })
        }
        _ => None,
    };
    Some(Permission {
        session,
        title: tool.title().into(),
        detail: tool
            .command()
            .map(str::to_owned)
            .or_else(|| tool.output())
            .unwrap_or_default(),
        tool_id: tool.id,
        command,
        lock_screen,
        choices,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replay_does_not_show_ox_context_as_user_input() {
        assert!(
            update(json!({"sessionId":"s", "update": {
                "sessionUpdate":"user_message_chunk",
                "content":{"type":"resource", "resource":{
                    "uri":super::super::TURN_CONTEXT_URI, "text":"Private pinned memory"
                }}
            }}))
            .is_none()
        );
        // The official CLI flattens the resource into its own text chunk on replay.
        let chunk = |text: &str| {
            update(json!({"sessionId":"s", "update": {
                "sessionUpdate":"user_message_chunk", "content":{"type":"text", "text":text}
            }}))
        };
        assert!(
            chunk("Content of ox://turn-context:\nThis message was sent from OX Desktop.\n")
                .is_none()
        );
        for shown in ["Hey are u there?", "Content of ox://turn-context is odd"] {
            assert!(
                matches!(chunk(shown), Some((_, Update::UserContent { text: Some(text), .. })) if text == shown)
            );
        }
    }

    #[test]
    fn config_options_drive_selection_and_replace_the_full_catalog() {
        let mut options = SessionOptions::default();
        let mode = json!({
            "type":"select", "id":"agent-mode", "category":"mode", "currentValue":"plan",
            "options":[{"value":"default", "name":"Default"}, {"value":"plan", "name":"Plan"}]
        });
        options.apply(&json!({"configOptions":[mode, {
            "id":"provider-model", "category":"model", "currentValue":"gemini-a",
            "options":[{"group":"google", "name":"Google", "options":[
                {"value":"gemini-a", "name":"Gemini A"}, {"value":"gemini-b", "name":"Gemini B"}
            ]}]
        }]}));
        assert_eq!(options.access(), Some(Access::Plan));
        assert_eq!(options.available_access(), [Access::Default, Access::Plan]);
        assert!(options.set_access("s", Access::AcceptEdits).is_none());
        assert_eq!(
            options.set_access("s", Access::Default),
            Some((
                "session/set_config_option",
                json!({"sessionId":"s", "configId":"agent-mode", "value":"default"}),
            ))
        );
        assert_eq!(
            options.set_model("s", "gemini-b"),
            Some((
                "session/set_config_option",
                json!({"sessionId":"s", "configId":"provider-model", "value":"gemini-b"}),
            ))
        );
        assert_eq!(options.capabilities().model, "gemini-a");
        assert_eq!(options.capabilities().model_name("gemini-b"), "Gemini B");
        assert!(options.set_model("s", "not-advertised").is_none());
        options.apply(&json!({"configOptions":[mode]}));
        assert!(options.capabilities().models.is_empty());
    }

    #[test]
    fn legacy_mode_and_model_use_their_native_ids() {
        let mut options = SessionOptions::default();
        options.apply(&json!({
            "modes":{"currentModeId":"default", "availableModes":[{"id":"default"},{"id":"accept-edits"}]},
            "models":{"currentModelId":"one", "availableModels":[{"modelId":"one"},{"modelId":"two"}]}
        }));
        assert_eq!(
            options.set_access("s", Access::AcceptEdits),
            Some((
                "session/set_mode",
                json!({"sessionId":"s", "modeId":"accept-edits"}),
            ))
        );
        assert_eq!(
            options.set_model("s", "two"),
            Some((
                "session/set_model",
                json!({"sessionId":"s", "modelId":"two"}),
            ))
        );
        options.confirm_legacy_access(Access::AcceptEdits);
        options.confirm_legacy_model("two");
        assert_eq!(options.access(), Some(Access::AcceptEdits));
        assert_eq!(options.capabilities().model, "two");
        options.apply(&json!({"currentModeId":"unclassified"}));
        assert_eq!(options.access(), None);
    }

    #[test]
    fn streams_and_plan_updates_are_bound_to_their_session() {
        let envelope = |update| json!({"sessionId":"s", "update":update});
        let (session, delta) = update(envelope(json!({
            "sessionUpdate":"agent_message_chunk", "messageId":"answer-2",
            "content":{"type":"text", "text":"Hello"}
        })))
        .unwrap();
        assert_eq!(session, "s");
        assert!(
            matches!(delta, Update::AgentText { message_id: Some(id), text } if id == "answer-2" && text == "Hello")
        );
        let (_, plan) = update(envelope(json!({
            "sessionUpdate":"plan",
            "entries":[{"content":"Build", "status":"pending", "priority":"high"}]
        })))
        .unwrap();
        assert!(matches!(plan, Update::Plan(text) if text == "- [ ] Build"));
        let (_, metadata) = update(envelope(
            json!({"sessionUpdate":"session_info_update", "title":null}),
        ))
        .unwrap();
        assert!(matches!(metadata, Update::Metadata { title: None }));
    }

    #[test]
    fn partial_calls_keep_their_native_command_and_display_new_results() {
        let mut command = ToolUpdate::new(json!({
            "toolCallId":"shell-1", "title":"Run ls", "kind":"execute",
            "status":"in_progress", "rawInput":{"CommandLine":"ls -a", "Cwd":"/work"}
        }))
        .unwrap();
        command.merge(
            ToolUpdate::new(json!({
                "toolCallId":"shell-1", "status":"completed", "title":null,
                "rawOutput":{"combinedOutput":".git\nREADME.md\n", "exitCode":0}
            }))
            .unwrap(),
        );
        assert_eq!(command.id(), "shell-1");
        assert!(matches!(command.item(), Item::CommandExecution {
            command, cwd: Some(cwd), status, aggregated_output: Some(output), exit_code: Some(0),
        } if command == "ls -a" && cwd == std::path::Path::new("/work") && status == "completed" && output.contains("README.md")));
        assert_eq!(command.output(), None);
        let mut plan =
            ToolUpdate::new(json!({"toolCallId":"step", "title":"Run update_steps"})).unwrap();
        plan.merge(ToolUpdate::new(json!({
            "toolCallId":"step", "rawInput":{"steps":[{"title":"Compile", "status":"done"}, {"title":"Review"}]}
        })).unwrap());
        assert!(plan.is_plan());
        assert_eq!(plan.plan().as_deref(), Some("- [x] Compile\n- [ ] Review"));
    }

    #[test]
    fn diff_content_preserves_context_location_and_final_newline() {
        let diff = file_change(
            &json!({"type":"diff", "path":"/work/foo.rs", "oldText":"first\nold\n", "newText":"first\nnew"}),
            &json!([{"path":"/work/foo.rs", "line":8}]),
        ).unwrap();
        assert_eq!(diff.path, "/work/foo.rs");
        assert!(
            diff.diff
                .ends_with("@@ -8,2 +8,2 @@\n first\n-old\n+new\n\\ No newline at end of file\n")
        );
    }

    #[test]
    fn permission_decoding_keeps_only_choices_supplied_by_the_agent() {
        let request = permission(json!({
            "sessionId":"s", "toolCall":{"toolCallId":"shell", "title":"List files", "rawInput":{"CommandLine":"ls"}},
            "options":[{"optionId":"once", "name":"Allow this time", "kind":"allow_once"},
                {"optionId":"stop", "name":"Reject", "kind":"reject_once"},
                {"optionId":"always", "name":"Allow for this thread", "kind":"allow_always", "_meta":{"agy.security.warning":{"message":"Apply to later commands too"}}}]
        })).unwrap();
        assert_eq!(request.session, "s");
        assert_eq!(request.tool_id, "shell");
        assert_eq!(request.title, "List files");
        assert_eq!(request.detail, "ls");
        assert_eq!(request.command, None);
        assert_eq!(request.choices[0].id, "once");
        assert_eq!(request.choices[0].label, "Allow this time");
        assert!(request.choices[1].reject_once);
        assert_eq!(request.lock_screen, None);
        assert_eq!(
            request.choices[2].detail.as_deref(),
            Some("Apply to later commands too")
        );
    }

    #[test]
    fn permission_sets_lock_screen_only_for_exact_allow_once_and_reject_once_pair() {
        let two_choice = permission(json!({
            "sessionId": "s",
            "toolCall": {"toolCallId": "edit", "title": "Edit file"},
            "options": [
                {"optionId": "allow", "name": "Allow once", "kind": "allow_once"},
                {"optionId": "deny", "name": "Reject", "kind": "reject_once"},
            ]
        }))
        .unwrap();
        assert_eq!(
            two_choice.lock_screen,
            Some(crate::asks::LockScreenDecisions {
                allow_once: 0,
                deny: 1
            })
        );

        let reversed = permission(json!({
            "sessionId": "s",
            "toolCall": {"toolCallId": "edit", "title": "Edit file"},
            "options": [
                {"optionId": "deny", "name": "Reject", "kind": "reject_once"},
                {"optionId": "allow", "name": "Allow once", "kind": "allow_once"},
            ]
        }))
        .unwrap();
        assert_eq!(
            reversed.lock_screen,
            Some(crate::asks::LockScreenDecisions {
                allow_once: 1,
                deny: 0
            })
        );

        // Two options with allow_always instead of allow_once must not enable lock screen.
        let persistent = permission(json!({
            "sessionId": "s",
            "toolCall": {"toolCallId": "edit", "title": "Edit file"},
            "options": [
                {"optionId": "always", "name": "Allow always", "kind": "allow_always"},
                {"optionId": "deny", "name": "Reject", "kind": "reject_once"},
            ]
        }))
        .unwrap();
        assert_eq!(persistent.lock_screen, None);
    }

    #[test]
    fn terminal_permission_uses_exact_execution_input_and_one_shot_reject() {
        let params = json!({
            "sessionId": "s",
            "toolCall": {
                "toolCallId": "run",
                "kind": "execute",
                "title": "Do not use the displayed title",
                "rawInput": {"CommandLine": "sudo id", "Cwd": "/work/project"},
            },
            "options": [
                {"optionId": "never", "kind": "reject_always"},
                {"optionId": "run", "kind": "allow_once"},
                {"optionId": "deny", "kind": "reject_once"},
            ],
        });
        let command = permission(params.clone()).unwrap().command.unwrap();
        assert_eq!(command.command, "sudo id");
        assert_eq!(
            command.cwd.as_deref(),
            Some(std::path::Path::new("/work/project"))
        );
        assert_eq!(command.decline, 2);
        assert_eq!(command.allow_once, Some(1));

        for (field, invalid) in [
            ("/toolCall/kind", json!("read")),
            ("/toolCall/toolCallId", json!("interaction_run")),
            (
                "/toolCall/rawInput",
                json!({"CommandLine": "sudo id", "Cwd": "relative"}),
            ),
            ("/toolCall/rawInput", json!({"CommandLine": "sudo id"})),
            (
                "/toolCall/rawInput",
                json!({"CommandLine": "sudo id", "command": "sudo whoami", "Cwd": "/work/project"}),
            ),
            ("/options/1/kind", json!("allow_always")),
            ("/options/0/kind", json!("unknown")),
            ("/options/0/kind", json!("allow_once")),
            ("/options/2/kind", json!("reject_always")),
            ("/options/0/kind", json!("reject_once")),
            ("/options/0/optionId", json!("deny")),
        ] {
            let mut request = params.clone();
            *request.pointer_mut(field).unwrap() = invalid;
            assert!(permission(request).unwrap().command.is_none(), "{field}");
        }

        let mut result_only = params;
        result_only["toolCall"]["rawInput"] = Value::Null;
        result_only["toolCall"]["rawOutput"] =
            json!({"commandLine": "sudo id", "workingDir": "/work/project"});
        let result_only = permission(result_only).unwrap();
        assert_eq!(result_only.detail, "sudo id");
        assert!(result_only.command.is_none());
    }

    #[test]
    fn auto_mode_thought_level_combined_models_and_commands_decode() {
        let mut options = SessionOptions::default();
        options.apply(&json!({
            "models": {
                "currentModelId": "gemini-4-neon-high",
                "availableModels": [
                    {"modelId": "gemini-4-neon-high", "name": "Gemini 4 Neon (High)"},
                    {"modelId": "gemini-4-carbon-low", "name": "Gemini 4 Carbon (Low)"}
                ]
            },
            "configOptions": [
                {
                    "type": "select", "id": "mode", "category": "mode", "currentValue": "auto",
                    "options": [
                        {"value": "default", "name": "Default"},
                        {"value": "auto", "name": "Auto"},
                        {"value": "accept-edits", "name": "Accept edits"},
                        {"value": "plan", "name": "Plan"}
                    ]
                },
                {
                    "type": "select", "id": "model", "category": "model", "currentValue": "gemini-4-neon",
                    "options": [
                        {"value": "gemini-4-neon", "name": "Gemini 4 Neon"},
                        {"value": "gemini-4-carbon", "name": "Gemini 4 Carbon"}
                    ]
                },
                {
                    "type": "select", "id": "thought_level", "category": "thought_level", "currentValue": "high",
                    "options": [
                        {"value": "low", "name": "Low"},
                        {"value": "medium", "name": "Medium"},
                        {"value": "high", "name": "High"},
                        {"value": "xhigh", "name": "Extra"}
                    ]
                }
            ]
        }));
        assert_eq!(options.access(), Some(Access::Auto));
        assert!(options.available_access().contains(&Access::Auto));
        assert_eq!(options.effort().as_deref(), Some("high"));
        assert!(options.matches_model("gemini-4-neon"));
        assert!(options.matches_model("gemini-4-neon-high"));
        assert!(!options.matches_model("gemini-4-carbon-low"));
        assert_eq!(
            options.set_effort("s", "xhigh"),
            Some((
                "session/set_config_option",
                json!({"sessionId": "s", "configId": "thought_level", "value": "xhigh"})
            ))
        );
        assert_eq!(
            options.set_model("s", "gemini-4-carbon-low"),
            Some((
                "session/set_config_option",
                json!({"sessionId": "s", "configId": "model", "value": "gemini-4-carbon-low"})
            ))
        );
        let (_, cmds) = update(json!({
            "sessionId": "s",
            "update": {
                "sessionUpdate": "available_commands_update",
                "availableCommands": [
                    {"name": "goal", "description": "Run until done"},
                    {"name": "/compact", "description": "Summarize context"}
                ]
            }
        }))
        .unwrap();
        let Update::Commands(commands) = cmds else {
            panic!("expected commands update")
        };
        options.apply_commands(commands);
        let caps = options.capabilities();
        assert_eq!(
            caps.models["gemini-4-neon"]
                .efforts
                .iter()
                .map(|e| e.reasoning_effort.as_str())
                .collect::<Vec<_>>(),
            ["low", "medium", "high", "xhigh"]
        );
        assert_eq!(
            caps.models["gemini-4-neon"].default_effort.as_deref(),
            Some("high")
        );
        assert_eq!(
            caps.session_commands
                .as_ref()
                .unwrap()
                .get("/goal")
                .map(String::as_str),
            Some("Run until done")
        );
        assert_eq!(
            caps.session_commands
                .as_ref()
                .unwrap()
                .get("/compact")
                .map(String::as_str),
            Some("Summarize context")
        );
        // A config-only update supersedes stale legacy_models.current.
        options.apply(&json!({
            "configOptions": [
                {
                    "id": "model",
                    "category": "model",
                    "currentValue": "gemini-4-carbon",
                    "options": [
                        {"value": "gemini-4-neon", "name": "Gemini 4 Neon"},
                        {"value": "gemini-4-carbon", "name": "Gemini 4 Carbon"}
                    ]
                },
                {
                    "id": "thought_level",
                    "category": "thought_level",
                    "currentValue": "low",
                    "options": [
                        {"value": "low", "name": "Low"},
                        {"value": "high", "name": "High"}
                    ]
                }
            ]
        }));
        assert!(!options.matches_model("gemini-4-neon-high"));
        assert!(!options.matches_model("gemini-4-neon"));
        assert!(options.matches_model("gemini-4-carbon"));
        assert!(options.matches_model("gemini-4-carbon-low"));
    }

    #[test]
    fn unknown_acp_modes_are_preserved_without_dropping_known_modes_or_capabilities() {
        let mut options = SessionOptions::default();
        options.apply(&json!({
            "configOptions": [
                {
                    "type": "select", "id": "mode", "category": "mode", "currentValue": "research-preview",
                    "options": [
                        {"value": "default", "name": "Default"},
                        {"value": "acceptEdits", "name": "Accept edits"},
                        {"value": "research-preview", "name": "Research preview"}
                    ]
                },
                {
                    "type": "select", "id": "model", "category": "model", "currentValue": "gemini-4-neon",
                    "options": [
                        {"value": "gemini-4-neon", "name": "Gemini 4 Neon"}
                    ]
                },
                {
                    "type": "select", "id": "thought_level", "category": "thought_level", "currentValue": "high",
                    "options": [
                        {"value": "high", "name": "High"}
                    ]
                }
            ]
        }));
        assert_eq!(options.access(), None);
        assert_eq!(options.current_mode_id(), Some("research-preview"));
        assert_eq!(options.mode_values().len(), 3);
        assert_eq!(
            options.available_access(),
            [Access::Default, Access::AcceptEdits]
        );
        assert_eq!(
            options.set_access("s", Access::AcceptEdits),
            Some((
                "session/set_config_option",
                json!({"sessionId": "s", "configId": "mode", "value": "acceptEdits"}),
            ))
        );
        assert_eq!(options.capabilities().model, "gemini-4-neon");
        assert_eq!(options.effort().as_deref(), Some("high"));
    }

    #[test]
    fn bypass_and_yolo_mode_ids_map_to_access_yolo_in_config_and_legacy_modes() {
        for mode_id in [
            "yolo",
            "bypass",
            "bypass-permissions",
            "bypassPermissions",
            "bypass_permissions",
            "dangerously-skip-permissions",
        ] {
            let mut legacy = SessionOptions::default();
            legacy.apply(&json!({
                "modes": {
                    "currentModeId": "default",
                    "availableModes": [{"id": "default"}, {"id": mode_id}]
                }
            }));
            assert_eq!(legacy.access(), Some(Access::Default));
            assert_eq!(legacy.available_access(), [Access::Default, Access::Yolo]);
            assert_eq!(
                legacy.set_access("s", Access::Yolo),
                Some((
                    "session/set_mode",
                    json!({"sessionId": "s", "modeId": mode_id}),
                ))
            );
            legacy.confirm_legacy_access(Access::Yolo);
            assert_eq!(legacy.access(), Some(Access::Yolo));

            let mut config = SessionOptions::default();
            config.apply(&json!({
                "configOptions": [{
                    "type": "select",
                    "id": "mode",
                    "category": "mode",
                    "currentValue": mode_id,
                    "options": [
                        {"value": "default", "name": "Default"},
                        {"value": mode_id, "name": "Bypass"}
                    ]
                }]
            }));
            assert_eq!(config.access(), Some(Access::Yolo));
            assert_eq!(
                config.set_access("s", Access::Yolo),
                Some((
                    "session/set_config_option",
                    json!({"sessionId": "s", "configId": "mode", "value": mode_id}),
                ))
            );
        }
    }
}
