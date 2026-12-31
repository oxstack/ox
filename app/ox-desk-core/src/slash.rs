//! Resolve slash input against the installed protocol, feature flags and active model.
use serde_json::Value;
use std::{
    collections::{BTreeSet, HashMap},
    sync::Arc,
};

#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct Capabilities {
    pub methods: Arc<BTreeSet<String>>,
    pub goals: bool,
    pub session_commands: Option<Arc<std::collections::BTreeMap<String, String>>>,
    #[serde(skip)]
    pub fork_before_turn: bool,
    pub speed: bool,
    pub models: Arc<HashMap<String, crate::store::routes_thread::ModelInfo>>,
    pub catalog: Arc<HashMap<String, Vec<Tier>>>,
    pub model: String,
    pub tier: Option<String>,
    pub provider: String,
}

/// "claude-opus-5-5-20261101" becomes "Opus 5.5"; "gpt-6.2-sol" becomes "GPT 6.2 Sol". Ids that
/// are not hyphenated words are returned unchanged.
pub fn readable_model(id: &str) -> String {
    let id = id.rsplit('/').next().unwrap_or(id);
    let id = id.strip_prefix("claude-").unwrap_or(id);
    let mut words: Vec<String> = Vec::new();
    let mut version: Vec<&str> = Vec::new();
    let parts: Vec<&str> = id.split('-').filter(|p| !p.is_empty()).collect();
    if parts.len() < 2 && !id.contains('.') {
        return id.to_owned();
    }
    for part in parts {
        let digits = part.chars().all(|c| c.is_ascii_digit());
        if digits && part.len() >= 8 {
            continue; // A date stamp.
        }
        if digits || (part.contains('.') && part.chars().all(|c| c.is_ascii_digit() || c == '.')) {
            version.push(part);
            continue;
        }
        if !version.is_empty() {
            words.push(version.join("."));
            version.clear();
        }
        let mut chars = part.chars();
        let name = if part.eq_ignore_ascii_case("gpt") {
            "GPT".to_owned()
        } else {
            chars
                .next()
                .map(|c| c.to_uppercase().chain(chars).collect())
                .unwrap_or_default()
        };
        words.push(name);
    }
    if !version.is_empty() {
        words.push(version.join("."));
    }
    words.join(" ")
}

#[derive(Clone, Debug, serde::Deserialize, serde::Serialize)]
pub struct Tier {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
}

impl Capabilities {
    /// Look up a model's metadata by its advertised key, falling back to a model entry
    /// whose `resolved` model id matches (for example when Claude Code's symbolic `default`
    /// resolves to the active model id).
    pub fn model_info(&self, model: &str) -> Option<&crate::store::routes_thread::ModelInfo> {
        self.models.get(model).or_else(|| {
            self.models
                .values()
                .find(|info| info.resolved.as_deref() == Some(model))
        })
    }

    /// Claude can report the concrete model while the picker offers its
    /// symbolic `default` choice.
    pub fn is_current_model(&self, current: &str, id: &str) -> bool {
        id == current
            || (id == "default"
                && self
                    .models
                    .get(id)
                    .and_then(|model| model.resolved.as_deref())
                    .is_some_and(|resolved| resolved == current))
    }

