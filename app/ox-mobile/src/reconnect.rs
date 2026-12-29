//! Recovery of a host link the phone lost: the open session's subscription and
//! the live session list. Only a transport close starts recovery. A
//! host-reported runtime error or sign-in request stays visible.
//!
//! Retries go on for as long as the screen that needs the link is in front.
//! They slow down to one every [`SLOW`], so a host that stays away costs
//! little, and start over once a link has held for [`STABLE`].

use std::time::{Duration, Instant};

const DELAYS: [Duration; 4] = [
    Duration::ZERO,
    Duration::from_secs(1),
    Duration::from_secs(3),
    Duration::from_secs(10),
];
const SLOW: Duration = Duration::from_secs(30);
/// A link that accepts a subscription and drops at once is still part of the
/// same interruption.
const STABLE: Duration = Duration::from_secs(10);
/// Attempts that fail before the app says it is offline. A phone that changes
/// network is back within these.
const QUIET: usize = 2;

/// When to try a lost link again.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Backoff {
    attempted: usize,
    opened: Option<Instant>,
    due: Option<Instant>,
}

impl Backoff {
    pub(crate) fn opened(&mut self, now: Instant) {
        self.due = None;
        self.opened = Some(now);
    }

    /// The link closed, or an attempt to open it failed.
    pub(crate) fn lost(&mut self, now: Instant) {
        if self
            .opened
            .take()
            .is_some_and(|since| now.duration_since(since) >= STABLE)
        {
            self.attempted = 0;
        }
        self.due = Some(now + DELAYS.get(self.attempted).copied().unwrap_or(SLOW));
    }

    pub(crate) fn started(&mut self) {
        self.due = None;
        self.attempted += 1;
    }

    /// The user came back to the app or asked for the link: begin again.
    pub(crate) fn restart(&mut self, now: Instant) {
        self.attempted = 0;
        self.due = self.due.map(|_| now);
    }

    /// How long until the next attempt, while one is planned.
    pub(crate) fn wait(&self, now: Instant) -> Option<Duration> {
        self.due.map(|due| due.saturating_duration_since(now))
    }

    /// The first attempts failed: say so instead of only showing progress.
    pub(crate) fn exhausted(&self) -> bool {
        self.attempted > QUIET || (self.attempted == QUIET && self.due.is_some())
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
enum Phase {
    #[default]
    Attached,
    Waiting,
    Opening,
    /// The host answered, and asking again cannot change the answer.
    Stopped,
    /// The host no longer knows this phone.
    Refused,
}

/// The open session's link.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Recovery {
    phase: Phase,
    backoff: Backoff,
}

impl Recovery {
    pub(crate) fn opened(&mut self, now: Instant) {
        self.phase = Phase::Attached;
        self.backoff.opened(now);
    }

    pub(crate) fn transport_closed(&mut self, now: Instant) {
        // The writer and the reader both report one close, and a closed
        // subscription can report another while its replacement opens.
        if self.phase == Phase::Attached {
            self.phase = Phase::Waiting;
            self.backoff.lost(now);
        }
    }

    pub(crate) fn opening(&mut self) {
        self.phase = Phase::Opening;
        self.backoff.started();
    }

    pub(crate) fn failed(&mut self, kind: std::io::ErrorKind, now: Instant) {
        self.phase = if kind == std::io::ErrorKind::PermissionDenied {
            Phase::Refused
        } else if transient(kind) {
            self.backoff.lost(now);
            Phase::Waiting
        } else {
            Phase::Stopped
        };
    }

    /// The user left the session's screens while an attempt was in flight.
    pub(crate) fn abandoned(&mut self, now: Instant) {
        if self.phase == Phase::Opening {
            self.phase = Phase::Waiting;
            self.backoff.lost(now);
        }
    }

    pub(crate) fn activated(&mut self, now: Instant) {
        if self.phase == Phase::Stopped {
            self.phase = Phase::Waiting;
            self.backoff.lost(now);
        }
        self.backoff.restart(now);
    }

    pub(crate) fn wait(&self, now: Instant) -> Option<Duration> {
        (self.phase == Phase::Waiting)
            .then(|| self.backoff.wait(now))
            .flatten()
    }

    pub(crate) fn is_opening(&self) -> bool {
        self.phase == Phase::Opening
    }

    pub(crate) fn refused(&self) -> bool {
        self.phase == Phase::Refused
    }

    /// The transport is gone, whatever happens next. A session the host ended
    /// is not in this state.
    pub(crate) fn detached(&self) -> bool {
        self.phase != Phase::Attached
    }

    /// Reconnecting for so short a time that only progress is shown.
    pub(crate) fn in_progress(&self) -> bool {
        matches!(self.phase, Phase::Waiting | Phase::Opening) && !self.backoff.exhausted()
    }

