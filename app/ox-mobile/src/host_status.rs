//! Presentation of paired host status and fleet telemetry on the phone.

use ox_desk_core::host_protocol::HostResources;
use std::io;

pub(crate) fn resource_summary(resources: &HostResources) -> String {
    const GIB: f64 = 1_073_741_824.0;
    let mut readings = Vec::new();
    if let Some(cpu) = resources
        .cpu_usage_percent
        .filter(|cpu| (0.0..=100.0).contains(cpu))
    {
        readings.push(format!("CPU {cpu:.0}%"));
    } else if resources.load_one_minute.is_finite() && resources.load_one_minute >= 0.0 {
        readings.push(format!("Load {:.2}", resources.load_one_minute));
    }
    if resources.total_memory > 0 {
        let available = resources.available_memory.min(resources.total_memory) as f64 / GIB;
        let total = resources.total_memory as f64 / GIB;
        readings.push(format!("RAM {available:.1} / {total:.1} GiB free"));
    }
    readings.join(" · ")
}

#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct ActivityCounts {
    pub approvals: usize,
    pub running: usize,
}

pub(crate) fn activity_counts(
    scopes: Vec<ox_desk_core::host_protocol::ScopeState>,
) -> ActivityCounts {
    use ox_desk_core::live_catalog::{LiveCatalogEvent, decode_snapshot};
    let mut counts = ActivityCounts::default();
    let mut archived = std::collections::HashSet::new();
    let mut waiting = std::collections::HashSet::new();
    let Ok(()) = decode_snapshot(scopes, |event| {
        match event {
            LiveCatalogEvent::Archived(_, ids) => archived = ids,
            LiveCatalogEvent::Waiting(_, ids) => waiting = ids,
            LiveCatalogEvent::DraftWaiting(_, pending) => counts.approvals += usize::from(pending),
            LiveCatalogEvent::Replace(_, sessions) => {
                for session in sessions {
                    if !archived.contains(&session.id) {
                        if waiting.contains(&session.id) {
                            counts.approvals += 1;
                        }
                        if crate::defined_projects::session_status(&session.status, false)
                            == crate::defined_projects::Status::Live
                        {
                            counts.running += 1;
                        }
                    }
                }
                archived.clear();
                waiting.clear();
            }
            _ => {}
        }
        Ok::<_, std::convert::Infallible>(())
    });
    counts
}

/// The most characters of a host-supplied label this screen shows.
const MAX_LABEL_CHARS: usize = 64;

pub(crate) const DOCTOR_HINT: &str = "For detailed checks, run `ox host doctor` on the host.";

/// One presentation-safe view of the paired host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ConnectionOverview {
    name: Option<String>,
    version: Option<String>,
    protocol: u32,
    workers: Option<usize>,
}

impl ConnectionOverview {
    pub(crate) fn new(
        name: Option<&str>,
        version: Option<&str>,
        protocol: u32,
        workers: Option<usize>,
    ) -> Self {
        Self {
            name: name.and_then(label),
            version: version.and_then(label),
            protocol,
            workers,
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
            "Couldn’t reach the host. Check that OX is running there and your phone is online, then try again."
        }
        io::ErrorKind::PermissionDenied => {
            "The host refused this connection. Check whether this phone is still paired."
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
    fn resources_distinguish_measured_cpu_from_legacy_load() {
        let mut resources: HostResources = serde_json::from_value(serde_json::json!({
            "os": "linux", "arch": "aarch64", "cpus": 8,
            "total_memory": 17_179_869_184_u64, "available_memory": 8_589_934_592_u64,
            "load_one_minute": 1.25, "running_workers": 2
        }))
        .unwrap();
        assert_eq!(
            resource_summary(&resources),
            "Load 1.25 · RAM 8.0 / 16.0 GiB free"
        );
        resources.cpu_usage_percent = Some(27.0);
        assert_eq!(
            resource_summary(&resources),
            "CPU 27% · RAM 8.0 / 16.0 GiB free"
        );
    }

    #[test]
    fn fleet_counts_only_visible_work_and_keeps_draft_approvals() {
        use ox_desk_core::{
            host_protocol::{Scope, ScopeState, SessionView},
            runtime::Route,
        };
        let row = |id: &str, status: &str| SessionView {
            id: id.into(),
            title: id.into(),
            status: status.into(),
            parent: None,
            updated_at: 0,
            capabilities: Vec::new(),
            detail: serde_json::Value::Null,
        };
        let activity = activity_counts(vec![ScopeState {
            scope: Scope {
                project: "/repo".into(),
                route: Route::CODEX_SUBSCRIPTION,
            },
            connection: String::new(),
            capabilities: Vec::new(),
            sessions: vec![
                row("running", "running"),
                row("approval", "idle"),
                row("archived", "running"),
            ],
            asks: Vec::new(),
            transcripts: Default::default(),
            detail: serde_json::json!({
                "archived": ["archived"],
                "request_threads": ["approval", "archived", "missing"],
                "draft_requests": ["draft"]
            }),
            synced: Default::default(),
        }]);
        assert_eq!(
            activity,
            ActivityCounts {
                approvals: 2,
                running: 1
            }
        );
    }

    #[test]
    fn labels_stay_single_line_and_drop_control_characters() {
        let overview = ConnectionOverview::new(
            Some("  Studio\nHost\u{202e}  "),
            Some("0.1.0\tbuild"),
            7,
            None,
        );
        assert_eq!(overview.host(), "Studio Host");
        assert_eq!(overview.version(), Some("0.1.0 build"));
    }

    #[test]
    fn empty_labels_are_not_shown() {
        let overview = ConnectionOverview::new(Some(" \n "), Some("\u{200e}"), 7, None);
        assert_eq!(overview.host(), "This host");
        assert_eq!(overview.version(), None);
    }

    #[test]
    fn a_long_label_is_bounded() {
        let overview = ConnectionOverview::new(Some(&"a".repeat(500)), None, 7, None);
        assert_eq!(overview.host().chars().count(), MAX_LABEL_CHARS);
    }

    #[test]
    fn a_truncated_label_does_not_end_in_whitespace() {
        let long = format!("{}   {}", "a".repeat(MAX_LABEL_CHARS - 1), "tail");
        let overview = ConnectionOverview::new(Some(&long), None, 7, None);
        assert!(overview.host().chars().count() <= MAX_LABEL_CHARS);
        assert!(!overview.host().ends_with(' '));
    }

    #[test]
    fn worker_counts_are_described_in_plain_words() {
        let described = |workers| ConnectionOverview::new(None, None, 7, Some(workers));
        assert_eq!(
            described(0).workers().as_deref(),
            Some("No workers running")
        );
        assert_eq!(described(1).workers().as_deref(), Some("1 worker running"));
        assert_eq!(described(4).workers().as_deref(), Some("4 workers running"));
        assert_eq!(ConnectionOverview::new(None, None, 7, None).workers(), None);
    }

    #[test]
    fn the_version_and_negotiated_protocol_are_distinct() {
        let overview = ConnectionOverview::new(Some("Studio"), Some("0.1.0"), 6, None);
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
            assert!(message.contains("OX is running there"));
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
    }
}
