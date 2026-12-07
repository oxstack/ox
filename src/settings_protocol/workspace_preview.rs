//! Operator-controlled preview policy on the host serving the file.
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::io;

pub const KEY: &str = "allow_outside_workspace_preview";

pub fn environment_enabled() -> bool {
    std::env::var("OX_ALLOW_OUTSIDE_WORKSPACE_PREVIEW")
        .is_ok_and(|v| matches!(v.trim(), "1" | "true" | "TRUE" | "yes" | "YES"))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct Status {
    pub configured: bool,
    pub environment: bool,
}

impl Status {
    pub fn enabled(self) -> bool {
        self.configured || self.environment
    }
}

pub fn request(enabled: Option<bool>) -> Value {
    serde_json::to_value(super::Request::WorkspacePreview { enabled })
        .expect("boolean settings request is serializable")
}

pub fn parse_reply(value: Value) -> io::Result<Status> {
    serde_json::from_value(value).map_err(|_| {
        io::Error::new(
            io::ErrorKind::Unsupported,
            "Update OX on this host to manage file preview access.",
        )
    })
}

// Older hosts send a text error on the session protocol. Match that exact error so
// a missing file, unknown project, or protected credential never looks actionable.
pub const OUTSIDE_WORKSPACE_MESSAGE: &str = "This path is outside the thread's workspace. Set [host] allow_outside_workspace_preview = true in codeox.toml (or OX_ALLOW_OUTSIDE_WORKSPACE_PREVIEW=1 on the host) to preview files outside the workspace, or copy the path.";

pub fn is_outside_workspace(message: &str) -> bool {
    message == OUTSIDE_WORKSPACE_MESSAGE
}
