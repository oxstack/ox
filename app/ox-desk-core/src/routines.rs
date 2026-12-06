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
