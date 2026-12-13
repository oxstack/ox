//! State and small, testable formatters for the Settings screen.
//!
//! The screen itself stays in `mobile.rs`; this module holds the pieces that
//! benefit from host tests: the inline confirmation state and the disclosure
//! summaries the grouped rows show.
use crate::arcade::Tone;

/// A two-step confirmation for an action that cannot be undone. Arming is a
/// separate tap from the one that performs it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Confirm {
    armed: bool,
}

impl Confirm {
    pub(crate) fn is_armed(self) -> bool {
        self.armed
    }

    pub(crate) fn arm(&mut self) {
        self.armed = true;
    }

    pub(crate) fn cancel(&mut self) {
        self.armed = false;
    }

    /// Consume an armed confirmation. Returns false when the caller did not arm
    /// it, so a stray tap cannot perform the action.
    pub(crate) fn take(&mut self) -> bool {
        std::mem::take(&mut self.armed)
    }
}

#[derive(Default)]
pub(crate) struct SettingsUi {
    pub(crate) remove_paired_host: Confirm,
}

/// What the host actually told us about one agent account. The Settings row
/// renders this, never the prose the sign-in screen shows.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct AccountState {
    pub(crate) signed_in: bool,
    pub(crate) checking: bool,
    pub(crate) error: Option<String>,
    /// The host cannot be asked, so no account claim is safe.
    pub(crate) unavailable: bool,
    /// The host signs in with an account it already owns (Antigravity's Google
    /// account), which this phone cannot verify as a connection of its own.
    pub(crate) host_managed: bool,
}

/// The pill beside a saved agent account, from structured state.
pub(crate) fn account_status(state: &AccountState) -> (&'static str, Tone) {
    if state.error.is_some() {
        ("UNAVAILABLE", Tone::Error)
    } else if state.checking {
        ("CHECKING", Tone::Warning)
    } else if state.unavailable {
        ("OFFLINE", Tone::Muted)
    } else if state.host_managed {
        ("HOST ACCOUNT", Tone::Accent)
    } else if state.signed_in {
        ("CONNECTED", Tone::Success)
    } else {
        ("SIGN IN", Tone::Muted)
    }
}

pub(crate) fn running_summary(count: Option<usize>) -> String {
    match count {
        None => "No process list read yet".to_owned(),
        Some(0) => "No running processes".to_owned(),
        Some(1) => "1 running process".to_owned(),
        Some(n) => format!("{n} running processes"),
    }
}

pub(crate) fn devices_summary(paired: Option<usize>, pending: usize) -> String {
    let Some(paired) = paired else {
        return "Review this phone's pairings".to_owned();
    };
    let mut summary = format!(
        "{paired} paired {}",
        if paired == 1 { "device" } else { "devices" }
    );
    if pending > 0 {
        summary.push_str(&format!(
            " · {pending} pending {}",
            if pending == 1 { "request" } else { "requests" }
        ));
    }
    summary
}

pub(crate) fn routes_summary(routes: usize) -> String {
    match routes {
        0 => "No routes reported".to_owned(),
        1 => "1 route available".to_owned(),
        n => format!("{n} routes available"),
    }
}

pub(crate) fn starred_summary(count: usize) -> String {
    match count {
        0 => "No starred models yet".to_owned(),
        1 => "1 starred model".to_owned(),
        n => format!("{n} starred models"),
    }
}

pub(crate) fn web_search_summary(enabled: Option<bool>) -> String {
    match enabled {
        Some(true) => "On · Brave".to_owned(),
        Some(false) => "Off".to_owned(),
        None => "Brave Search for agents".to_owned(),
    }
}

pub(crate) fn updates_summary(installed: Option<&str>, busy: bool, scheduled: bool) -> String {
    if busy {
        return "Checking the host…".to_owned();
    }
    match (installed, scheduled) {
        (Some(version), true) => format!("v{version} · update when idle"),
        (Some(version), false) => format!("Installed v{version}"),
        (None, _) => "Check for host updates".to_owned(),
    }
}

/// The All hosts overview row: how many paired hosts it includes, the idle
/// window and the idle rows per host.
pub(crate) fn all_hosts_summary(
    included: usize,
    paired: usize,
    limits: ox_desk_core::overview::Limits,
) -> String {
    let hosts = if included == paired {
        format!("{paired} {}", if paired == 1 { "host" } else { "hosts" })
    } else {
        format!("{included} of {paired} hosts")
    };
    let window = limits.idle_window_label().unwrap_or("custom window");
    let rows = match limits.idle_per_host {
        0 => "no idle rows".to_owned(),
        n => format!("{n} per host"),
    };
    format!("{hosts} · {window} · {rows}")
}

