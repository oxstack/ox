//! Operator-controlled trust policy for repository `[worktrees]` setup/cleanup hooks
//! and automatic `[actions.<name>]` scripts in a checkout's `codeox.toml`.
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::io;

pub const KEY: &str = "trust_repo_worktree_hooks";
pub const ENV_KEY: &str = "OX_TRUST_REPO_WORKTREE_HOOKS";

pub fn environment_enabled() -> bool {
    std::env::var(ENV_KEY).is_ok_and(|v| matches!(v.trim(), "1" | "true" | "TRUE" | "yes" | "YES"))
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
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
    serde_json::to_value(super::Request::WorktreeHooks { enabled })
        .expect("boolean settings request is serializable")
}

pub fn parse_reply(value: Value) -> io::Result<Status> {
    serde_json::from_value(value).map_err(|_| {
        io::Error::new(
            io::ErrorKind::Unsupported,
            "Update OX on this host to manage repository worktree hook trust.",
        )
    })
}
