//! Operator-owned launch options for stock clients hosted by OX.
use serde::Deserialize;
use std::{collections::BTreeMap, fs, io, path::PathBuf, process::Command};

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Options {
    pub args: Vec<String>,
    env: BTreeMap<String, String>,
}

impl Options {
    pub fn load(client: &str) -> io::Result<Self> {
        let Some(dir) = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .or_else(|| std::env::var_os("HOME").map(|p| PathBuf::from(p).join(".config")))
        else {
            return Ok(Self::default());
        };
        let path = dir.join("ox/stock-clients.json");
        let bytes = match fs::read(&path) {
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

    /// Apply these values only to the stock executable, after the OX gateway
    /// has installed its billing and session environment.
    pub fn forward_environment(&self, command: &mut Command) -> io::Result<()> {
        if self.env.iter().any(|(k, v)| {
            k.is_empty() || k.contains(['=', '\0']) || v.contains('\0') || k.starts_with("OX_")
        }) {
            return Err(io::Error::other(
                "Invalid or reserved environment key in stock-clients.json",
            ));
        }
        command.env_remove("OX_HOST_STOCK_ENV");
        if !self.env.is_empty() {
            command.env("OX_HOST_STOCK_ENV", serde_json::to_string(&self.env)?);
        }
        Ok(())
    }
}
