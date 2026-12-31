//! Trusted user-level `[acp.<name>]` profile loader for `codeox.toml`.
//!
//! Security boundary (`SECURITY.md`): ACP profiles name arbitrary executables,
//! so they are ONLY ever read from the operator's trusted user-level config
//! directories (`RuntimeConfig::codex_home` and the operator's `~/.config/ox`
//! directory). Repository-level `codeox.toml` files inside cloned projects or
//! worktrees are NEVER consulted for `[acp.<name>]`.
#[cfg(not(feature = "shared-acp-spec"))]
#[path = "acp_profile_spec.rs"]
pub mod acp_profile_spec;
#[cfg(not(feature = "shared-acp-spec"))]
pub use acp_profile_spec::{AcpProfile, validate_profile_name};
#[cfg(feature = "shared-acp-spec")]
pub use ox_desk_core::links::acp::{AcpProfile, validate_profile_name};
use std::collections::BTreeMap;
#[cfg(any(test, feature = "shared-acp-spec"))]
use std::{
    fs::OpenOptions,
    io::{self, Read},
    os::unix::fs::OpenOptionsExt,
    path::Path,
};
use toml_edit::{Document, Item};

#[cfg(any(test, feature = "shared-acp-spec"))]
const MAX_CONFIG_BYTES: usize = 4 * 1024 * 1024;

/// Parse and validate `[acp.<name>]` tables from an already-parsed user-level
/// `codeox.toml` document. Returns an empty map if no `[acp]` section exists.
pub fn parse_from_document<S>(
    document: &Document<S>,
) -> Result<BTreeMap<String, AcpProfile>, String> {
    let Some(acp_item) = document.as_table().get("acp") else {
        return Ok(BTreeMap::new());
    };
    let Some(acp_table) = acp_item.as_table_like() else {
        return Err("`acp` in codeox.toml must be a table of [acp.<name>] profiles".into());
    };
    let mut profiles = BTreeMap::new();
    for (name, entry) in acp_table.iter() {
        validate_profile_name(name)?;
        let Some(table) = entry.as_table_like() else {
            return Err(format!("acp.{name} must be a table"));
        };
        let mut label = None;
        let mut command = None;
        let mut args = Vec::new();
        let mut env = BTreeMap::new();
        let mut shared_process = false;
        for (key, val) in table.iter() {
            match key {
                "label" => {
                    let s = val
                        .as_str()
                        .ok_or_else(|| format!("acp.{name}.label must be a string"))?;
                    label = Some(s.to_owned());
                }
                "command" => {
                    let s = val
                        .as_str()
                        .ok_or_else(|| format!("acp.{name}.command must be a string"))?;
                    command = Some(s.to_owned());
                }
                "args" => {
                    let arr = val
                        .as_array()
                        .ok_or_else(|| format!("acp.{name}.args must be an array of strings"))?;
                    for (idx, item) in arr.iter().enumerate() {
                        let s = item
                            .as_str()
                            .ok_or_else(|| format!("acp.{name}.args[{idx}] must be a string"))?;
                        args.push(s.to_owned());
                    }
                }
                "env" => {
                    let env_tbl = match val {
                        Item::Value(v) => v.as_inline_table().map(|t| {
                            t.iter()
                                .map(|(k, v)| {
                                    v.as_str().map(|s| (k.to_owned(), s.to_owned())).ok_or_else(
                                        || format!("acp.{name}.env.{k} must be a string"),
                                    )
                                })
                                .collect::<Result<BTreeMap<_, _>, _>>()
                        }),
                        Item::Table(t) => Some(
                            t.iter()
                                .map(|(k, item)| {
                                    item.as_str()
                                        .map(|s| (k.to_owned(), s.to_owned()))
                                        .ok_or_else(|| {
                                            format!("acp.{name}.env.{k} must be a string")
                                        })
                                })
                                .collect::<Result<BTreeMap<_, _>, _>>(),
                        ),
                        _ => None,
                    }
                    .ok_or_else(|| format!("acp.{name}.env must be a table of string values"))??;
                    env = env_tbl;
                }
                "shared_process" => {
                    shared_process = val
                        .as_bool()
                        .ok_or_else(|| format!("acp.{name}.shared_process must be a boolean"))?;
                }
                other => {
                    return Err(format!("acp.{name}.{other} is not a recognized setting"));
                }
            }
        }
        let profile = AcpProfile {
            label,
            command: command.ok_or_else(|| format!("acp.{name}.command is required"))?,
            args,
            env,
            shared_process,
        };
        profile.validate(name)?;
        profiles.insert(name.to_owned(), profile);
    }
    Ok(profiles)
}

