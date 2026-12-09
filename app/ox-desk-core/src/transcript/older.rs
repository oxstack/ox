//! Load earlier transcript pages as the reader nears the top.
//!
//! Desktop and Mobile call [`OlderPages::request`] when [`near_top`] holds
//! after a scroll, or when the loaded rows do not fill the viewport. Each
//! older cursor is requested once: a page that is on its way, or one that
//! failed, is not asked for again until the user retries it.
use super::Transcript;
use std::time::{Duration, Instant};

/// A request that produced neither a page nor an error in this time can be
/// sent again by the next scroll. A host that drops a request (a reconnect,
/// or a page it already had in flight) answers nothing.
const UNANSWERED: Duration = Duration::from_secs(20);

/// What the top of a transcript shows about earlier history.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OlderStatus {
    /// Nothing: the earlier page is not being loaded.
    Idle,
    /// The earlier page was requested and has not arrived.
    Loading,
    /// The earlier page failed to load. Offer a retry.
    Failed,
}

/// Whether the reader is within about one screen of the top of the loaded
/// rows. `rows_above` counts rows before the first visible one and
/// `rows_visible` the rows on screen. `px_above` is the measured height above
/// the viewport: a virtual list counts rows it has not measured as zero, so the
/// row count keeps a far, unmeasured history from looking close.
pub fn near_top(rows_above: usize, rows_visible: usize, px_above: f32, viewport_px: f32) -> bool {
    viewport_px > 0.0 && rows_above <= rows_visible.max(1) && px_above <= viewport_px
}

#[derive(Debug, Default)]
pub struct OlderPages {
    pending: Option<Pending>,
}

#[derive(Debug)]
struct Pending {
    cursor: String,
    at: Instant,
    /// The transcript's error when the request was sent: a failure is a new
    /// error, or any error after the old one cleared.
    error: Option<String>,
    cleared: bool,
    failed: bool,
}

impl OlderPages {
    /// Ask for the page before the loaded rows unless it is loading, it
    /// failed, or there is none. Returns whether to send `LoadOlder`.
    pub fn request(&mut self, transcript: &Transcript, now: Instant) -> bool {
        self.observe(transcript);
        if let Some(pending) = &self.pending
            && (pending.failed || now.saturating_duration_since(pending.at) < UNANSWERED)
        {
            return false;
        }
        self.start(transcript, now)
    }

    /// The user asked again. Returns whether to send `LoadOlder`.
    pub fn retry(&mut self, transcript: &Transcript, now: Instant) -> bool {
        self.pending = None;
        self.start(transcript, now)
    }

    /// Sending the request failed before it reached the host.
    pub fn send_failed(&mut self) {
        if let Some(pending) = &mut self.pending {
            pending.failed = true;
        }
    }

    /// The thread or its rows were replaced.
    pub fn reset(&mut self) {
        self.pending = None;
    }

    /// What to show at the top. Call [`Self::observe`] on every transcript
    /// change so an error that clears and returns counts as a failure.
    pub fn status(&self, transcript: &Transcript) -> OlderStatus {
        match &self.pending {
            Some(pending) if transcript.older_cursor() == Some(pending.cursor.as_str()) => {
                if pending.failed || pending.failed_now(transcript) {
                    OlderStatus::Failed
                } else {
                    OlderStatus::Loading
                }
            }
            _ => OlderStatus::Idle,
        }
    }

    fn start(&mut self, transcript: &Transcript, now: Instant) -> bool {
        if transcript.is_loading() {
            return false;
        }
        let Some(cursor) = transcript.older_cursor() else {
            return false;
        };
        self.pending = Some(Pending {
            cursor: cursor.to_owned(),
            at: now,
            error: transcript.error().map(str::to_owned),
            cleared: false,
            failed: false,
        });
        true
    }

    /// Forget a request whose page arrived, and notice one that failed.
    pub fn observe(&mut self, transcript: &Transcript) {
        let Some(pending) = &mut self.pending else {
            return;
        };
        if transcript.older_cursor() != Some(pending.cursor.as_str()) {
            self.pending = None;
            return;
        }
        if transcript.is_loading() || transcript.error().is_none() {
            pending.cleared = true;
        } else if pending.failed_now(transcript) {
            pending.failed = true;
        }
    }
}