    pub fn read_schema(&mut self, schema: &Value) {
        *Arc::make_mut(&mut self.methods) = schema["oneOf"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|v| {
                v.pointer("/properties/method/enum/0")?
                    .as_str()
                    .map(str::to_owned)
            })
            .collect();
        self.fork_before_turn = self.methods.contains("thread/fork")
            && schema
                .pointer("/definitions/ThreadForkParams/properties/beforeTurnId")
                .is_some();
        self.speed = self.methods.contains("thread/settings/update")
            && schema
                .pointer("/definitions/ThreadSettingsUpdateParams/properties/serviceTier")
                .is_some();
    }
    pub fn add_model(&mut self, model: crate::codex::commands::Model) {
        let id = model.model.unwrap_or(model.id);
        let rank = self.models.len() as u32;
        Arc::make_mut(&mut self.models).insert(
            id.clone(),
            crate::store::routes_thread::ModelInfo {
                label: model.display_name,
                efforts: model.supported_reasoning_efforts,
                default_effort: model.default_reasoning_effort,
                default_tier: model.default_service_tier.clone(),
                input_modalities: model.input_modalities,
                rank: Some(rank),
                is_default: model.is_default,
                resolved: None,
            },
        );
        if model.is_default {
            self.model.clone_from(&id);
            self.tier = model.default_service_tier;
        }
        let tiers = if model.service_tiers.is_empty() {
            model
                .additional_speed_tiers
                .into_iter()
                .map(|name| Tier {
                    id: name.clone(),
                    name,
                    description: String::new(),
                })
                .collect()
        } else {
            model.service_tiers
        };
        Arc::make_mut(&mut self.catalog).insert(id, tiers);
    }
    /// The default model's id and the human name the runtime gives it, when it reports one.
    pub fn default_model(&self) -> Option<&str> {
        self.models
            .iter()
            .find(|(_, m)| m.is_default)
            .map(|(id, _)| id.as_str())
            .or_else(|| self.models.contains_key("default").then_some("default"))
    }
    /// Human name for a model id: the runtime's display name, else a readable form of the id.
    /// Claude Code's symbolic `default` resolves to the model it currently maps to.
    pub fn model_name(&self, id: &str) -> String {
        let id = if id.is_empty() {
            self.model.as_str()
        } else {
            id
        };
        let resolved = |resolved: &str| {
            self.models
                .iter()
                .find(|(key, m)| {
                    key.as_str() != "default" && m.resolved.as_deref() == Some(resolved)
                })
                .map(|(_, m)| m.label.clone())
                .filter(|label| !label.is_empty())
                .unwrap_or_else(|| readable_model(resolved))
        };
        match self.models.get(id) {
            Some(info) if id == "default" => match info.resolved.as_deref() {
                Some(target) => resolved(target),
                None => id.to_owned(),
            },
            Some(info) if !info.label.is_empty() => info.label.clone(),
            Some(_) => readable_model(id),
            None if id == "default" => id.to_owned(),
            None => self
                .models
                .get("default")
                .and_then(|d| d.resolved.as_deref())
                .filter(|target| *target == id)
                .map_or_else(|| readable_model(id), resolved),
        }
    }
    /// `model_name`, marked when it is the runtime's default: Claude Code's symbolic
    /// `default` reads "Default · <resolved model>", any other default "<name> (default)".
    pub fn model_display(&self, id: &str) -> String {
        let id = if id.is_empty() {
            self.model.as_str()
        } else {
            id
        };
        let name = self.model_name(id);
        // Claude Code's symbolic `default` row runs whatever the stock process
        // resolves it to: say so, and name that model only when it reported one.
        let symbolic = id == "default"
            || self
                .models
                .get("default")
                .and_then(|d| d.resolved.as_deref())
                .is_some_and(|target| target == id);
        if symbolic {
            return if name == "default" {
                "Default".to_owned()
            } else {
                format!("Default · {name}")
            };
        }
        if self.models.get(id).is_some_and(|m| m.is_default) {
            format!("{name} (default)")
        } else {
            name
        }
    }
    pub fn tiers(&self) -> &[Tier] {
        self.catalog
            .get(&self.model)
            .map(Vec::as_slice)
            .unwrap_or_default()
    }
    pub fn supports_goal(&self) -> bool {
        self.goals
            && ["get", "set", "clear"]
                .iter()
                .all(|v| self.methods.contains(&format!("thread/goal/{v}")))
    }
    pub fn speed_choice(&self, name: &str) -> Result<Option<&str>, String> {
        if name.eq_ignore_ascii_case("default") {
            return Ok(None);
        }
        self.tiers()
            .iter()
            .find(|tier| tier.id.eq_ignore_ascii_case(name) || tier.name.eq_ignore_ascii_case(name))
            .map(|tier| Some(tier.id.as_str()))
            .ok_or_else(|| {
                format!(
                    "Codex does not offer “{name}” for {}. Type /speed to see available tiers.",
                    self.model
                )
            })
    }

