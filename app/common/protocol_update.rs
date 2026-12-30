//! Recovery for an incompatible session socket. Settings travels independently.
//! Keep the host's reply visible during a restart and only ever retry reads.
use ox_desk_core::host_protocol::{MIN_VERSION, VERSION};
use ox_host_web::host_updates::{Command, Status};
use std::io;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mismatch {
    Host(u32),
    Client(u32),
}

impl Mismatch {
    /// Released hosts report rejection as a plain Server::Error. Match only
    /// the protocol diagnostics, never a generic disconnect or missing feature.
    pub fn parse(message: &str) -> Option<Self> {
        let number = |prefix: &str| -> Option<u32> {
            message
                .split_once(prefix)?
                .1
                .split(|c: char| !c.is_ascii_digit())
                .next()?
                .parse()
                .ok()
        };
        if let Some(host) = number("The running OX session host speaks protocol ")
            .or_else(|| number("The host runs OX protocol "))
            .filter(|h| *h < MIN_VERSION)
        {
            return Some(Self::Host(host));
        }
        if number("This client speaks OX protocol ")
            .or_else(|| number("This phone runs OX protocol "))
            == Some(VERSION)
        {
            return number("older than the session host's ")
                .or_else(|| number("older than the host's "))
                .filter(|h| *h > VERSION)
                .map(Self::Client);
        }
        None
    }

    pub fn explanation(self, instructions: &str) -> String {
        match self {
            Self::Host(v) => format!(
                "This host uses protocol {v}. Sessions need protocol {MIN_VERSION} or later."
            ),
            Self::Client(v) => format!(
                "This host uses protocol {v}. This app supports up to {VERSION}. {instructions}"
            ),
        }
    }
}

#[derive(Default)]
pub struct Recovery {
    pub mismatch: Option<Mismatch>,
    pub dismissed: bool,
    pub status: Option<Status>,
    pub error: Option<String>,
    pub busy: bool,
    pub updating: bool,
    saved: bool,
    failures: u32,
}

impl Recovery {
    pub fn observe(&mut self, mismatch: Option<Mismatch>) -> bool {
        if self.mismatch == mismatch || self.busy || (self.updating && mismatch.is_some()) {
            return false;
        }
        *self = Self {
            mismatch,
            ..Self::default()
        };
        matches!(mismatch, Some(Mismatch::Host(_)))
    }

    pub fn retry(&mut self, error: &mut Option<String>) {
        self.dismissed = false;
        if error.as_deref().and_then(Mismatch::parse).is_some() {
            *error = None;
        }
    }

    pub fn poll_delay(&self) -> std::time::Duration {
        std::time::Duration::from_secs((3 << self.failures.min(4)).min(30))
    }

    pub fn primary_update(&self) -> bool {
        !self.dismissed
            && self
                .actions()
                .iter()
                .any(|(_, _, cmd)| matches!(cmd, Command::UpdateNow))
    }

    pub fn actions(&self) -> Vec<(&'static str, &'static str, Command)> {
        if !matches!(self.mismatch, Some(Mismatch::Host(_))) {
            return vec![];
        }
        if self.error.is_some() {
            return vec![("protocol-check-update", "Check status", Command::Status)];
        }
        if !self.status.as_ref().is_some_and(|s| s.managed) {
            return vec![];
        }
        vec![
            ("protocol-update-now", "Update host now", Command::UpdateNow),
            (
                "protocol-update-idle",
                "Update when idle",
                Command::UpdateWhenIdle,
            ),
        ]
    }

