//! Local stdin/stdout protocol between the desktop and its matching ox executable.
use serde::{Deserialize, Serialize};
#[path = "settings_protocol/endpoint.rs"]
pub mod endpoint;
#[path = "settings_protocol/model.rs"]
pub mod model;
#[allow(dead_code)] // The standalone CLI produces the status; the native apps also consume it.
#[path = "settings_protocol/workspace_preview.rs"]
pub mod workspace_preview;
#[allow(dead_code)]
#[path = "settings_protocol/worktree_hooks.rs"]
pub mod worktree_hooks;

pub const VERSION: u32 = 1;
fn legacy_version() -> u32 {
    1
}

#[derive(Clone, Deserialize, Serialize)]
pub struct Document {
    pub id: String,
    pub title: String,
    pub text: String,
    pub revision: String,
}

#[derive(Clone, Deserialize, Serialize)]
pub struct Credential {
    pub name: String,
    pub scope: String,
    pub saved: bool,
    pub environment: bool,
    pub configured: bool,
}

#[derive(Default, Deserialize, Serialize)]
pub struct Settings {
    #[serde(default = "legacy_version")]
    pub version: u32,
    pub documents: Vec<Document>,
    pub credentials: Vec<Credential>,
    pub models: Vec<String>,
    pub api_provider: Option<String>,
    pub chatgpt_account: Option<String>,
    pub claude_account: bool,
    pub presets: Vec<(String, String)>,
}

#[derive(Clone, Deserialize, Serialize)]
pub struct KeySelection {
    pub name: String,
    pub scope: String,
}

#[derive(Deserialize, Serialize)]
pub struct TransferredKey {
    #[serde(flatten)]
    pub selection: KeySelection,
    pub value: model::Secret,
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum Request {
    Read,
    ReadRows,
    WorkspacePreview {
        enabled: Option<bool>,
    },
    WorktreeHooks {
        enabled: Option<bool>,
    },
    ClaudeProfiles,
    CodexProfiles,
    ReadAdvanced,
    SaveAdvanced {
        id: String,
        revision: String,
        original: String,
        text: String,
    },
    Edit {
        revision: String,
        edit: model::Edit,
    },
    TestProvider {
        id: String,
        revision: String,
    },
    ProviderModels {
        id: String,
    },
    DiscoverProviderModels {
        id: String,
        revision: String,
        expected_catalog_endpoint: String,
    },
    ProbeProvider {
        id: String,
        revision: String,
        expected_base_url: String,
    },
    EditKey {
        revision: String,
        name: String,
        scope: String,
        value: Option<model::Secret>,
    },
    /// Local helper only. The remote settings service never exposes key values.
    ExportKeys {
        revision: String,
        selected: Vec<KeySelection>,
    },
    /// Commit the reviewed set together under the destination configuration lock.
    ImportKeys {
        revision: String,
        keys: Vec<TransferredKey>,
    },
    LegacyWorkspace,
    Save {
        id: String,
        revision: String,
        text: String,
    },
    Key {
        name: String,
        scope: String,
        value: Option<String>,
    },
    Models,
    /// Context windows of launchable API aliases, from OX's model catalog.
    ModelContexts,
    /// Reasoning effort levels of launchable API aliases, from OX's model catalog.
    ModelEfforts,
}

/// Supported reasoning effort levels and default level advertised for an OX API alias.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
pub struct ModelEfforts {
    #[serde(default)]
    pub efforts: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<String>,
}

/// Directories in which stock Claude Code persists sessions for each OX launch.
#[derive(Debug, Deserialize, Serialize)]
pub struct ClaudeProfiles {
    pub subscription: std::path::PathBuf,
    pub api: std::path::PathBuf,
}

/// Existing Codex session homes, including signed-out profiles. The stock server owns their contents.
#[derive(Debug, Deserialize, Serialize)]
pub struct CodexProfiles {
    pub subscription: Option<std::path::PathBuf>,
    pub api: Option<std::path::PathBuf>,
}

/// Metadata from the desktop layout used before the app had its own state directory.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct ProjectRoute {
    pub project: std::path::PathBuf,
    pub api_model: Option<String>,
}