    pub fn choices(&self) -> Vec<(String, String)> {
        if self.provider == crate::store::antigravity::PROVIDER {
            let mut rows: Vec<(String, String)> = vec![
                ("/new".into(), "Start a new session".into()),
                (
                    "/clear".into(),
                    "Start a new session with empty context".into(),
                ),
                ("/resume".into(), "Choose a saved session".into()),
                (
                    "/status".into(),
                    "Show this session’s billing route and model".into(),
                ),
            ];
            if let Some(commands) = &self.session_commands {
                for (cmd, hint) in commands.iter() {
                    if !rows.iter().any(|(existing, _)| existing == cmd) {
                        rows.push((cmd.clone(), hint.clone()));
                    }
                }
            }
            if !rows.iter().any(|(cmd, _)| cmd == "/terminal") {
                rows.push((
                    "/terminal".into(),
                    "Open this session in the stock Antigravity CLI".into(),
                ));
            }
            return rows;
        }
        if self.provider == crate::store::opencode::PROVIDER {
            return vec![
                ("/new".into(), "Start a new session".into()),
                (
                    "/clear".into(),
                    "Start a new session with empty context".into(),
                ),
                ("/resume".into(), "Choose a saved session".into()),
                (
                    "/status".into(),
                    "Show this session’s billing route and model".into(),
                ),
            ];
        }
        let mut rows = vec![
            ("/new", "Start a new session"),
            ("/clear", "Start a new session with empty context"),
            ("/resume", "Choose a saved session"),
            ("/status", "Show this session’s billing route and model"),
        ];
        if self.supports_goal() {
            rows.push(("/goal", "View or change this session’s goal"));
        }
        if self.session_commands.is_none()
            && matches!(
                self.provider.as_str(),
                crate::store::claude::SUBSCRIPTION_PROVIDER | crate::store::claude::API_PROVIDER
            )
        {
            // Submitting these cold discovers and verifies them with this session's client.
            rows.extend([
                ("/goal", "View or set the Claude session goal"),
                ("/effort", "View or change Claude’s effort"),
            ]);
        }
        if self.speed {
            rows.push(("/speed", "Choose the model’s service tier"));
        }
        if self.methods.contains("thread/compact/start") {
            rows.push(("/compact", "Compact this session’s context"));
        }
        if self.methods.contains("thread/name/set") {
            rows.push(("/rename", "Rename this session"));
        }
        rows.push(("/terminal", "Open this session in the stock terminal"));
        let mut result: Vec<_> = rows
            .into_iter()
            .map(|(cmd, hint)| (cmd.to_owned(), hint.to_owned()))
            .collect();
        if let Some(commands) = &self.session_commands {
            for (name, hint) in commands.iter() {
                if !result.iter().any(|(cmd, _)| cmd == name) {
                    result.push((name.clone(), hint.clone()));
                }
            }
        }
        result
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum NativeCommand {
    Goal(Goal),
    Speed(Option<String>),
    Status,
    Model(String),
    Compact,
    Rename(String),
}

impl NativeCommand {
    pub fn allowed_during_turn(&self) -> bool {
        matches!(
            self,
            Self::Status | Self::Model(_) | Self::Speed(_) | Self::Goal(_)
        )
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Goal {
    Show,
    Set(String),
    Pause,
    Resume,
    Clear,
}

#[derive(Debug, PartialEq)]
pub enum Action {
    Native(NativeCommand),
    New,
    Resume,
    Terminal,
    SessionCommand,
    DiscoverClaudeCommand,
    Hint(String),
}

impl Action {
    pub fn starts_thread(&self) -> bool {
        matches!(
            self,
            Self::SessionCommand
                | Self::DiscoverClaudeCommand
                | Self::Native(NativeCommand::Goal(Goal::Set(_)) | NativeCommand::Speed(Some(_)))
        )
    }
}
pub(crate) fn possible_claude_command(name: &str) -> bool {
    !(name.is_empty()
        || name.starts_with('_')
        || name.chars().any(|c| c.is_whitespace() || c.is_control())
        || matches!(
            name,
            "model"
                | "workflow-launch-exec"
                | "speed"
                | "clear"
                | "terminal"
                | "new"
                | "resume"
                | "status"
        ))
}

pub fn parse(text: &str, caps: &Capabilities) -> Option<Action> {
    let text = text.trim();
    text.strip_prefix('/')?;
    let (command, args) = text.split_once(char::is_whitespace).unwrap_or((text, ""));
    let args = args.trim();
    Some(match (command, args) {
        ("/terminal", "") => Action::Terminal,
        (command, _)
            if caps
                .session_commands
                .as_ref()
                .is_some_and(|commands| commands.contains_key(command)) =>
        {
            Action::SessionCommand
        }
        // A leading path with another slash is ordinary input unless the
        // runtime advertised that exact word as a command.
        (word, _) if word[1..].contains('/') => return None,
        ("/", "") => Action::Hint("Choose a command below.".into()),
        ("/model", model) if !model.is_empty() => {
            Action::Native(NativeCommand::Model(model.into()))
        }
        ("/new" | "/clear", "") => Action::New,
        ("/resume", "") => Action::Resume,
        ("/status", "") => Action::Native(NativeCommand::Status),
        ("/compact", "") if caps.methods.contains("thread/compact/start") => {
            Action::Native(NativeCommand::Compact)
        }
        ("/rename", name) if caps.methods.contains("thread/name/set") => {
            if name.is_empty() {
                Action::Hint("Enter /rename followed by the new session name.".into())
            } else {
                Action::Native(NativeCommand::Rename(name.into()))
            }
        }
        ("/speed", s) if caps.speed => {
            if s.is_empty() {
                Action::Native(NativeCommand::Speed(None))
            } else if let Err(err) = caps.speed_choice(s) {
                Action::Hint(err)
            } else {
                Action::Native(NativeCommand::Speed(Some(s.into())))
            }
        }
        ("/goal", arg) if caps.supports_goal() => {
            let goal = match arg {
                "" => Goal::Show,
                "pause" => Goal::Pause,
                "resume" => Goal::Resume,
                "clear" => Goal::Clear,
                "edit" => {
                    return Some(Action::Hint(
                        "Use /goal edit followed by the revised objective.".into(),
                    ));
                }
                text => {
                    let objective = text.strip_prefix("edit ").unwrap_or(text).trim();
                    if objective.chars().count() > 4000 {
                        return Some(Action::Hint(
                            "Codex goals can contain up to 4,000 characters.".into(),
                        ));
                    }
                    Goal::Set(objective.into())
                }
            };
            Action::Native(NativeCommand::Goal(goal))
        }
        _ => Action::Terminal,
    })
}

/// Items in the composer's command menu are derived from the discovered methods,
/// enabled features and the model applied to this particular thread.
pub fn completions(text: &str, caps: &Capabilities) -> Vec<(String, String)> {
    let word = text.trim_start();
    if word.trim_end() == "/speed" && caps.speed {
        let mut rows = vec![
            ("/speed".into(), "thread/settings/update".into()),
            ("/speed default".into(), "thread/settings/update".into()),
        ];
        rows.extend(caps.tiers().iter().map(|t| {
            (
                format!("/speed {}", t.id),
                format!("{} · thread/settings/update", t.name),
            )
        }));
        return rows;
    }
    if word.trim_end() == "/goal" && caps.supports_goal() {
        return [
            ("/goal", "thread/goal/get"),
            ("/goal pause", "thread/goal/set"),
            ("/goal resume", "thread/goal/set"),
            ("/goal clear", "thread/goal/clear"),
        ]
        .map(|(text, method)| (text.into(), method.into()))
        .to_vec();
    }
    caps.choices()
        .into_iter()
        .chain(std::iter::once((
            "/model".into(),
            "Choose the session model".into(),
        )))
        .filter(|(name, _)| name.starts_with(word))
        .map(|(name, hint)| {
            let method = match name.as_str() {
                "/goal" if caps.supports_goal() => "thread/goal/get",
                "/rename" if caps.methods.contains("thread/name/set") => "thread/name/set",
                "/speed" => "thread/settings/update",
                "/compact" if caps.methods.contains("thread/compact/start") => {
                    "thread/compact/start"
                }
                "/resume" => "thread/list",
                _ => &hint,
            };
            (name, method.into())
        })
        .collect()
}

/// One row of a composer's command list: the exact text a tap inserts and a
/// label a person reads. The label never carries a protocol method name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Suggestion {
    pub command: String,
    pub label: String,
}

/// Command rows for a surface that inserts the exact text into its own composer
/// and runs it itself. `actionable` decides whether this client can carry a row
/// out, so the phone's store keeps its own gates (a Claude command that must
/// first be discovered is actionable even before its capabilities are known).
///
/// The list stays empty unless the draft is a single line that begins with a
/// slash. A single row that already equals the draft is dropped too: tapping it
/// would change nothing, and submitting the draft runs it.
pub fn suggestions(
    text: &str,
    caps: &Capabilities,
    actionable: impl Fn(&str) -> bool,
) -> Vec<Suggestion> {
    let draft = text.trim();
    if !draft.starts_with('/') || draft.contains('\n') {
        return Vec::new();
    }
    let mut rows: Vec<Suggestion> = Vec::new();
    for (command, hint) in completions(text, caps) {
        if !actionable(&command) || rows.iter().any(|row| row.command == command) {
            continue;
        }
        rows.push(Suggestion {
            label: suggestion_label(&command, &hint, caps),
            command,
        });
    }
    if rows.len() == 1 && rows[0].command == draft {
        rows.clear();
    }
    rows
}

/// A completion hint is sometimes the JSON-RPC method that will run, which is an
/// identifier rather than something to read. Static rows name their action; a
/// session command keeps the description the runtime supplied.
fn suggestion_label(command: &str, hint: &str, caps: &Capabilities) -> String {
    let (name, argument) = command.split_once(' ').unwrap_or((command, ""));
    let label = match (name, argument) {
        ("/new", _) => "Start a new conversation",
        ("/clear", _) => "Start a new conversation with empty context",
        ("/resume", _) => "Choose a saved conversation",
        ("/status", _) => "Show this session’s billing route and model",
        ("/model", _) => "Choose the session model",
        ("/compact", _) => "Compact this session’s context",
        ("/rename", _) => "Rename this session",
        ("/goal", "") => "View or change this session’s goal",
        ("/goal", "pause") => "Pause this session’s goal",
        ("/goal", "resume") => "Resume this session’s goal",
        ("/goal", "clear") => "Clear this session’s goal",
        ("/goal", _) => "Set this session’s goal",
        ("/speed", "") => "Choose the model’s service tier",
        ("/speed", "default") => "Use the default service tier",
        ("/speed", tier) => caps
            .tiers()
            .iter()
            .find(|choice| choice.id == tier || choice.name == tier)
            .map_or("Choose the model’s service tier", |choice| &choice.name),
        _ if looks_like_method(hint) => "Run this command in this session",
        _ => hint,
    };
    label.to_owned()
}

fn looks_like_method(hint: &str) -> bool {
    !hint.is_empty() && !hint.chars().any(char::is_whitespace) && hint.contains('/')
}

#[cfg(test)]
mod tests {
    #[test]
    fn model_names_come_from_the_runtime_then_the_id() {
        use crate::store::routes_thread::ModelInfo;
        let mut caps = Capabilities::default();
        let models = std::sync::Arc::make_mut(&mut caps.models);
        models.insert(
            "default".into(),
            ModelInfo {
                label: "Default (recommended)".into(),
                is_default: true,
                resolved: Some("claude-opus-5-5-20261101".into()),
                ..Default::default()
            },
        );
        models.insert(
            "sonnet".into(),
            ModelInfo {
                label: "Sonnet 5".into(),
                ..Default::default()
            },
        );
        assert_eq!(caps.model_display("default"), "Default · Opus 5.5");
        assert_eq!(
            caps.model_display("claude-opus-5-5-20261101"),
            "Default · Opus 5.5"
        );
        assert_eq!(caps.model_display("sonnet"), "Sonnet 5");
        assert!(caps.is_current_model("default", "default"));
        assert!(caps.is_current_model("claude-opus-5-5-20261101", "default"));
        assert!(caps.is_current_model("sonnet", "sonnet"));
        assert!(!caps.is_current_model("sonnet", "default"));
        assert!(!caps.is_current_model("claude-opus-5-5-20261101", "sonnet"));
        assert_eq!(readable_model("claude-fable-5-2"), "Fable 5.2");
        assert_eq!(readable_model("opencode/gpt-6.2-sol"), "GPT 6.2 Sol");
        assert_eq!(readable_model("o3"), "o3");
        let mut unresolved = Capabilities::default();
        std::sync::Arc::make_mut(&mut unresolved.models)
            .insert("default".into(), ModelInfo::default());
        assert_eq!(unresolved.model_display("default"), "Default");
        assert!(!unresolved.is_current_model("claude-opus-5-5-20261101", "default"));
    }

    use super::*;
    use serde_json::json;

    #[test]
    fn additional_commands_always_stay_out_of_inference() {
        let caps = Capabilities::default();
        for value in [
            "/a-future-command",
            "/goal build",
            "/compact",
            "/speed fast",
            "/new named",
        ] {
            assert_eq!(parse(value, &caps), Some(Action::Terminal), "{value}");
        }
        assert_eq!(parse("review /tmp", &caps), None);
        assert_eq!(parse("/new", &caps), Some(Action::New));
    }

    #[test]
    fn absolute_paths_are_messages_and_advertised_namespaced_commands_stay_commands() {
        let mut caps = Capabilities::default();
        assert_eq!(parse("  /var/log/ox.log is missing", &caps), None);
        assert_eq!(parse("/tmp/\nShow both files", &caps), None);
        assert_eq!(parse("/login", &caps), Some(Action::Terminal));
        caps.session_commands = Some(Arc::new(
            [("/project/check".into(), "Check project".into())].into(),
        ));
        assert_eq!(
            parse("/project/check all", &caps),
            Some(Action::SessionCommand)
        );
    }

    #[test]
    fn native_actions_follow_methods_feature_state_and_model_tiers() {
        let mut caps = Capabilities::default();
        let methods = [
            "thread/goal/set",
            "thread/goal/get",
            "thread/goal/clear",
            "thread/settings/update",
        ];
        let schema = json!({"oneOf": methods.map(|m|json!({"properties":{"method":{"enum":[m]}}})),
            "definitions":{"ThreadSettingsUpdateParams":{"properties":{"serviceTier":{}}}}});
        caps.read_schema(&schema);
        assert_eq!(parse("/goal", &caps), Some(Action::Terminal));
        caps.goals = true;
        assert_eq!(
            parse("/goal edit Build v2", &caps),
            Some(Action::Native(NativeCommand::Goal(Goal::Set(
                "Build v2".into()
            ))))
        );
        assert_eq!(
            parse("/goal clear", &caps),
            Some(Action::Native(NativeCommand::Goal(Goal::Clear)))
        );
        Arc::make_mut(&mut caps.catalog).insert(
            "model-a".into(),
            vec![Tier {
                id: "priority".into(),
                name: "Fast".into(),
                description: "2x speed".into(),
            }],
        );
        caps.model = "model-a".into();
        assert_eq!(caps.speed_choice("fast"), Ok(Some("priority")));
        assert_eq!(caps.speed_choice("default"), Ok(None));
        caps.model = "model-b".into();
        assert!(matches!(parse("/speed fast", &caps), Some(Action::Hint(_))));
    }

    /// The phone runs commands itself: `/terminal` belongs to the desktop and a
    /// bare `/model` is not a complete action, so neither is offered.
    fn phone_runnable(caps: &Capabilities) -> impl Fn(&str) -> bool + '_ {
        move |command: &str| match parse(command, caps) {
            Some(Action::Terminal) => command
                .split_whitespace()
                .next()
                .and_then(|name| name.strip_prefix('/'))
                .is_some_and(possible_claude_command),
            Some(Action::Hint(_)) | None => false,
            Some(_) => true,
        }
    }

    #[test]
    fn suggestions_keep_gates_and_never_show_protocol_methods() {
        let mut caps = Capabilities::default();
        let methods = [
            "thread/goal/set",
            "thread/goal/get",
            "thread/goal/clear",
            "thread/settings/update",
            "thread/compact/start",
            "thread/name/set",
        ];
        caps.read_schema(
            &json!({"oneOf": methods.map(|m|json!({"properties":{"method":{"enum":[m]}}})),
            "definitions":{"ThreadSettingsUpdateParams":{"properties":{"serviceTier":{}}}}}),
        );
        caps.goals = true;
        caps.speed = true;
        Arc::make_mut(&mut caps.catalog).insert(
            "model-a".into(),
            vec![Tier {
                id: "priority".into(),
                name: "Fast".into(),
                description: "2x speed".into(),
            }],
        );
        caps.model = "model-a".into();
        let rows = suggestions("/", &caps, phone_runnable(&caps));
        let commands: Vec<&str> = rows.iter().map(|row| row.command.as_str()).collect();
        assert!(commands.contains(&"/new"));
        assert!(commands.contains(&"/goal"));
        assert!(commands.contains(&"/compact"));
        assert!(commands.contains(&"/speed"));
        assert!(!commands.contains(&"/terminal"));
        assert!(!commands.contains(&"/model"));
        let tiers = suggestions("/speed", &caps, phone_runnable(&caps));
        for row in rows.iter().chain(&tiers) {
            assert!(
                !looks_like_method(&row.label),
                "{} exposes a protocol method: {}",
                row.command,
                row.label
            );
            assert!(!row.label.trim().is_empty(), "{} has no label", row.command);
        }
        assert_eq!(
            tiers
                .iter()
                .find(|row| row.command == "/speed priority")
                .map(|row| row.label.as_str()),
            Some("Fast")
        );
    }

    #[test]
    fn suggestions_need_a_single_line_slash_draft() {
        let caps = Capabilities::default();
        let runnable = phone_runnable(&caps);
        assert!(suggestions("hello", &caps, runnable).is_empty());
        assert!(suggestions("  ", &caps, phone_runnable(&caps)).is_empty());
        assert!(
            suggestions(
                "/new\nand then a normal prompt",
                &caps,
                phone_runnable(&caps)
            )
            .is_empty()
        );
        let rows = suggestions("  /ne", &caps, phone_runnable(&caps));
        assert_eq!(
            rows,
            vec![Suggestion {
                command: "/new".into(),
                label: "Start a new conversation".into(),
            }]
        );
    }

    #[test]
    fn a_single_completed_row_is_not_offered() {
        let caps = Capabilities::default();
        // `/new` is complete: the draft already says what a tap would insert.
        assert!(suggestions("/new", &caps, phone_runnable(&caps)).is_empty());
        assert!(suggestions("/ne", &caps, phone_runnable(&caps)).len() == 1);
    }

    #[test]
    fn cold_claude_commands_are_runnable_before_discovery() {
        let caps = Capabilities {
            provider: crate::store::claude::API_PROVIDER.into(),
            ..Default::default()
        };
        let rows = suggestions("/eff", &caps, phone_runnable(&caps));
        assert_eq!(
            rows,
            vec![Suggestion {
                command: "/effort".into(),
                label: "View or change Claude’s effort".into(),
            }]
        );
    }

    #[test]
    fn model_info_prefers_exact_key_and_falls_back_to_resolved_model() {
        use crate::store::routes_thread::{Effort, ModelInfo};
        let mut caps = Capabilities::default();
        let models = Arc::make_mut(&mut caps.models);
        models.insert(
            "default".into(),
            ModelInfo {
                label: "Default".into(),
                resolved: Some("claude-opus-5-5".into()),
                efforts: vec![Effort {
                    reasoning_effort: "high".into(),
                    description: "High".into(),
                }],
                ..Default::default()
            },
        );
        models.insert(
            "haiku".into(),
            ModelInfo {
                label: "Haiku".into(),
                ..Default::default()
            },
        );
        assert_eq!(caps.model_info("default").map(|m| m.efforts.len()), Some(1));
        assert_eq!(
            caps.model_info("claude-opus-5-5").map(|m| m.efforts.len()),
            Some(1),
            "resolved model id must fall back to the symbolic default entry"
        );
        assert_eq!(caps.model_info("haiku").map(|m| m.efforts.len()), Some(0));
        assert!(caps.model_info("unknown").is_none());
    }

    #[test]
    fn choices_cover_antigravity_and_opencode_without_dead_terminal() {
        let agy = Capabilities {
            provider: crate::store::antigravity::PROVIDER.into(),
            session_commands: Some(Arc::new([("/plan".into(), "Create a plan".into())].into())),
            ..Default::default()
        };
        let agy_choices = agy.choices();
        let agy_cmds: Vec<&str> = agy_choices.iter().map(|(c, _)| c.as_str()).collect();
        for expected in ["/new", "/clear", "/resume", "/status", "/plan", "/terminal"] {
            assert!(
                agy_cmds.contains(&expected),
                "Antigravity choices missing {expected}: {agy_cmds:?}"
            );
        }

        let oc = Capabilities {
            provider: crate::store::opencode::PROVIDER.into(),
            ..Default::default()
        };
        let oc_choices = oc.choices();
        let oc_cmds: Vec<&str> = oc_choices.iter().map(|(c, _)| c.as_str()).collect();
        assert_eq!(oc_cmds, ["/new", "/clear", "/resume", "/status"]);
        assert!(!oc_cmds.contains(&"/terminal"));
    }
}