    /// The host does not answer. Attempts go on.
    pub(crate) fn offline(&self) -> bool {
        matches!(self.phase, Phase::Waiting | Phase::Opening) && self.backoff.exhausted()
    }
}

/// What the connection card says while the host does not answer.
pub(crate) fn offline_text(host: &str, seen: Option<&str>, turn_was_running: bool) -> String {
    let mut text = format!("Cannot reach {host}. OX keeps trying.");
    if let Some(seen) = seen {
        text.push_str(&format!(" Last update {seen}."));
    }
    if turn_was_running {
        text.push_str(" A turn was running when the connection dropped.");
    }
    text
}

/// What it says once the host has removed this phone. Asking again cannot help.
pub(crate) fn refused_text(host: &str) -> String {
    format!(
        "This phone is no longer paired with {host}. Run ox host pair on the host, then scan or paste the new invitation."
    )
}

/// A read that raced the phone's network coming back gets one more chance.
pub(crate) fn transient(kind: std::io::ErrorKind) -> bool {
    use std::io::ErrorKind::*;
    matches!(
        kind,
        NotConnected
            | ConnectionRefused
            | ConnectionReset
            | ConnectionAborted
            | BrokenPipe
            | UnexpectedEof
            | TimedOut
            | WouldBlock
            | HostUnreachable
            | NetworkUnreachable
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::ErrorKind;

    const SECOND: Duration = Duration::from_secs(1);

    #[test]
    fn a_host_that_is_away_is_asked_until_it_returns() {
        let mut now = Instant::now();
        let mut link = Recovery::default();
        link.opened(now);
        link.transport_closed(now + STABLE);
        now += STABLE;
        let mut waits = Vec::new();
        for _ in 0..6 {
            let wait = link.wait(now).unwrap();
            waits.push(wait.as_secs());
            now += wait;
            link.opening();
            assert!(link.wait(now).is_none(), "one attempt at a time");
            link.failed(ErrorKind::TimedOut, now);
        }
        assert_eq!(waits, [0, 1, 3, 10, 30, 30]);
        assert!(link.offline());
        link.opening();
        assert!(link.offline(), "the card stays while an attempt runs");
        link.opened(now);
        assert!(!link.detached());
    }

    #[test]
    fn the_first_attempts_show_progress_only() {
        let now = Instant::now();
        let mut link = Recovery::default();
        link.transport_closed(now);
        assert!(link.in_progress() && !link.offline());
        link.opening();
        link.failed(ErrorKind::NotConnected, now);
        link.opening();
        assert!(link.in_progress() && !link.offline());
        link.failed(ErrorKind::NotConnected, now);
        assert!(!link.in_progress() && link.offline());
    }

    #[test]
    fn a_second_drop_after_a_stable_link_starts_over_but_an_unstable_one_backs_off() {
        let now = Instant::now();
        let mut link = Recovery::default();
        link.opened(now);
        for wait in [0, 1, 3] {
            link.transport_closed(now + SECOND);
            assert_eq!(
                link.wait(now + SECOND),
                Some(Duration::from_secs(wait)),
                "the host accepts and drops at once"
            );
            link.opening();
            link.opened(now + SECOND);
        }
        let later = now + SECOND + STABLE;
        link.transport_closed(later);
        assert_eq!(link.wait(later), Some(Duration::ZERO));
    }

    #[test]
    fn duplicate_closes_do_not_postpone_or_repeat_an_attempt() {
        let now = Instant::now();
        let mut link = Recovery::default();
        link.transport_closed(now);
        link.opening();
        link.transport_closed(now);
        assert!(link.is_opening());
        link.failed(ErrorKind::TimedOut, now);
        let wait = link.wait(now + SECOND / 2);
        link.transport_closed(now + SECOND / 2);
        assert_eq!(link.wait(now + SECOND / 2), wait);
    }

    #[test]
    fn a_refused_or_outdated_phone_is_not_retried() {
        let now = Instant::now();
        let mut link = Recovery::default();
        link.transport_closed(now);
        link.opening();
        link.failed(ErrorKind::PermissionDenied, now);
        link.activated(now);
        assert!(link.refused() && link.wait(now).is_none());

        let mut link = Recovery::default();
        link.transport_closed(now);
        link.opening();
        link.failed(ErrorKind::Unsupported, now);
        assert!(link.detached() && link.wait(now).is_none());
        assert!(!link.offline() && !link.in_progress());
        // The host can have been updated since.
        link.activated(now);
        assert_eq!(link.wait(now), Some(Duration::ZERO));
    }

    #[test]
    fn leaving_the_session_keeps_the_attempt_for_later() {
        let now = Instant::now();
        let mut link = Recovery::default();
        link.transport_closed(now);
        link.opening();
        link.abandoned(now);
        assert!(!link.is_opening());
        assert_eq!(link.wait(now), Some(SECOND));
        // Nothing to abandon.
        let mut open = Recovery::default();
        open.abandoned(now);
        assert!(!open.detached());
    }

    #[test]
    fn returning_to_the_app_tries_at_once() {
        let now = Instant::now();
        let mut link = Recovery::default();
        link.transport_closed(now);
        for _ in 0..5 {
            link.opening();
            link.failed(ErrorKind::TimedOut, now);
        }
        assert!(link.offline());
        link.activated(now);
        assert_eq!(link.wait(now), Some(Duration::ZERO));
        assert!(link.in_progress());
        // An open link stays open.
        let mut open = Recovery::default();
        open.activated(now);
        assert!(open.wait(now).is_none());
    }

    #[test]
    fn the_card_says_what_is_known_and_no_more() {
        assert_eq!(
            offline_text("studio", None, false),
            "Cannot reach studio. OX keeps trying."
        );
        assert_eq!(
            offline_text("studio", Some("5 min ago"), true),
            "Cannot reach studio. OX keeps trying. Last update 5 min ago. A turn was running when the connection dropped."
        );
        assert!(refused_text("studio").contains("ox host pair"));
    }

    #[test]
    fn retry_network_interruptions_but_surface_auth_and_protocol_errors() {
        use ErrorKind::*;
        assert!(transient(UnexpectedEof));
        assert!(transient(NotConnected));
        assert!(!transient(PermissionDenied));
        assert!(!transient(InvalidData));
        assert!(!transient(Unsupported));
    }
}
