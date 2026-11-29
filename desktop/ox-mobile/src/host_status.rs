//! The active host's connection summary for the phone.
//!
//! Only fields the host projects for presentation cross into this module: its
//! profile name, its build version, the protocol the phone and host agreed on,
//! and how many workers it runs. The rest of the host status (resources,
//! account usage, labels, ids and error logs) stays in the transport and is
//! never shown. The detailed checks remain `ox host doctor` on the host.

use std::io;

/// The most characters of a host-supplied label this screen shows.
const MAX_LABEL_CHARS: usize = 64;

pub(crate) const DOCTOR_HINT: &str = "For detailed checks, run `ox host doctor` on the host.";

pub(crate) const NO_LIVE_STATUS: &str =
    "This host does not send live status. Update OX on the host, then check again.";

/// One presentation-safe view of the paired host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ConnectionOverview {
    name: Option<String>,
    version: Option<String>,
    protocol: u32,
    workers: Option<usize>,
    /// True when the host answered `WatchHost`, so this is its live status.
    live: bool,
}

impl ConnectionOverview {
    pub(crate) fn new(
        name: Option<&str>,
        version: Option<&str>,
        protocol: u32,
        workers: Option<usize>,
        live: bool,
    ) -> Self {
        Self {
            name: name.and_then(label),
            version: version.and_then(label),
            protocol,
            workers,
            live,
        }
    }

    /// The host's profile name, or a plain fallback when it has none.
    pub(crate) fn host(&self) -> &str {
        self.name.as_deref().unwrap_or("This host")
    }

    pub(crate) fn version(&self) -> Option<&str> {
        self.version.as_deref()
    }

    pub(crate) fn protocol(&self) -> u32 {
        self.protocol
    }

    pub(crate) fn workers(&self) -> Option<String> {
        self.workers.map(|workers| match workers {
            0 => "No workers running".to_owned(),
            1 => "1 worker running".to_owned(),
            count => format!("{count} workers running"),
        })
    }

    pub(crate) fn live(&self) -> bool {
        self.live
    }
}

/// Keep a short, single-line host label. Control and bidirectional formatting
/// characters are dropped, whitespace collapses, and the result is capped so a
/// malformed host cannot stretch the layout.
fn label(value: &str) -> Option<String> {
    let mut label = String::new();
    let mut characters = 0;
    let mut pending_space = false;
    for character in value.chars() {
        if character.is_whitespace() {
            pending_space = !label.is_empty();
            continue;
        }
        if character.is_control() || is_bidi_control(character) {
            continue;
        }
        if pending_space && characters < MAX_LABEL_CHARS {
            label.push(' ');
            characters += 1;
        }
        pending_space = false;
        if characters >= MAX_LABEL_CHARS {
            break;
        }
        label.push(character);
        characters += 1;
    }
    let end = label.trim_end().len();
    label.truncate(end);
    (!label.is_empty()).then_some(label)
}

fn is_bidi_control(character: char) -> bool {
    matches!(
        character,
        '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'
    )
}

/// A user-facing reason the check failed. Only the error kind is used, so a
/// host's own error text (which can carry paths or internals) is never shown.
pub(crate) fn connection_error(kind: io::ErrorKind) -> &'static str {
    match kind {
        io::ErrorKind::NotConnected
        | io::ErrorKind::ConnectionAborted
        | io::ErrorKind::ConnectionRefused
        | io::ErrorKind::ConnectionReset
        | io::ErrorKind::BrokenPipe
        | io::ErrorKind::TimedOut
        | io::ErrorKind::UnexpectedEof => {
            "Couldn’t reach the host. Check that OX is running and your phone is connected to Tailscale, then try again."
        }
        io::ErrorKind::Unsupported => {
            "This host does not offer a connection status. Update OX on the host, then try again."
        }
        _ => {
            "The host did not answer. Try again, and run `ox host doctor` on the host if it keeps failing."
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels_stay_single_line_and_drop_control_characters() {
        let overview = ConnectionOverview::new(
            Some("  Studio\nHost\u{202e}  "),
            Some("0.1.0\tbuild"),
            7,
            None,
            true,
        );
        assert_eq!(overview.host(), "Studio Host");
        assert_eq!(overview.version(), Some("0.1.0 build"));
    }

    #[test]
    fn empty_labels_are_not_shown() {
        let overview = ConnectionOverview::new(Some(" \n "), Some("\u{200e}"), 7, None, false);
        assert_eq!(overview.host(), "This host");
        assert_eq!(overview.version(), None);
    }

    #[test]
    fn a_long_label_is_bounded() {
        let overview = ConnectionOverview::new(Some(&"a".repeat(500)), None, 7, None, true);
        assert_eq!(overview.host().chars().count(), MAX_LABEL_CHARS);
    }

    #[test]
    fn a_truncated_label_does_not_end_in_whitespace() {
        let long = format!("{}   {}", "a".repeat(MAX_LABEL_CHARS - 1), "tail");
        let overview = ConnectionOverview::new(Some(&long), None, 7, None, true);
        assert!(overview.host().chars().count() <= MAX_LABEL_CHARS);
        assert!(!overview.host().ends_with(' '));
    }

    #[test]
    fn worker_counts_are_described_in_plain_words() {
        let described = |workers| ConnectionOverview::new(None, None, 7, Some(workers), true);
        assert_eq!(
            described(0).workers().as_deref(),
            Some("No workers running")
        );
        assert_eq!(described(1).workers().as_deref(), Some("1 worker running"));
        assert_eq!(described(4).workers().as_deref(), Some("4 workers running"));
        assert_eq!(
            ConnectionOverview::new(None, None, 7, None, true).workers(),
            None
        );
    }

    #[test]
    fn an_older_host_without_live_status_is_marked_so() {
        let overview = ConnectionOverview::new(Some("Studio"), Some("0.1.0"), 6, None, false);
        assert!(!overview.live());
        assert_eq!(overview.host(), "Studio");
        assert_eq!(overview.version(), Some("0.1.0"));
        assert_eq!(overview.protocol(), 6);
    }

    #[test]
    fn unreachable_kinds_get_actionable_text() {
        for kind in [
            io::ErrorKind::NotConnected,
            io::ErrorKind::ConnectionAborted,
            io::ErrorKind::ConnectionRefused,
            io::ErrorKind::ConnectionReset,
            io::ErrorKind::BrokenPipe,
            io::ErrorKind::TimedOut,
            io::ErrorKind::UnexpectedEof,
        ] {
            let message = connection_error(kind);
            assert!(message.contains("Tailscale"));
            assert!(message.contains("try again"));
        }
    }

    #[test]
    fn unknown_errors_do_not_echo_host_internals() {
        let message = connection_error(io::ErrorKind::Other);
        assert!(!message.contains('/'));
        assert!(message.contains("ox host doctor"));
    }

    #[test]
    fn help_points_to_the_host_local_doctor() {
        assert!(DOCTOR_HINT.contains("ox host doctor"));
        assert!(!NO_LIVE_STATUS.is_empty());
    }
}
