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
                "the approval relay configuration must contain origin and, for a relay with a host credential, credential"
            }
            Self::Origin => "the approval relay origin is not a canonical HTTPS origin",
            Self::Credential => "the approval relay credential is not 32 base64url bytes",
        })
    }
}

impl std::error::Error for LoadError {}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    origin: String,
    /// Absent for a stateless push worker.
    credential: Option<String>,
}

/// Read [`FILE_NAME`] from `state_dir`.
///
/// `Ok(None)` means the file is absent and approval relay push is disabled.
/// `Err` is a deliberately non-specific diagnostic for a file that exists but
/// was refused; the caller should keep serving everything else.
pub(crate) fn load(state_dir: &Path) -> Result<Option<Config>, LoadError> {
    let Some(bytes) = read(state_dir.join(FILE_NAME))? else {
        return Ok(None);
    };
    // The derived struct visitor also accepts a JSON sequence positionally.
    // Requiring the first value to be an object keeps `deny_unknown_fields`
    // meaningful and leaves the field parsing to serde.
    if bytes
        .iter()
        .find(|byte| !byte.is_ascii_whitespace())
        .is_none_or(|byte| *byte != b'{')
    {
        return Err(LoadError::Shape);
    }
    let file: File = serde_json::from_slice(&bytes).map_err(|_| LoadError::Shape)?;
    match &file.credential {
        Some(credential) => Config::new(&file.origin, credential),
        None => Config::stateless(&file.origin),
    }
    .map(Some)
    .map_err(|error| match error {
        ConfigError::Origin => LoadError::Origin,
        ConfigError::Credential => LoadError::Credential,
        ConfigError::NotificationLifetime => LoadError::Shape,
    })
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