impl Pending {
    fn failed_now(&self, transcript: &Transcript) -> bool {
        !transcript.is_loading()
            && transcript.error().is_some()
            && (self.cleared || transcript.error() != self.error.as_deref())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with_cursor(cursor: Option<&str>) -> Transcript {
        Transcript {
            cursor: cursor.map(str::to_owned),
            ..Transcript::default()
        }
    }

    #[test]
    fn near_top_needs_both_few_rows_and_one_screen_of_height() {
        // At the top.
        assert!(near_top(0, 5, 0.0, 800.0));
        // Within one screen of measured rows.
        assert!(near_top(4, 5, 700.0, 800.0));
        // More than a screen of measured height above.
        assert!(!near_top(4, 5, 900.0, 800.0));
        // Many rows above count as far even when they are unmeasured (zero).
        assert!(!near_top(40, 5, 0.0, 800.0));
        // A list that has not been laid out yet is never near the top.
        assert!(!near_top(0, 0, 0.0, 0.0));
        // One tall row on screen still allows one row above.
        assert!(near_top(1, 0, 300.0, 800.0));
    }

    #[test]
    fn requests_each_page_once_while_it_is_in_flight() {
        let now = Instant::now();
        let mut pages = OlderPages::default();
        let mut transcript = with_cursor(Some("c1"));
        assert!(pages.request(&transcript, now));
        assert_eq!(pages.status(&transcript), OlderStatus::Loading);
        // Further scrolling near the top sends nothing more.
        assert!(!pages.request(&transcript, now + Duration::from_millis(16)));
        transcript.loading = true;
        assert!(!pages.request(&transcript, now + Duration::from_secs(1)));
        // The page arrives with the next cursor: that one can be asked for.
        transcript.loading = false;
        transcript.cursor = Some("c2".into());
        assert_eq!(pages.status(&transcript), OlderStatus::Idle);
        assert!(pages.request(&transcript, now + Duration::from_secs(2)));
        // The last page arrives: nothing older to ask for.
        transcript.cursor = None;
        assert_eq!(pages.status(&transcript), OlderStatus::Idle);
        assert!(!pages.request(&transcript, now + Duration::from_secs(3)));
    }

    #[test]
    fn no_request_without_a_cursor_or_while_the_transcript_loads() {
        let now = Instant::now();
        let mut pages = OlderPages::default();
        assert!(!pages.request(&with_cursor(None), now));
        let mut loading = with_cursor(Some("c1"));
        loading.loading = true;
        assert!(!pages.request(&loading, now));
        assert_eq!(pages.status(&loading), OlderStatus::Idle);
    }

    #[test]
    fn a_failed_page_waits_for_retry() {
        let now = Instant::now();
        let mut pages = OlderPages::default();
        let mut transcript = with_cursor(Some("c1"));
        assert!(pages.request(&transcript, now));
        transcript.error = Some("Codex history failed".into());
        assert_eq!(pages.status(&transcript), OlderStatus::Failed);
        pages.observe(&transcript);
        // Scrolling does not hammer the host, even long after.
        assert!(!pages.request(&transcript, now + Duration::from_secs(60)));
        // Dismissing the error does not turn the failure into a spinner.
        transcript.error = None;
        assert_eq!(pages.status(&transcript), OlderStatus::Failed);
        assert!(!pages.request(&transcript, now + Duration::from_secs(61)));
        assert!(pages.retry(&transcript, now + Duration::from_secs(62)));
        assert_eq!(pages.status(&transcript), OlderStatus::Loading);
    }

    #[test]
    fn an_earlier_error_is_not_this_requests_failure() {
        let now = Instant::now();
        let mut pages = OlderPages::default();
        let mut transcript = with_cursor(Some("c1"));
        transcript.error = Some("offline".into());
        assert!(pages.request(&transcript, now));
        // The error from before the request is still shown until the host answers.
        assert_eq!(pages.status(&transcript), OlderStatus::Loading);
        transcript.loading = true;
        transcript.error = None;
        pages.observe(&transcript);
        assert_eq!(pages.status(&transcript), OlderStatus::Loading);
        transcript.loading = false;
        transcript.error = Some("offline".into());
        assert_eq!(pages.status(&transcript), OlderStatus::Failed);
    }

    #[test]
    fn a_send_failure_offers_retry() {
        let now = Instant::now();
        let mut pages = OlderPages::default();
        let transcript = with_cursor(Some("c1"));
        assert!(pages.request(&transcript, now));
        pages.send_failed();
        assert_eq!(pages.status(&transcript), OlderStatus::Failed);
        assert!(!pages.request(&transcript, now + Duration::from_secs(60)));
    }

    #[test]
    fn an_unanswered_request_can_be_sent_again_by_a_later_scroll() {
        let now = Instant::now();
        let mut pages = OlderPages::default();
        let transcript = with_cursor(Some("c1"));
        assert!(pages.request(&transcript, now));
        assert!(!pages.request(&transcript, now + UNANSWERED - Duration::from_millis(1)));
        assert!(pages.request(&transcript, now + UNANSWERED));
    }

    #[test]
    fn reset_forgets_the_request() {
        let now = Instant::now();
        let mut pages = OlderPages::default();
        let transcript = with_cursor(Some("c1"));
        assert!(pages.request(&transcript, now));
        pages.reset();
        assert_eq!(pages.status(&transcript), OlderStatus::Idle);
        assert!(pages.request(&transcript, now));
    }
}