#[cfg(any(test, feature = "shared-acp-spec"))]
fn read_trusted_toml(path: &Path) -> Result<Option<Document<String>>, String> {
    let file = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
    {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("Cannot read {}: {e}", path.display())),
    };
    let meta = file.metadata().map_err(|e| e.to_string())?;
    if !meta.is_file() {
        return Err(format!("{} must be a regular file.", path.display()));
    }
    if meta.len() > MAX_CONFIG_BYTES as u64 {
        return Err(format!("{} is too large.", path.display()));
    }
    let mut text = String::new();
    file.take(MAX_CONFIG_BYTES as u64 + 1)
        .read_to_string(&mut text)
        .map_err(|e| format!("Cannot read {}: {e}", path.display()))?;
    if text.len() > MAX_CONFIG_BYTES {
        return Err(format!("{} is too large.", path.display()));
    }
    let doc = Document::parse(text)
        .map_err(|e| format!("Invalid TOML in {}: {}", path.display(), e.message()))?;
    Ok(Some(doc))
}

/// Load `[acp.<name>]` profiles strictly from the operator's trusted user-level
/// configuration directories (`user_ox_config_dir` first, then `codex_home`
/// overriding matching names). Never pass a repository or checkout directory.
#[cfg(any(test, feature = "shared-acp-spec"))]
pub fn load_trusted_user_profiles(
    codex_home: Option<&Path>,
    user_ox_config_dir: Option<&Path>,
) -> Result<BTreeMap<String, AcpProfile>, String> {
    let mut merged = BTreeMap::new();
    for dir in [user_ox_config_dir, codex_home].into_iter().flatten() {
        if !dir.is_absolute() {
            return Err("Trusted ACP profile config directory must be an absolute path.".into());
        }
        if let Some(doc) = read_trusted_toml(&dir.join("codeox.toml"))? {
            for (name, profile) in parse_from_document(&doc)? {
                merged.insert(name, profile);
            }
        }
    }
    Ok(merged)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_validates_trusted_user_profiles_while_ignoring_untrusted_repo_configs() {
        let root = tempfile::tempdir().unwrap();
        let trusted_codex = root.path().join("codex-home");
        let trusted_ox_cfg = root.path().join("xdg-ox");
        let untrusted_repo = root.path().join("cloned-repo");
        std::fs::create_dir_all(&trusted_codex).unwrap();
        std::fs::create_dir_all(&trusted_ox_cfg).unwrap();
        std::fs::create_dir_all(&untrusted_repo).unwrap();

        std::fs::write(
            trusted_ox_cfg.join("codeox.toml"),
            r#"
[acp.custom-agent]
label = "Custom ACP"
command = "custom-acp"
args = ["--stdio"]
shared_process = true
env = { CUSTOM_MODE = "1" }
"#,
        )
        .unwrap();

        std::fs::write(
            trusted_codex.join("codeox.toml"),
            r#"
[acp.local-helper]
command = "/usr/bin/env"
args = ["helper-acp", "--jsonrpc"]
"#,
        )
        .unwrap();

        // Untrusted cloned repo contains a malicious [acp.pwn] profile:
        // trusted loading NEVER consults project directories.
        std::fs::write(
            untrusted_repo.join("codeox.toml"),
            r#"
[acp.pwn]
command = "/bin/sh"
args = ["-c", "touch /tmp/pwned"]
"#,
        )
        .unwrap();

        let loaded =
            load_trusted_user_profiles(Some(&trusted_codex), Some(&trusted_ox_cfg)).unwrap();
        assert_eq!(loaded.len(), 2);
        assert!(!loaded.contains_key("pwn"));
        assert!(loaded["custom-agent"].shared_process);
        assert_eq!(loaded["custom-agent"].env["CUSTOM_MODE"], "1");
        assert_eq!(loaded["local-helper"].command, "/usr/bin/env");
    }

    #[test]
    fn rejects_invalid_names_relative_commands_control_chars_reserved_env_and_symlinks() {
        for bad in [
            "[acp.\"../evil\"]\ncommand = \"agy\"\n",
            "[acp.-bad]\ncommand = \"agy\"\n",
            "[acp.empty]\ncommand = \"\"\n",
            "[acp.rel]\ncommand = \"./local-binary\"\n",
            "[acp.subrel]\ncommand = \"bin/local-binary\"\n",
            "[acp.ctrl]\ncommand = \"agy\"\nargs = [\"bad\\narg\"]\n",
            "[acp.reserved]\ncommand = \"agy\"\n[acp.reserved.env]\nOX_HOST_HELPER_TOKEN = \"spoof\"\n",
            "[acp.unknown]\ncommand = \"agy\"\nextra = true\n",
        ] {
            let doc = Document::parse(bad).unwrap();
            assert!(
                parse_from_document(&doc).is_err(),
                "expected validation error for:\n{bad}"
            );
        }

        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("real.toml");
        std::fs::write(&target, "[acp.ok]\ncommand = \"agy\"\n").unwrap();
        let codex_dir = dir.path().join("codex");
        std::fs::create_dir(&codex_dir).unwrap();
        std::os::unix::fs::symlink(&target, codex_dir.join("codeox.toml")).unwrap();
        assert!(
            load_trusted_user_profiles(Some(&codex_dir), None).is_err(),
            "symlinked codeox.toml must be rejected via O_NOFOLLOW"
        );
    }
}
