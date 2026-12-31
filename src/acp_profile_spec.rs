//! Validated user-configured `[acp.<name>]` profile definitions.
//!
//! Profiles execute local ACP agent binaries over JSON-RPC 2.0 stdio and must
//! only ever be loaded from the operator's trusted user-level configuration
//! directories—never from a repository or worktree checkout.
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, path::Path};

pub const MAX_PROFILE_NAME_LEN: usize = 64;
pub const MAX_LABEL_LEN: usize = 128;
pub const MAX_COMMAND_LEN: usize = 1024;
pub const MAX_ARGS: usize = 64;
pub const MAX_ARG_LEN: usize = 4096;
pub const MAX_ENV_VARS: usize = 64;
pub const MAX_ENV_KEY_LEN: usize = 128;
pub const MAX_ENV_VALUE_LEN: usize = 4096;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AcpProfile {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    pub command: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
    #[serde(default)]
    pub shared_process: bool,
}

pub fn validate_profile_name(name: &str) -> Result<(), String> {
    if name.is_empty() || name.len() > MAX_PROFILE_NAME_LEN {
        return Err(format!(
            "ACP profile name {name:?} must be 1..={MAX_PROFILE_NAME_LEN} characters"
        ));
    }
    let mut bytes = name.bytes();
    if !bytes.next().is_some_and(|b| b.is_ascii_alphanumeric())
        || !bytes.all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        return Err(format!(
            "ACP profile name {name:?} must start with an ASCII letter or digit and use only letters, digits, '-' or '_'"
        ));
    }
    Ok(())
}

fn has_control_char(value: &str) -> bool {
    value.chars().any(char::is_control)
}

impl AcpProfile {
    pub fn display_label<'a>(&'a self, name: &'a str) -> &'a str {
        self.label
            .as_deref()
            .map(str::trim)
            .filter(|label| !label.is_empty())
            .unwrap_or(name)
    }

    pub fn validate(&self, name: &str) -> Result<(), String> {
        validate_profile_name(name)?;
        debug_assert!(!self.display_label(name).is_empty());
        if let Some(label) = &self.label
            && (label.trim().is_empty() || label.len() > MAX_LABEL_LEN || has_control_char(label))
        {
            return Err(format!(
                "acp.{name}.label must be 1..={MAX_LABEL_LEN} non-control characters"
            ));
        }
        let cmd = self.command.trim();
        if cmd.is_empty()
            || self.command != cmd
            || cmd.len() > MAX_COMMAND_LEN
            || has_control_char(cmd)
        {
            return Err(format!(
                "acp.{name}.command must be a non-empty command of up to {MAX_COMMAND_LEN} non-control characters without leading or trailing whitespace"
            ));
        }
        let cmd_path = Path::new(cmd);
        // Prevent relative-cwd hijacking from a project worktree (such as `./agent` or `bin/agent`).
        if !cmd_path.is_absolute() && (cmd.contains('/') || cmd.contains('\\')) {
            return Err(format!(
                "acp.{name}.command must be an executable name on PATH or an absolute path, not a relative path"
            ));
        }
        if self.args.len() > MAX_ARGS {
            return Err(format!(
                "acp.{name}.args may contain at most {MAX_ARGS} arguments"
            ));
        }
        for (idx, arg) in self.args.iter().enumerate() {
            if arg.len() > MAX_ARG_LEN || has_control_char(arg) {
                return Err(format!(
                    "acp.{name}.args[{idx}] exceeds {MAX_ARG_LEN} bytes or contains control characters"
                ));
            }
        }
        if self.env.len() > MAX_ENV_VARS {
            return Err(format!(
                "acp.{name}.env may define at most {MAX_ENV_VARS} variables"
            ));
        }
        for (key, val) in &self.env {
            if key.is_empty()
                || key.len() > MAX_ENV_KEY_LEN
                || key.contains('=')
                || has_control_char(key)
                || key.starts_with("OX_")
                || !key.bytes().enumerate().all(|(i, b)| {
                    (i > 0 && b.is_ascii_digit()) || b.is_ascii_alphabetic() || b == b'_'
                })
            {
                return Err(format!(
                    "acp.{name}.env key {key:?} is invalid or uses the reserved OX_ prefix"
                ));
            }
            if val.len() > MAX_ENV_VALUE_LEN || has_control_char(val) {
                return Err(format!(
                    "acp.{name}.env[{key:?}] exceeds {MAX_ENV_VALUE_LEN} bytes or contains control characters"
                ));
            }
        }
        Ok(())
    }
}
