//! Operator-owned launch options for stock clients hosted by OX.
use serde::Deserialize;
use std::{
    collections::BTreeMap,
    fs, io,
    path::{Path, PathBuf},
    process::Command,
};

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Options {
    pub args: Vec<String>,
    env: BTreeMap<String, String>,
}

/// The operator's options file: `$XDG_CONFIG_HOME/ox/stock-clients.json`, else
/// `~/.config/ox/stock-clients.json`. A host resolves it once from its environment
/// and gives it to every launch, so a launch built with `None` (as tests do) never
/// reads the operator's file.
pub fn file() -> Option<PathBuf> {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|p| PathBuf::from(p).join(".config")))
        .map(|dir| dir.join("ox/stock-clients.json"))
}

impl Options {
    /// The options for `client` in `file`. No file, or a file that does not exist,
    /// means no options.
    pub fn load(file: Option<&Path>, client: &str) -> io::Result<Self> {
        let Some(path) = file else {
            return Ok(Self::default());
        };
        let bytes = match fs::read(path) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(e) => return Err(e),
        };
        let mut config: BTreeMap<String, Self> = serde_json::from_slice(&bytes).map_err(|e| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("{}: {e}", path.display()),
            )
        })?;
        Ok(config.remove(client).unwrap_or_default())
    }

    fn validate_environment(&self) -> io::Result<()> {
        if self.env.iter().any(|(k, v)| {
            k.is_empty() || k.contains(['=', '\0']) || v.contains('\0') || k.starts_with("OX_")
        }) {
            return Err(io::Error::other(
                "Invalid or reserved environment key in stock-clients.json",
            ));
        }
        Ok(())
    }

    /// Apply these values only to the stock executable, after the OX gateway
    /// has installed its billing and session environment.
    pub fn forward_environment(&self, command: &mut Command) -> io::Result<()> {
        self.validate_environment()?;
        command.env_remove("OX_HOST_STOCK_ENV");
        if !self.env.is_empty() {
            command.env("OX_HOST_STOCK_ENV", serde_json::to_string(&self.env)?);
        }
        Ok(())
    }

    /// Apply these values directly to a stock command spawned without the OX gateway.
    /// Any key already explicitly set or removed on `command` always wins.
    pub fn apply_environment(&self, command: &mut Command) -> io::Result<()> {
        self.validate_environment()?;
        for (key, value) in &self.env {
            if !command.get_envs().any(|(k, _)| k == key.as_str()) {
                command.env(key, value);
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn apply_environment_sets_user_vars_and_respects_explicit_removals() {
        let options = Options {
            args: vec!["--flag".into()],
            env: BTreeMap::from([
                ("CUSTOM_OPT".into(), "1".into()),
                ("GEMINI_API_KEY".into(), "should-not-override".into()),
            ]),
        };
        let mut cmd = Command::new("agy");
        cmd.env_remove("GEMINI_API_KEY");
        options.apply_environment(&mut cmd).unwrap();
        let envs: Vec<_> = cmd.get_envs().collect();
        assert!(envs.contains(&(
            std::ffi::OsStr::new("CUSTOM_OPT"),
            Some(std::ffi::OsStr::new("1"))
        )));
        assert!(envs.contains(&(std::ffi::OsStr::new("GEMINI_API_KEY"), None)));

        let reserved = Options {
            args: vec![],
            env: BTreeMap::from([("OX_SECRET".into(), "bad".into())]),
        };
        assert!(reserved.apply_environment(&mut cmd).is_err());
    }

    #[test]
    fn load_reads_only_the_given_file() {
        assert!(Options::load(None, "claude").unwrap().args.is_empty());
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("stock-clients.json");
        assert!(
            Options::load(Some(&file), "claude")
                .unwrap()
                .args
                .is_empty()
        );
        fs::write(
            &file,
            r#"{"claude": {"args": ["--flag"], "env": {"A": "1"}}}"#,
        )
        .unwrap();
        let claude = Options::load(Some(&file), "claude").unwrap();
        assert_eq!(claude.args, ["--flag"]);
        assert_eq!(claude.env["A"], "1");
        assert!(Options::load(Some(&file), "codex").unwrap().args.is_empty());
    }
}
