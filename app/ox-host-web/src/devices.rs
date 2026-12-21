//! Wire types and display text shared by the host, Desktop, Mobile, and CLI.
use serde::{Deserialize, Serialize};

const LABEL_LIMIT: usize = 64;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeviceClass {
    #[default]
    Phone,
    Desktop,
    Host,
}

#[cfg(feature = "client")]
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkerGrant {
    /// Stable ID of the OX host that redeemed this invitation.
    pub source: String,
    pub may_launch: bool,
    /// Receiver-side grant for `/api/memory/sync`. New links start with it
    /// on. A link stored without the field reads as `false`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub may_sync_memory: bool,
    /// Whether this destination accepts session moves from the source. New
    /// links start with it on. A link stored without the field reads as `false`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub may_accept_moves: bool,
    /// Allows the linked source to use the owner's routine definitions and runs.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub may_manage_routines: bool,
    /// Agents on the linked source may open shells on this host and run
    /// commands in them with no further prompt, like a saved SSH key. Only
    /// an invitation that granted commands, or the receiving operator, turns
    /// it on. It never follows from `may_launch`, nor implies it. A link
    /// stored without the field reads as `false`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub may_run_commands: bool,
    pub ceiling: ox_desk_core::modes::Level,
}

/// Operator guidance and selection preferences for one incoming host link.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostUse {
    #[serde(default)]
    pub by_name: bool,
    #[serde(default)]
    pub note: String,
}

/// A receiving host's acknowledged pause for linked work.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostPause {
    pub until: Option<i64>,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PauseLength {
    Hour,
    Day,
    UntilResumed,
}

impl HostPause {
    pub fn label(self) -> String {
        let Some(until) = self.until else {
            return "Paused until resumed".into();
        };
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_secs() as i64);
        let minutes = (until.saturating_sub(now).max(0) as u64).div_ceil(60);
        if minutes == 0 {
            "Paused · waiting for host to resume".into()
        } else if minutes < 60 {
            format!("Paused · {minutes} min left")
        } else {
            format!("Paused · {} h left", minutes.div_ceil(60))
        }
    }
}

/// Only sent to an authenticated operator settings client. Worker discovery
/// has a separate label-only projection.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct ProjectCheck {
    pub project: std::path::PathBuf,
    pub label: String,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Device {
    #[serde(default)]
    pub class: DeviceClass,
    #[cfg(feature = "client")]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worker: Option<WorkerGrant>,
    #[serde(default)]
    pub terminal: bool,
    pub id: String,
    pub label: String,
    /// Which door the device paired through. Every device paired today has
    /// `iroh_link::LOGIN`; any other value is a pairing made through
    /// Tailscale, which the host drops when it loads its registry.
    pub login: String,
    #[serde(default)]
    pub last_used: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paired_at: Option<i64>,
    #[serde(flatten)]
    pub client: ClientIdentity,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub push_alerts: bool,
}

/// A device the host dropped because it had paired through Tailscale. Listed
/// so the operator learns why it stopped working and pairs it again.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LegacyPairing {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub id: String,
    pub label: String,
    #[serde(default)]
    pub class: DeviceClass,
    /// When the host dropped it. The note is kept as long as an unused
    /// pairing would have been.
    #[serde(default)]
    pub dropped_at: i64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClientIdentity {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub platform: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_version: Option<String>,
}

impl ClientIdentity {
    pub fn new(platform: Option<&str>, app_version: Option<&str>) -> Self {
        fn field(value: Option<&str>) -> Option<String> {
            let value = value?.trim();
            (!value.is_empty()
                && value.len() <= 128
                && value
                    .bytes()
                    .all(|byte| byte.is_ascii_graphic() || byte == b' '))
            .then(|| value.to_owned())
        }
        Self {
            platform: field(platform),
            app_version: field(app_version),
        }
    }

    #[cfg(all(feature = "server", not(any(target_os = "ios", target_os = "android"))))]
    pub(crate) fn differs_from(&self, reported: &Self) -> bool {
        (reported.platform.is_some() && self.platform != reported.platform)
            || (reported.app_version.is_some() && self.app_version != reported.app_version)
    }

    #[cfg(all(feature = "server", not(any(target_os = "ios", target_os = "android"))))]
    pub(crate) fn refresh(&mut self, reported: Self) {
        if reported.platform.is_some() {
            self.platform = reported.platform;
        }
        if reported.app_version.is_some() {
            self.app_version = reported.app_version;
        }
    }
}