    pub fn label(&self) -> &'static str {
        if self.error.is_some() {
            "CHECK HOST"
        } else if self.saved
            && self
                .status
                .as_ref()
                .is_some_and(|s| s.message.starts_with("Update scheduled"))
        {
            "SAVED"
        } else if self.updating {
            "UPDATING"
        } else if self.busy {
            "SYNCING"
        } else if matches!(self.mismatch, Some(Mismatch::Client(_))) {
            "UPDATE APP"
        } else {
            "UPDATE HOST"
        }
    }

    pub fn enabled(&self) -> bool {
        !self.busy && !self.updating
    }

    pub fn begin(&mut self, command: Command) {
        self.busy = true;
        self.error = None;
        self.updating |= !matches!(command, Command::Status);
    }

    /// Returns true to schedule another status read. Never replay a write
    /// when the host may have restarted before acknowledging the request.
    pub fn finish(&mut self, command: Command, result: io::Result<Status>) -> bool {
        self.busy = false;
        match result {
            Ok(status) => {
                self.failures = 0;
                self.saved |= matches!(command, Command::UpdateWhenIdle);
                self.updating = ox_host_web::host_updates::status_in_progress(&status);
                self.status = Some(status);
            }
            Err(e) => {
                self.failures += 1;
                if !matches!(command, Command::Status) {
                    self.error = Some(format!(
                        "Update outcome unknown. Check status before trying again. {e}"
                    ));
                    self.updating = false;
                } else if !self.updating || self.failures >= 8 {
                    self.error = Some(format!(
                        "Cannot read updates. Restart the installed host with ox host restart or update OX on that machine. {e}"
                    ));
                    self.updating = false;
                }
            }
        }
        if self.error.is_some() {
            self.dismissed = false;
        }
        self.updating
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ox_desk_core::host_protocol::version_mismatch;
    use ox_host_web::host_updates::{Channel, Mode, request};

    #[test]
    fn retry_reopens_a_dismissed_mismatch_and_clears_only_protocol_errors() {
        let mut card = Recovery::default();
        let mut error = Some(version_mismatch(11, VERSION));
        let mismatch = error.as_deref().and_then(Mismatch::parse);
        assert!(card.observe(mismatch));
        card.dismissed = true;
        card.retry(&mut error);
        assert!(error.is_none());
        card.observe(mismatch);
        assert!(!card.dismissed);
        assert_eq!(card.mismatch, Some(Mismatch::Host(11)));
        let mut other = Some("Offline".into());
        card.retry(&mut other);
        assert_eq!(other.as_deref(), Some("Offline"));
    }

    #[test]
    fn losing_a_write_reply_reopens_a_closed_card() {
        let mut card = Recovery::default();
        card.observe(Some(Mismatch::Host(11)));
        card.begin(Command::UpdateNow);
        card.dismissed = true;
        assert!(!card.finish(Command::UpdateNow, Err(io::Error::other("lost reply"))));
        assert!(!card.dismissed);
        assert!(
            card.error
                .as_deref()
                .unwrap()
                .contains("Update outcome unknown")
        );
        assert!(!card.primary_update());
    }

    #[test]
    fn restart_backoff_stops_when_an_external_upgrade_clears_the_mismatch() {
        let mut card = Recovery::default();
        card.observe(Some(Mismatch::Host(11)));
        card.updating = true;
        for seconds in [3, 6, 12, 24, 30, 30] {
            assert_eq!(card.poll_delay().as_secs(), seconds);
            card.begin(Command::Status);
            assert!(card.finish(Command::Status, Err(io::Error::other("restarting"))));
        }
        assert!(!card.observe(None));
        assert!(card.mismatch.is_none());
        assert!(!card.updating);
    }

    #[test]
    fn recovery_offers_signed_actions_only_for_managed_older_hosts() {
        let mut card = Recovery::default();
        assert_eq!(Mismatch::parse("Host offline"), None);
        assert!(!card.observe(Mismatch::parse(&version_mismatch(14, 13))));
        assert_eq!(card.label(), "UPDATE APP");
        assert!(
            card.mismatch
                .unwrap()
                .explanation("Update app")
                .contains("Update app")
        );
        card.dismissed = true;
        assert!(card.actions().is_empty());
        assert!(card.observe(Mismatch::parse(&version_mismatch(11, 13))));
        assert!(!card.dismissed);
        assert!(card.actions().is_empty());
        let mut status = Status {
            managed: false,
            installed: "old".into(),
            mode: Mode::Manual,
            channel: Channel::Stable,
            scheduled: false,
            message: String::new(),
        };
        card.finish(Command::Status, Ok(status.clone()));
        assert!(card.actions().is_empty());
        status.managed = true;
        card.finish(Command::Status, Ok(status.clone()));
        assert!(card.primary_update());
        card.dismissed = true;
        assert!(!card.primary_update());
        card.dismissed = false;
        let actions = card.actions();
        assert_eq!(actions.len(), 2);
        for ((_, label, cmd), (expected, tag)) in actions.into_iter().zip([
            ("Update host now", "update_now"),
            ("Update when idle", "update_when_idle"),
        ]) {
            assert_eq!(label, expected);
            assert_eq!(
                request(cmd),
                serde_json::json!({"action":"host_update","command":{"type":tag}})
            );
            card.begin(cmd);
            assert!(!card.enabled());
            status.scheduled = true;
            if matches!(cmd, Command::UpdateWhenIdle) {
                status.message = "Update scheduled for the next idle point".into();
            }
            assert!(card.finish(cmd, Ok(status.clone())));
            assert_eq!(
                card.label(),
                if matches!(cmd, Command::UpdateWhenIdle) {
                    "SAVED"
                } else {
                    "UPDATING"
                }
            );
            assert!(card.finish(Command::Status, Err(io::Error::other("restarting"))));
            status.scheduled = false;
            status.message.clear();
            assert!(!card.finish(Command::Status, Ok(status.clone())));
            assert!(card.enabled());
        }
        card.begin(Command::UpdateNow);
        assert!(!card.finish(Command::UpdateNow, Err(io::Error::other("lost reply"))));
        assert!(matches!(
            card.actions().as_slice(),
            [(_, _, Command::Status)]
        ));
    }
}
