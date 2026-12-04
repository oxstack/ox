//! Optional on-disk configuration for the approval relay.
//!
//! The host reads at most one file, [`FILE_NAME`], from the state directory it
//! already owns. Its absence means approval relay push is disabled; the rest
//! of the host is unaffected. A file that is present but unusable is a
//! separate, sanitized error so a future caller can disable only this path.
//!
//! The file is opened with `O_NOFOLLOW | O_NONBLOCK`, so a symlink is refused
//! and a FIFO cannot stall the host while it opens. It must be a regular file
//! owned by the effective user with no group or other permission bits, and it
//! is read to at most [`MAX_CONFIG_BYTES`]. The origin and credential checks
//! are [`Config`]'s own, and no error carries the path, file content or parser
//! diagnostics. No environment variable supplies either value.

use super::{Config, ConfigError};
use serde::Deserialize;
use std::{
    fmt,
    fs::OpenOptions,
    io::{self, Read},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
};

pub(crate) const FILE_NAME: &str = "mobile-push-relay.json";

/// The most this loader will read. The strict shape is one canonical HTTPS
/// origin and one 43-byte credential, so a larger file is not this file.
pub(crate) const MAX_CONFIG_BYTES: usize = 4096;

/// A file that is present but cannot be used. Every message is fixed text:
/// none names the file, echoes a value or exposes a parser diagnostic.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LoadError {
    /// The entry is not a regular file owned by this user with no group or
    /// other permission bits, or opening it would follow a symlink.
    Unsafe,
    /// The entry could not be opened or read.
    Unreadable,
    /// The entry is larger than [`MAX_CONFIG_BYTES`].
    TooLarge,
    /// The JSON is not exactly an object with `origin` and `credential`
    /// string fields.
    Shape,
    /// `origin` failed the relay client's canonical HTTPS check.
    Origin,
    /// `credential` failed the relay client's 32-byte base64url check.
    Credential,
}

impl fmt::Display for LoadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Unsafe => "the approval relay configuration must be an owner-only regular file",
            Self::Unreadable => "the approval relay configuration could not be read",
            Self::TooLarge => "the approval relay configuration is larger than 4 KiB",
            Self::Shape => {
                "the approval relay configuration may contain only enabled, origin and, for a relay with a host credential, credential"
            }
            Self::Origin => "the approval relay origin is not a canonical HTTPS origin",
            Self::Credential => "the approval relay credential is not 32 base64url bytes",
        })
    }
}

impl std::error::Error for LoadError {}

#[derive(Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
struct File {
    /// Absent for the built-in service.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    origin: Option<String>,
    /// Absent for a stateless push worker.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    credential: Option<String>,
    /// `false` turns native push off and keeps the rest for turning it on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    enabled: Option<bool>,
}

/// The file's content. A missing file is the default: enabled, with the
/// built-in service.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Setting {
    pub(crate) enabled: bool,
    pub(crate) origin: Option<String>,
    pub(crate) credential: Option<String>,
}

impl Default for Setting {
    fn default() -> Self {
        Self {
            enabled: true,
            origin: None,
            credential: None,
        }
    }
}

pub(crate) fn read_setting(state_dir: &Path) -> Result<Setting, LoadError> {
    let Some(bytes) = read(state_dir.join(FILE_NAME))? else {
        return Ok(Setting::default());
    };
    if bytes
        .iter()
        .find(|byte| !byte.is_ascii_whitespace())
        .is_none_or(|byte| *byte != b'{')
    {
        return Err(LoadError::Shape);
    }
    let file: File = serde_json::from_slice(&bytes).map_err(|_| LoadError::Shape)?;
    // A credential is issued by one relay, so it needs that relay's origin.
    if file.credential.is_some() && file.origin.is_none() {
        return Err(LoadError::Shape);
    }
    let setting = Setting {
        enabled: file.enabled.unwrap_or(true),
        origin: file.origin,
        credential: file.credential,
    };
    // Validate even while disabled, so turning it on cannot surface an error.
    config(&setting)?;
    Ok(setting)
}

fn config(setting: &Setting) -> Result<Config, LoadError> {
    let origin = setting
        .origin
        .as_deref()
        .unwrap_or(crate::push_service::DEFAULT_ORIGIN);
    match &setting.credential {
        Some(credential) => Config::new(origin, credential),
        None => Config::stateless(origin),
    }
    .map_err(|error| match error {
        ConfigError::Origin => LoadError::Origin,
        ConfigError::Credential => LoadError::Credential,
        ConfigError::NotificationLifetime => LoadError::Shape,
    })
}

/// The relay this host sends to, or `None` when native push is turned off.
pub(crate) fn load(state_dir: &Path) -> Result<Option<Config>, LoadError> {
    let setting = read_setting(state_dir)?;
    if !setting.enabled {
        return Ok(None);
    }
    config(&setting).map(Some)
}

/// Replace the file, owner-only, or remove it for the default setting.
#[cfg(feature = "server")]
pub(crate) fn write_setting(state_dir: &Path, setting: &Setting) -> io::Result<()> {
    let path = state_dir.join(FILE_NAME);
    if *setting == Setting::default() {
        match std::fs::remove_file(&path) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    } else {
        // A temporary file is created owner-only.
        let mut file = tempfile::NamedTempFile::new_in(state_dir)?;
        serde_json::to_writer(
            file.as_file_mut(),
            &File {
                origin: setting.origin.clone(),
                credential: setting.credential.clone(),
                enabled: (!setting.enabled).then_some(false),
            },
        )?;
        file.as_file().sync_all()?;
        file.persist(&path)?;
    }
    std::fs::File::open(state_dir)?.sync_all()
}

fn read(path: std::path::PathBuf) -> Result<Option<Vec<u8>>, LoadError> {
    let file = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(&path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) if error.raw_os_error() == Some(libc::ELOOP) => {
            return Err(LoadError::Unsafe);
        }
        Err(_) => return Err(LoadError::Unreadable),
    };
    let metadata = file.metadata().map_err(|_| LoadError::Unreadable)?;
    if !metadata.is_file()
        || metadata.uid() != unsafe { libc::geteuid() }
        || metadata.mode() & 0o077 != 0
    {
        return Err(LoadError::Unsafe);
    }
    if metadata.len() > MAX_CONFIG_BYTES as u64 {
        return Err(LoadError::TooLarge);
    }
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    file.take(MAX_CONFIG_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| LoadError::Unreadable)?;
    if bytes.len() > MAX_CONFIG_BYTES {
        return Err(LoadError::TooLarge);
    }
    Ok(Some(bytes))
}

#[cfg(test)]
mod tests;
