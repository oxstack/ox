//! Headless login service (`ox host install` / disable) status and toggle
//! shared by local administration, signed remote settings, Desktop and Mobile.
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

fn default_true() -> bool {
    true
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Status {
    /// Whether the OX per-user login service is installed.
    pub installed: bool,
    /// Whether OX owns the service definition and can toggle it.
    #[serde(default = "default_true")]
    pub managed: bool,
    /// Native service manager name (`systemd` or `launchd`), when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manager: Option<String>,
    /// Extra detail when the service definition is user-managed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// True when disabling removed the login service definition and the native
    /// service manager is stopping the active login service.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub stopping: bool,
}

impl Status {
    pub fn summary(&self) -> String {
        if !self.managed {
            return self
                .detail
                .clone()
                .unwrap_or_else(|| "Managed outside OX.".into());
        }
        let via = match self.manager.as_deref() {
            Some("systemd") => " via systemd",
            Some("launchd") => " via launchd",
            _ => "",
        };
        if self.installed {
            format!(
                "Starts automatically at login{via}. Remote access and workers stay available when OX Desktop is closed; turning this off stops the login service."
            )
        } else if self.stopping {
            "Background login service disabled and stopping now. Start OX Desktop or run ox host install to run it again."
                .into()
        } else {
            "Starts on demand when OX Desktop opens. Turn on to keep this host and its workers reachable without OX Desktop."
                .into()
        }
    }
}

/// The body of the signed `/settings` request that reads or toggles the host's
/// login service.
pub fn request(enabled: Option<bool>) -> Value {
    match enabled {
        Some(enabled) => json!({"action": "host_service", "enabled": enabled}),
        None => json!({"action": "host_service"}),
    }
}

/// Fixed user-facing message for remote `/settings` failures so raw service
/// manager stderr is never misclassified or leaked across the host boundary.
pub fn safe_error_message(error: &std::io::Error) -> &'static str {
    match error.kind() {
        std::io::ErrorKind::PermissionDenied => {
            "The login service file is user-managed and cannot be changed by OX."
        }
        std::io::ErrorKind::WouldBlock => {
            "Another login service change is already in progress. Try again shortly."
        }
        std::io::ErrorKind::TimedOut => {
            "The host's service manager did not respond in time. Try again or run ox host doctor on the host."
        }
        _ => {
            "Could not update the host's login service. Run ox host doctor on the host for details."
        }
    }
}

#[cfg(not(any(target_os = "ios", target_os = "android")))]
fn from_service(state: ox_host_service::LoginServiceState) -> Status {
    Status {
        installed: state.installed,
        managed: state.managed,
        manager: Some(state.manager.to_owned()),
        detail: state.detail,
        stopping: state.stopping,
    }
}

#[cfg(not(any(target_os = "ios", target_os = "android")))]
pub fn status() -> std::io::Result<Status> {
    ox_host_service::login_service_state().map(from_service)
}

/// Always produce a [`Status`] for admin replies, reporting an unreadable or
/// non-regular service definition as user-managed instead of hiding the row.
#[cfg(not(any(target_os = "ios", target_os = "android")))]
pub fn status_for_reply() -> Status {
    match status() {
        Ok(status) => status,
        Err(_) => Status {
            installed: true,
            managed: false,
            manager: None,
            detail: Some(
                "The login service file is not managed by OX. Run ox host doctor for details."
                    .into(),
            ),
            stopping: false,
        },
    }
}

/// Delay slightly so the caller's HTTP/admin response flushes before the
/// service manager sends SIGTERM to `ox-host`.
#[cfg(not(any(target_os = "ios", target_os = "android")))]
pub fn schedule_service_stop(state_dir: std::path::PathBuf) {
    ox_host_service::schedule_stop_loaded_service(state_dir, std::time::Duration::from_millis(500));
}

#[cfg(not(any(target_os = "ios", target_os = "android")))]
pub fn apply(paths: &ox_host_service::Paths, enabled: Option<bool>) -> std::io::Result<Status> {
    let state = match enabled {
        Some(enabled) => ox_host_service::set_login_service(paths, enabled)?,
        None => ox_host_service::login_service_state()?,
    };
    Ok(from_service(state))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io;

    #[test]
    fn request_and_status_wire_format_round_trip() {
        assert_eq!(request(None), json!({"action": "host_service"}));
        assert_eq!(
            request(Some(true)),
            json!({"action": "host_service", "enabled": true})
        );
        assert_eq!(
            request(Some(false)),
            json!({"action": "host_service", "enabled": false})
        );

        let parsed: Status = serde_json::from_value(json!({
            "installed": true,
            "manager": "systemd",
            "future_field": 1
        }))
        .unwrap();
        assert!(parsed.installed);
        assert!(parsed.managed);
        assert_eq!(parsed.manager.as_deref(), Some("systemd"));
        assert!(parsed.summary().contains("via systemd"));

        // Unknown manager labels are never interpolated raw into the summary.
        let untrusted = Status {
            installed: true,
            managed: true,
            manager: Some("arbitrary".into()),
            detail: None,
            stopping: false,
        };
        assert!(!untrusted.summary().contains("arbitrary"));

        let stopping: Status = serde_json::from_value(json!({
            "installed": false,
            "stopping": true
        }))
        .unwrap();
        assert!(!stopping.installed);
        assert!(stopping.stopping);
        assert!(stopping.summary().contains("stopping now"));

        let user_managed: Status = serde_json::from_value(json!({
            "installed": true,
            "managed": false,
            "manager": "launchd",
            "detail": "Custom plist"
        }))
        .unwrap();
        assert!(!user_managed.managed);
        assert_eq!(user_managed.summary(), "Custom plist");
    }

    #[test]
    fn safe_error_message_maps_service_error_kinds_cleanly() {
        assert!(
            safe_error_message(&io::Error::new(io::ErrorKind::PermissionDenied, "x"))
                .contains("user-managed")
        );
        assert!(
            safe_error_message(&io::Error::new(io::ErrorKind::WouldBlock, "x"))
                .contains("already in progress")
        );
        assert!(
            safe_error_message(&io::Error::new(io::ErrorKind::TimedOut, "x"))
                .contains("did not respond")
        );
        assert!(
            safe_error_message(&io::Error::other("changed on disk, daemon-reload"))
                .contains("ox host doctor")
        );
    }
}
