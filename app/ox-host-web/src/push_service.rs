//! Whether this host sends native push alerts, and through which service.
//!
//! Stored in `mobile-push-relay.json` in the host state directory. With no
//! file the host uses the built-in service, so a paired phone can turn alerts
//! on without any host configuration. A host contacts the service only for a
//! phone that enrolled.
use serde::{Deserialize, Serialize};

/// The stateless push worker OX uses unless the operator names another.
pub const DEFAULT_ORIGIN: &str = "https://push.ox.oxstack.eu";
const LEGACY_ORIGIN: &str = "https://push.0scar.no";

/// Both canonical origins serve the same built-in APNs worker directly.
pub fn is_built_in_origin(origin: &str) -> bool {
    matches!(origin, DEFAULT_ORIGIN | LEGACY_ORIGIN)
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PushService {
    pub enabled: bool,
    /// Where alerts go while enabled: [`DEFAULT_ORIGIN`] or the operator's.
    pub origin: String,
    /// The file gives this origin a host credential: a self-operated relay
    /// with its own registrations. Only the file sets one; an edit that
    /// changes the origin drops it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub credential: bool,
}

impl Default for PushService {
    fn default() -> Self {
        Self {
            enabled: true,
            origin: DEFAULT_ORIGIN.into(),
            credential: false,
        }
    }
}

impl PushService {
    /// Whether this host's relay can deliver the fixed approval-action
    /// category. Only the built-in service is verified: a custom origin may
    /// ignore the category, and a relay with a host credential uses another
    /// alert path. A disabled service delivers nothing.
    pub fn supports_approval_actions(&self) -> bool {
        self.enabled && !self.credential && is_built_in_origin(&self.origin)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Edit {
    pub before: PushService,
    pub after: PushService,
}

#[cfg(feature = "server")]
mod store {
    use super::{DEFAULT_ORIGIN, Edit, PushService};
    use crate::push_relay::{Config, host_config};
    use std::{io, path::Path};

    impl PushService {
        pub fn read(dir: &Path) -> io::Result<Self> {
            let setting = host_config::read_setting(dir).map_err(io::Error::other)?;
            Ok(Self {
                enabled: setting.enabled,
                credential: setting.credential.is_some(),
                origin: setting.origin.unwrap_or_else(|| DEFAULT_ORIGIN.into()),
            })
        }
    }

    impl Edit {
        pub(crate) fn save(self, dir: &Path) -> io::Result<PushService> {
            let mut setting = host_config::read_setting(dir).map_err(io::Error::other)?;
            if self.before != PushService::read(dir)? {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    "The push service setting changed. Reopen it and try again.",
                ));
            }
            if Config::stateless(&self.after.origin).is_err() {
                return Err(io::Error::other(
                    "Use an HTTPS origin such as https://push.example, with no path.",
                ));
            }
            if self.after.origin != self.before.origin {
                // A credential belongs to the relay it was issued by.
                setting.credential = None;
                setting.origin =
                    (self.after.origin != DEFAULT_ORIGIN).then(|| self.after.origin.clone());
            }
            setting.enabled = self.after.enabled;
            host_config::write_setting(dir, &setting)?;
            PushService::read(dir)
        }
    }
}

#[cfg(all(test, feature = "server"))]
#[path = "push_service_tests.rs"]
mod tests;