/// The idle rows choice as Settings lists it.
pub(crate) fn idle_rows_label(rows: usize) -> String {
    match rows {
        0 => "None".to_owned(),
        1 => "1 per host".to_owned(),
        n => format!("{n} per host"),
    }
}

/// What a screen reader says for a host order control: the move and where
/// the host is now.
pub(crate) fn move_host_label(name: &str, up: bool, position: usize, total: usize) -> String {
    let direction = if up { "up" } else { "down" };
    format!("Move {name} {direction}. It is {position} of {total}.")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn removing_a_paired_host_needs_an_armed_confirmation() {
        let mut ui = SettingsUi::default();
        assert!(!ui.remove_paired_host.take());
        ui.remove_paired_host.arm();
        assert!(ui.remove_paired_host.is_armed());
        ui.remove_paired_host.cancel();
        assert!(!ui.remove_paired_host.is_armed());
        ui.remove_paired_host.arm();
        assert!(ui.remove_paired_host.take());
        assert!(!ui.remove_paired_host.take());
    }

    #[test]
    fn deleting_a_project_needs_an_armed_confirmation() {
        let mut confirm = Confirm::default();
        assert!(!confirm.take());
        confirm.arm();
        assert!(confirm.is_armed());
        assert!(confirm.take());
        assert!(!confirm.is_armed());
    }

    #[test]
    fn account_pills_reflect_structured_host_state() {
        assert_eq!(
            account_status(&AccountState {
                signed_in: true,
                ..Default::default()
            }),
            ("CONNECTED", Tone::Success)
        );
        assert_eq!(
            account_status(&AccountState::default()),
            ("SIGN IN", Tone::Muted)
        );
        assert_eq!(
            account_status(&AccountState {
                checking: true,
                ..Default::default()
            }),
            ("CHECKING", Tone::Warning)
        );
        assert_eq!(
            account_status(&AccountState {
                host_managed: true,
                ..Default::default()
            }),
            ("HOST ACCOUNT", Tone::Accent)
        );
        assert_eq!(
            account_status(&AccountState {
                unavailable: true,
                ..Default::default()
            }),
            ("OFFLINE", Tone::Muted)
        );
        assert_eq!(
            account_status(&AccountState {
                error: Some("Could not read accounts.".into()),
                ..Default::default()
            }),
            ("UNAVAILABLE", Tone::Error)
        );
    }

    #[test]
    fn the_all_hosts_summary_names_hosts_window_and_rows() {
        use ox_desk_core::overview::Limits;
        assert_eq!(
            all_hosts_summary(3, 3, Limits::default()),
            "3 hosts · 24 hours · 3 per host"
        );
        assert_eq!(
            all_hosts_summary(2, 3, Limits::from_persisted(Some(3600), Some(0))),
            "2 of 3 hosts · 1 hour · no idle rows"
        );
        assert_eq!(
            all_hosts_summary(1, 1, Limits::from_persisted(Some(7 * 86_400), Some(10))),
            "1 host · 7 days · 10 per host"
        );
        assert_eq!(idle_rows_label(0), "None");
        assert_eq!(idle_rows_label(5), "5 per host");
        assert_eq!(
            move_host_label("Yoga", true, 2, 3),
            "Move Yoga up. It is 2 of 3."
        );
    }

    #[test]
    fn disclosure_summaries_are_short_and_count_correctly() {
        assert_eq!(running_summary(None), "No process list read yet");
        assert_eq!(running_summary(Some(0)), "No running processes");
        assert_eq!(running_summary(Some(1)), "1 running process");
        assert_eq!(running_summary(Some(3)), "3 running processes");
        assert_eq!(devices_summary(None, 0), "Review this phone's pairings");
        assert_eq!(devices_summary(Some(1), 0), "1 paired device");
        assert_eq!(
            devices_summary(Some(3), 2),
            "3 paired devices · 2 pending requests"
        );
        assert_eq!(routes_summary(1), "1 route available");
        assert_eq!(starred_summary(2), "2 starred models");
        assert_eq!(web_search_summary(None), "Brave Search for agents");
        assert_eq!(web_search_summary(Some(false)), "Off");
        assert_eq!(web_search_summary(Some(true)), "On · Brave");
        assert_eq!(
            updates_summary(Some("1.2.3"), false, false),
            "Installed v1.2.3"
        );
        assert_eq!(
            updates_summary(Some("1.2.3"), false, true),
            "v1.2.3 · update when idle"
        );
    }
}
