//! Host-owned routine definitions, trigger requests and execution history.
use crate::runtime::{Access, Route};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{collections::BTreeMap, path::PathBuf};

pub const CAPABILITY: &str = "routines";
pub const ROUTINE_GATES_CAPABILITY: &str = "routine_gates";
pub const DEFAULT_GATE_TIMEOUT_SECONDS: u64 = 60;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct RoutineRoute {
    pub route: Route,
    pub access: Access,
    #[serde(default)]
    pub model: Option<String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum RoutineCheckout {
    #[default]
    Folder,
    Worktree,
}

impl RoutineCheckout {
    pub fn is_folder(&self) -> bool {
        *self == Self::Folder
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct RoutineStep {
    pub name: String,
    pub route: Option<Route>,
    pub host: Option<String>,
    pub placement: Option<String>,
    #[serde(default)]
    pub after: Vec<String>,
    pub instructions: String,
    pub access: Option<Access>,
    pub gate_command: Option<String>,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct RoutineDefinition {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub steps: Vec<RoutineStep>,
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub revision: u64,
    pub title: String,
    pub instructions: String,
    #[serde(default = "enabled")]
    pub enabled: bool,
    #[serde(default)]
    pub archived: bool,
    #[serde(default)]
    pub owner: String,
    pub project: Option<String>,
    pub folder: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "RoutineCheckout::is_folder")]
    pub checkout: RoutineCheckout,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gate_command: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gate_timeout_seconds: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gate_authorized_by: Option<String>,
    pub schedule: Option<RoutineSchedule>,
    pub event: Option<RoutineSubscription>,
    pub primary: RoutineRoute,
    pub backup: Option<RoutineRoute>,
    #[serde(default)]
    pub continuing: bool,
    #[serde(default)]
    pub updated_at: i64,
    #[serde(default)]
    pub updated_by: String,
}

fn enabled() -> bool {
    true
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct RoutineSchedule {
    pub timezone: String,
    #[serde(default)]
    pub skip_missed: bool,
    pub time: RoutineTime,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RoutineTime {
    Interval {
        hours: u32,
    },
    Once {
        date: String,
        hour: u8,
        minute: u8,
    },
    Daily {
        hour: u8,
        minute: u8,
    },
    Weekly {
        weekdays: Vec<u8>,
        hour: u8,
        minute: u8,
    },
}

/// Short weekday names, Monday first, as `RoutineTime::Weekly` numbers them.
pub const WEEKDAYS: [&str; 7] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];

/// The zone an editor shows for a schedule: the stored one for a clock time,
/// and `device`, the reader's own, for a new routine or one that repeats by the
/// hour. UTC when the device does not name its zone.
pub fn editor_timezone(schedule: Option<&RoutineSchedule>, device: Option<String>) -> String {
    schedule
        .filter(|schedule| !matches!(schedule.time, RoutineTime::Interval { .. }))
        .map(|schedule| schedule.timezone.clone())
        .or(device.filter(|zone| !zone.trim().is_empty()))
        .unwrap_or_else(|| "UTC".into())
}

impl RoutineSchedule {
    /// When it runs, in words: "Weekdays at 09:00 Europe/Oslo". A clock time
    /// always names its zone, because the reader may be in another one.
    pub fn summary(&self) -> String {
        let at = |day: &str, hour: &u8, minute: &u8| {
            format!("{day} at {hour:02}:{minute:02} {}", self.timezone)
        };
        match &self.time {
            RoutineTime::Interval { hours: 1 } => "Every hour".into(),
            RoutineTime::Interval { hours } => format!("Every {hours} hours"),
            RoutineTime::Once { date, hour, minute } => at(date, hour, minute),
            RoutineTime::Daily { hour, minute } => at("Every day", hour, minute),
            RoutineTime::Weekly {
                weekdays,
                hour,
                minute,
            } => at(&weekdays_label(weekdays), hour, minute),
        }
    }
}

fn weekdays_label(weekdays: &[u8]) -> String {
    let on = |day: usize| weekdays.contains(&(day as u8 + 1));
    let days: Vec<_> = (0..WEEKDAYS.len()).filter(|day| on(*day)).collect();
    match days.as_slice() {
        [0, 1, 2, 3, 4, 5, 6] => "Every day".into(),
        [0, 1, 2, 3, 4] => "Weekdays".into(),
        [5, 6] => "Weekends".into(),
        [] => "Weekly".into(),
        days => days
            .iter()
            .map(|day| WEEKDAYS[*day])
            .collect::<Vec<_>>()
            .join(", "),
    }
}

impl RoutineStep {
    pub fn resolved_access(&self, primary: &RoutineRoute) -> Access {
        self.access.unwrap_or_else(|| {
            let runtime = self.route.as_ref().unwrap_or(&primary.route).runtime;
            if runtime == primary.route.runtime {
                primary.access
            } else {
                crate::modes::Level::of(primary.route.runtime, primary.access)
                    .map(|level| level.preset(runtime))
                    .unwrap_or(primary.access)
            }
        })
    }
}

impl RoutineDefinition {
    /// Everything that starts it, the same on Desktop and on the phone.
    pub fn trigger(&self) -> String {
        let calendar = self.schedule.as_ref().map(RoutineSchedule::summary);
        let event = self
            .event
            .as_ref()
            .map(|event| format!("{} / {}", event.source, event.name));
        match (calendar, event) {
            (Some(calendar), Some(event)) => format!("{calendar} · {event}"),
            (Some(trigger), None) | (None, Some(trigger)) => trigger,
            (None, None) => "Run on demand".into(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct RoutineSubscription {
    pub source: String,
    pub name: String,
    #[serde(default)]
    pub matches: BTreeMap<String, Value>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct RoutineEvent {
    pub source: String,
    pub name: String,
    pub id: String,
    pub project: Option<String>,
    #[serde(default)]
    pub payload: Value,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum RoutineRequest {
    List { project: Option<String> },
    Get { routine: String },
    Save { definition: Box<RoutineDefinition> },
    Run { routine: String },
    Cancel { run: String },
    Recover { run: String },
    Preview { schedule: RoutineSchedule },
    Emit { event: RoutineEvent },
    GithubWebhook { request: GithubWebhookRequest },
}

pub const GITHUB_WEBHOOK_CAPABILITY: &str = "routine_github_webhook";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum GithubWebhookRequest {
    Configure {
        project: String,
        repository: String,
        secret: GithubWebhookSecret,
    },
    Disable {
        project: String,
    },
    Delivery {
        project: String,
        delivery: GithubDelivery,
    },
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(transparent)]
pub struct GithubWebhookSecret(pub String);

impl std::fmt::Debug for GithubWebhookSecret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("[redacted]")
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct GithubDelivery {
    pub signature: String,
    pub name: String,
    pub id: String,
    pub body: String,
}

// Deliveries can contain private GitHub content. Avoid printing request bodies.
impl std::fmt::Debug for GithubDelivery {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GithubDelivery").finish_non_exhaustive()
    }
}

impl RoutineRequest {
    pub fn uses_interval(&self) -> bool {
        match self {
            Self::Preview { schedule } => schedule.is_interval(),
            Self::Save { definition } => definition
                .schedule
                .as_ref()
                .is_some_and(RoutineSchedule::is_interval),
            _ => false,
        }
    }

    pub fn uses_steps(&self) -> bool {
        matches!(self,Self::Save{definition} if !definition.steps.is_empty())
    }
    pub fn uses_gates_or_worktree(&self) -> bool {
        match self {
            Self::Save { definition } => {
                definition.has_step_gate()
                    || definition.checkout == RoutineCheckout::Worktree
                    || definition
                        .gate_command
                        .as_deref()
                        .is_some_and(|cmd| !cmd.trim().is_empty())
                    || definition.gate_timeout_seconds.is_some()
            }
            _ => false,
        }
    }
}

impl RoutineSchedule {
    fn is_interval(&self) -> bool {
        matches!(self.time, RoutineTime::Interval { .. })
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(default)]
pub struct RoutineResponse {
    pub owner: String,
    pub refreshed_at: i64,
    pub definitions: Vec<RoutineDefinition>,
    pub runs: Vec<RoutineRun>,
    pub next: Vec<i64>,
    pub next_by_routine: BTreeMap<String, i64>,
    pub error: Option<String>,
}

impl RoutineResponse {
    pub fn omit_unsupported_routes(&mut self, version: u32) {
        let supports =
            |route: &RoutineRoute| crate::host_protocol::supports_route(version, &route.route);
        self.definitions.retain(|definition| {
            if definition.execution_routes().all(|route| supports(&route)) {
                return true;
            }
            self.runs.retain(|run| run.routine != definition.id);
            self.next_by_routine.remove(&definition.id);
            false
        });
        self.runs
            .retain(|run| run.attempts.iter().all(|attempt| supports(&attempt.route)));
    }

    /// Older clients cannot decode interval definitions. Keep the rest of the
    /// response available, and remove related history and calendar previews.
    pub fn omit_intervals(&mut self) {
        self.definitions.retain(|definition| {
            if !definition
                .schedule
                .as_ref()
                .is_some_and(RoutineSchedule::is_interval)
            {
                return true;
            }
            self.runs.retain(|run| run.routine != definition.id);
            self.next_by_routine.remove(&definition.id);
            false
        });
    }

    /// Project definitions and runs for clients that have not negotiated
    /// [`ROUTINE_GATES_CAPABILITY`], stripping `gate_command`/`checkout` and
    /// mapping `SkippedByGate` to `Cancelled` so legacy v12 deserializers never fail.
    pub fn project_for_legacy_gates(&mut self) {
        for definition in &mut self.definitions {
            definition.checkout = RoutineCheckout::Folder;
            definition.gate_command = None;
            definition.gate_timeout_seconds = None;
            definition.gate_authorized_by = None;
        }
        for run in &mut self.runs {
            run.gate_exit_code = None;
            if run.status == RoutineStatus::SkippedByGate {
                run.status = RoutineStatus::Cancelled;
                if run.error.is_none() {
                    run.error = Some("Skipped by gate command.".into());
                }
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct RoutineRun {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub step_results: Vec<StepResult>,
    pub id: String,
    pub routine: String,
    pub revision: u64,
    pub occurrence: String,
    pub scheduled_at: i64,
    pub event: Option<RoutineEvent>,
    pub status: RoutineStatus,
    pub thread: Option<String>,
    pub folder: Option<PathBuf>,
    pub attempts: Vec<RoutineAttempt>,
    pub error: Option<String>,
    #[serde(default)]
    pub output: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gate_exit_code: Option<i32>,
    #[serde(default)]
    pub previous_thread: Option<String>,
    #[serde(default)]
    pub can_recover: bool,
    #[serde(default)]
    pub recovered_from: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum RoutineStatus {
    Queued,
    Starting,
    Running,
    Waiting,
    Completed,
    SkippedByGate,
    Failed,
    Cancelled,
    Interrupted,
}

impl RoutineStatus {
    pub fn terminal(self) -> bool {
        matches!(
            self,
            Self::Completed
                | Self::SkippedByGate
                | Self::Failed
                | Self::Cancelled
                | Self::Interrupted
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct RoutineAttempt {
    pub dispatch: String,
    pub route: RoutineRoute,
    pub started_at: i64,
    #[serde(default)]
    pub submitted_at: Option<i64>,
    pub thread: Option<String>,
    pub actual_model: Option<String>,
    pub reason: Option<String>,
}

/// Build a typed manual `RoutineRequest::Emit` from operator form fields.
pub fn manual_event(
    source: &str,
    name: &str,
    event_id: &str,
    fallback_id: &str,
    project: Option<String>,
    payload_raw: &str,
) -> Result<RoutineRequest, String> {
    let source = source.trim();
    if source.is_empty() {
        return Err("Enter an event source.".into());
    }
    if source == "github" {
        return Err("GitHub events require a verified workspace webhook delivery.".into());
    }
    if source == "ox.worker" {
        return Err("OX publishes worker events from its own worker ledger.".into());
    }
    let name = name.trim();
    if name.is_empty() {
        return Err("Enter an event name.".into());
    }
    let id = event_id.trim();
    let id = if id.is_empty() {
        fallback_id.to_owned()
    } else {
        id.to_owned()
    };
    let payload_trimmed = payload_raw.trim();
    let payload: Value = if payload_trimmed.is_empty() {
        serde_json::json!({})
    } else {
        serde_json::from_str(payload_trimmed)
            .map_err(|_| "Payload must be valid JSON.".to_owned())?
    };
    Ok(RoutineRequest::Emit {
        event: RoutineEvent {
            source: source.to_owned(),
            name: name.to_owned(),
            id,
            project,
            payload,
        },
    })
}

/// Build a typed `RoutineRequest::GithubWebhook` configure request from operator form fields.
pub fn github_webhook_configure(
    project: Option<&str>,
    repository: &str,
    secret: &str,
) -> Result<RoutineRequest, String> {
    let project = project
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .ok_or_else(|| "Choose a registered project for the GitHub webhook.".to_owned())?;
    let repository = repository.trim();
    let Some((owner, repo)) = repository.split_once('/') else {
        return Err("Enter the GitHub repository as OWNER/REPO.".into());
    };
    if ![owner, repo].into_iter().all(|part| {
        !part.is_empty()
            && part
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c))
    }) {
        return Err("Enter the GitHub repository as OWNER/REPO.".into());
    }
    if secret.is_empty() {
        return Err("Enter the webhook signing secret.".into());
    }
    Ok(RoutineRequest::GithubWebhook {
        request: GithubWebhookRequest::Configure {
            project: project.to_owned(),
            repository: repository.to_owned(),
            secret: GithubWebhookSecret(secret.to_owned()),
        },
    })
}

/// Build a typed `RoutineRequest::GithubWebhook` disable request for a registered project.
pub fn github_webhook_disable(project: Option<&str>) -> Result<RoutineRequest, String> {
    let project = project
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .ok_or_else(|| "Choose a registered project to disable its GitHub webhook.".to_owned())?;
    Ok(RoutineRequest::GithubWebhook {
        request: GithubWebhookRequest::Disable {
            project: project.to_owned(),
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manual_event_validates_source_name_and_json_payload() {
        let req = manual_event(
            " workspace-monitor ",
            " memory.high ",
            "",
            "manual-123",
            Some("proj-1".into()),
            r#"{"used_mib": 4096}"#,
        )
        .unwrap();
        match req {
            RoutineRequest::Emit { event } => {
                assert_eq!(event.source, "workspace-monitor");
                assert_eq!(event.name, "memory.high");
                assert_eq!(event.id, "manual-123");
                assert_eq!(event.project.as_deref(), Some("proj-1"));
                assert_eq!(event.payload, serde_json::json!({"used_mib": 4096}));
            }
            other => panic!("unexpected request: {other:?}"),
        }

        let blank_payload = manual_event("ci", "done", "evt-1", "fallback", None, "  ").unwrap();
        match blank_payload {
            RoutineRequest::Emit { event } => {
                assert_eq!(event.id, "evt-1");
                assert_eq!(event.payload, serde_json::json!({}));
            }
            other => panic!("unexpected request: {other:?}"),
        }

        assert!(manual_event("", "done", "", "f", None, "").is_err());
        assert!(manual_event("github", "check_run", "", "f", None, "").is_err());
        assert!(manual_event("ox.worker", "done", "", "f", None, "").is_err());
        assert!(manual_event("ci", "", "", "f", None, "").is_err());
        assert!(manual_event("ci", "done", "", "f", None, "{bad").is_err());
    }

    fn schedule(time: RoutineTime) -> RoutineSchedule {
        RoutineSchedule {
            timezone: "Asia/Tokyo".into(),
            skip_missed: false,
            time,
        }
    }

    #[test]
    fn a_trigger_names_its_days_its_time_and_its_zone() {
        let weekly = |weekdays: &[u8]| {
            schedule(RoutineTime::Weekly {
                weekdays: weekdays.to_vec(),
                hour: 9,
                minute: 5,
            })
            .summary()
        };
        assert_eq!(weekly(&[1, 2, 3, 4, 5]), "Weekdays at 09:05 Asia/Tokyo");
        assert_eq!(weekly(&[7, 6]), "Weekends at 09:05 Asia/Tokyo");
        assert_eq!(weekly(&[4, 1]), "Mon, Thu at 09:05 Asia/Tokyo");
        assert_eq!(
            weekly(&[1, 2, 3, 4, 5, 6, 7]),
            schedule(RoutineTime::Daily { hour: 9, minute: 5 }).summary()
        );
        // A one-time run is nothing without its date.
        assert_eq!(
            schedule(RoutineTime::Once {
                date: "2026-12-24".into(),
                hour: 18,
                minute: 0,
            })
            .summary(),
            "2026-12-24 at 18:00 Asia/Tokyo"
        );
        assert_eq!(
            schedule(RoutineTime::Interval { hours: 6 }).summary(),
            "Every 6 hours"
        );
    }

    #[test]
    fn an_editor_keeps_a_stored_zone_and_starts_new_clocks_in_this_devices() {
        let daily = schedule(RoutineTime::Daily { hour: 9, minute: 0 });
        let device = || Some("Europe/Oslo".to_owned());
        assert_eq!(editor_timezone(Some(&daily), device()), "Asia/Tokyo");
        assert_eq!(editor_timezone(None, device()), "Europe/Oslo");
        assert_eq!(editor_timezone(None, None), "UTC");
        assert_eq!(editor_timezone(None, Some(" ".into())), "UTC");
        // An hourly routine stores a zone nobody chose.
        let hourly = schedule(RoutineTime::Interval { hours: 1 });
        assert_eq!(editor_timezone(Some(&hourly), device()), "Europe/Oslo");
    }

    #[test]
    fn github_webhook_builders_validate_project_repo_and_secret() {
        let req = github_webhook_configure(Some("proj-1"), "oxstack/ox", "top-secret").unwrap();
        assert_eq!(
            req,
            RoutineRequest::GithubWebhook {
                request: GithubWebhookRequest::Configure {
                    project: "proj-1".into(),
                    repository: "oxstack/ox".into(),
                    secret: GithubWebhookSecret("top-secret".into()),
                }
            }
        );
        assert!(github_webhook_configure(None, "oxstack/ox", "s").is_err());
        assert!(github_webhook_configure(Some("proj-1"), "invalid", "s").is_err());
        assert!(github_webhook_configure(Some("proj-1"), "owner/bad repo", "s").is_err());
        assert!(github_webhook_configure(Some("proj-1"), "oxstack/ox", "").is_err());

        let disable = github_webhook_disable(Some("proj-1")).unwrap();
        assert_eq!(
            disable,
            RoutineRequest::GithubWebhook {
                request: GithubWebhookRequest::Disable {
                    project: "proj-1".into(),
                }
            }
        );
        assert!(github_webhook_disable(None).is_err());
    }

    #[test]
    fn gate_command_and_worktree_checkout_remain_backwards_compatible() {
        let legacy = serde_json::json!({
            "title": "Hourly check",
            "instructions": "Inspect test failures.",
            "project": null,
            "folder": "/work/repo",
            "schedule": null,
            "event": null,
            "primary": {
                "route": {"runtime": "codex", "billing": "subscription"},
                "access": "workspace"
            },
            "backup": null
        });
        let parsed: RoutineDefinition = serde_json::from_value(legacy).unwrap();
        assert_eq!(parsed.checkout, RoutineCheckout::Folder);
        assert_eq!(parsed.gate_command, None);
        assert_eq!(parsed.gate_timeout_seconds, None);
        let reencoded = serde_json::to_value(&parsed).unwrap();
        assert!(reencoded.get("checkout").is_none());
        assert!(reencoded.get("gate_command").is_none());
        assert!(reencoded.get("gate_timeout_seconds").is_none());

        let mut with_gate = parsed;
        with_gate.checkout = RoutineCheckout::Worktree;
        with_gate.gate_command = Some("test -f NEEDS_TRIAGE".into());
        with_gate.gate_timeout_seconds = Some(0);
        let encoded = serde_json::to_value(&with_gate).unwrap();
        assert_eq!(encoded["checkout"], "worktree");
        assert_eq!(encoded["gate_command"], "test -f NEEDS_TRIAGE");
        assert_eq!(encoded["gate_timeout_seconds"], 0);

        let mut resp = RoutineResponse {
            definitions: vec![with_gate],
            ..Default::default()
        };
        resp.project_for_legacy_gates();
        assert_eq!(resp.definitions[0].gate_command, None);
        assert_eq!(resp.definitions[0].gate_timeout_seconds, None);
        assert!(RoutineStatus::SkippedByGate.terminal());
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct StepResult {
    pub name: String,
    pub output: String,
    pub attempts: Vec<RoutineAttempt>,
}
impl RoutineDefinition {
    pub fn has_gate(&self) -> bool {
        self.gate_command
            .as_ref()
            .is_some_and(|s| !s.trim().is_empty())
            || self.has_step_gate()
    }
    pub fn has_step_gate(&self) -> bool {
        self.steps.iter().any(|s| s.gate_command.is_some())
    }
    pub fn ordered_steps(&self) -> Result<Vec<RoutineStep>, String> {
        let cap = crate::review_guide::limit("OX_ROUTINE_MAX_STEPS", 32);
        if self.steps.len() > cap {
            return Err(format!(
                "Too many routine steps (OX_ROUTINE_MAX_STEPS={cap})"
            ));
        }
        let mut names = std::collections::BTreeSet::new();
        for step in &self.steps {
            if step.name.trim().is_empty()
                || step.name != step.name.trim()
                || !names.insert(&step.name)
            {
                return Err(format!(
                    "Expected unique, non-empty step names. Check '{}'.",
                    step.name
                ));
            }
            if step.name.len() > 128
                || step.instructions.len() > 64 * 1024
                || step.instructions.trim().is_empty()
                || step.instructions.contains('\0')
                || step.name.chars().any(char::is_control)
                || step
                    .gate_command
                    .as_ref()
                    .is_some_and(|g| g.trim().is_empty() || g.len() > 8192 || g.contains('\0'))
                || step.host.is_some() && step.placement.is_some()
                || step
                    .host
                    .iter()
                    .chain(&step.placement)
                    .any(|s| !crate::side_chat::valid_model(s))
            {
                return Err(format!(
                    "Invalid instructions, gate or placement for step {}",
                    step.name
                ));
            }
            let route = step.route.as_ref().unwrap_or(&self.primary.route);
            if !Access::choices(route.runtime).contains(&step.resolved_access(&self.primary))
                || !crate::side_chat::valid_route(route, true)
            {
                return Err(format!("Invalid access or route for step {}", step.name));
            }
        }
        let mut ordered = Vec::new();
        for step in &self.steps {
            for dep in &step.after {
                let Some(parent) = self.steps.iter().find(|s| s.name == *dep) else {
                    return Err(format!("Unknown dependency {dep} for {}", step.name));
                };
                let ceiling = |s: &RoutineStep| {
                    crate::memory::route_sensitivity_ceiling(
                        s.route.as_ref().unwrap_or(&self.primary.route),
                    )
                };
                if ceiling(parent) > ceiling(step)
                    || (ceiling(parent) == ox_memory::Sensitivity::LocalOnly
                        && (step.host.as_deref().is_some_and(|h| h != "parent")
                            || step.placement.is_some()))
                {
                    return Err(format!(
                        "Step {} cannot receive sensitive output from {dep}",
                        step.name
                    ));
                }
            }
        }
        let mut done = std::collections::BTreeSet::new();
        while ordered.len() < self.steps.len() {
            let Some(step) = self
                .steps
                .iter()
                .find(|s| !done.contains(&s.name) && s.after.iter().all(|d| done.contains(d)))
            else {
                return Err("Cycle in routine step dependencies".into());
            };
            done.insert(&step.name);
            ordered.push(step.clone())
        }
        Ok(ordered)
    }
}

impl RoutineDefinition {
    pub fn pipeline(&self, run: Option<&RoutineRun>) -> Vec<(String, RoutineStatus)> {
        let run = run.filter(|r| r.revision == self.revision);
        self.steps
            .iter()
            .enumerate()
            .map(|(i, s)| {
                let status = match run {
                    Some(r) if i < r.step_results.len() => RoutineStatus::Completed,
                    Some(r) if i == r.step_results.len() => r.status,
                    _ => RoutineStatus::Queued,
                };
                let deps = if s.after.is_empty() {
                    String::new()
                } else {
                    format!(" after {}", s.after.join(", "))
                };
                (format!("{}. {}{}", i + 1, s.name, deps), status)
            })
            .collect()
    }
}
impl RoutineDefinition {
    pub fn execution_routes(&self) -> impl Iterator<Item = RoutineRoute> + '_ {
        std::iter::once(&self.primary)
            .chain(&self.backup)
            .cloned()
            .chain(self.steps.iter().map(|s| {
                RoutineRoute {
                    route: s
                        .route
                        .clone()
                        .unwrap_or_else(|| self.primary.route.clone()),
                    access: s.resolved_access(&self.primary),
                    model: None,
                }
            }))
    }
}
