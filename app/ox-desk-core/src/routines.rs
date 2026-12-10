//! Host-owned routine definitions, trigger requests and execution history.
use crate::runtime::{Access, Route};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{collections::BTreeMap, path::PathBuf};

pub const CAPABILITY: &str = "routines";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct RoutineRoute {
    pub route: Route,
    pub access: Access,
    #[serde(default)]
    pub model: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct RoutineDefinition {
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
            if supports(&definition.primary) && definition.backup.as_ref().is_none_or(supports) {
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
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct RoutineRun {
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
    Failed,
    Cancelled,
    Interrupted,
}

impl RoutineStatus {
    pub fn terminal(self) -> bool {
        matches!(
            self,
            Self::Completed | Self::Failed | Self::Cancelled | Self::Interrupted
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
}