#[cfg(feature = "client")]
pub(crate) const PLATFORM_HEADER: &str = "x-ox-client-platform";
#[cfg(feature = "client")]
pub(crate) const VERSION_HEADER: &str = "x-ox-client-version";

pub fn platform() -> &'static str {
    match std::env::consts::OS {
        "ios" => "iOS",
        "android" => "Android",
        "macos" => "macOS",
        "linux" => "Linux",
        os => os,
    }
}

pub fn pairing_label(name: &str, fallback: &str) -> String {
    let platform = platform();
    let name: String = name.chars().filter(|c| !c.is_control()).collect();
    let name = if name.trim().is_empty() {
        fallback
    } else {
        name.trim()
    };
    let name: String = name
        .chars()
        .take(LABEL_LIMIT - 3 - platform.chars().count())
        .collect();
    format!("{} · {platform}", name.trim_end())
}

pub fn valid_label(label: &str) -> bool {
    !label.trim().is_empty()
        && label.chars().count() <= LABEL_LIMIT
        && !label.chars().any(char::is_control)
}

impl DeviceClass {
    pub fn label(self) -> &'static str {
        match self {
            Self::Phone => "Phone",
            Self::Desktop => "Desktop",
            Self::Host => "Worker host",
        }
    }
}

impl Device {
    pub fn title(&self) -> String {
        format!("{} · {}", self.label, self.class.label())
    }

    pub fn details(&self, now: i64) -> String {
        let elapsed = now.saturating_sub(self.last_used);
        let mut parts = vec![if self.last_used <= 0 {
            "Last used unknown".to_owned()
        } else {
            match elapsed {
                ..60 => "Last used just now".to_owned(),
                60..3_600 => format!("Last used {} min ago", elapsed / 60),
                3_600..86_400 => format!("Last used {} h ago", elapsed / 3_600),
                seconds => format!("Last used {} d ago", seconds / 86_400),
            }
        }];
        if let Some(date) = self.paired_at.and_then(|at| date(at, now)) {
            parts.push(format!("Paired {date}"));
        }
        match (&self.client.platform, &self.client.app_version) {
            (Some(platform), Some(version)) => parts.push(format!("{platform} · OX {version}")),
            (Some(platform), None) => parts.push(platform.clone()),
            (None, Some(version)) => parts.push(format!("OX {version}")),
            (None, None) => {}
        }
        if self.push_alerts {
            parts.push("Push alerts on".to_owned());
        }
        parts.join(" · ")
    }
}

impl LegacyPairing {
    pub fn dropped(&self, now: i64) -> String {
        date(self.dropped_at, now).map_or_else(
            || "Dropped date unknown".to_owned(),
            |date| format!("Dropped {date}"),
        )
    }
}

fn date(timestamp: i64, now: i64) -> Option<String> {
    use chrono::{DateTime, Datelike as _};
    let date = DateTime::from_timestamp(timestamp, 0).filter(|_| timestamp > 0)?;
    let same_year = DateTime::from_timestamp(now, 0).is_some_and(|now| now.year() == date.year());
    Some(
        date.format(if same_year { "%-d %b" } else { "%-d %b %Y" })
            .to_string(),
    )
}

pub fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}

pub fn sort_by_last_used(devices: &mut [Device]) {
    devices.sort_by(|a, b| b.last_used.cmp(&a.last_used).then(a.id.cmp(&b.id)));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pairing_labels_preserve_the_platform_and_fit_the_host_limit() {
        let label = pairing_label(&format!("  \n{} ", "é".repeat(80)), "Phone");
        assert_eq!(label.chars().count(), 64);
        assert!(label.ends_with(&format!(" · {}", platform())));
        assert!(valid_label(&label));
        assert_eq!(
            pairing_label("\t", "Phone"),
            format!("Phone · {}", platform())
        );
        assert!(!valid_label(&"é".repeat(65)));
        assert!(!valid_label("a\nb"));
    }

    #[test]
    fn lists_show_time_and_optional_metadata() {
        let now = 1_765_000_000;
        let device: Device = serde_json::from_value(serde_json::json!({
            "id": "phone", "label": "Pocket", "login": "ox-iroh",
            "last_used": now - 300, "paired_at": 1_764_720_000,
            "platform": "iOS", "app_version": "1.2.3", "push_alerts": true
        }))
        .unwrap();
        assert_eq!(device.title(), "Pocket · Phone");
        assert_eq!(
            device.details(now),
            "Last used 5 min ago · Paired 3 Dec · iOS · OX 1.2.3 · Push alerts on"
        );
    }
}
