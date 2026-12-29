//! Provider rules for the native stock sign-in screen.
//!
//! The screen renders these decisions and the host tests cover them without a
//! device: which reviewed preset to open, whether the provider asks for a
//! pasted code, whether its raw terminal may be drawn, and which complete
//! sign-in page may be handed to the system browser.
use crate::reconnect::Recovery;
use ox_host_web::terminal_protocol::{
    OpenTerminal, antigravity_auth_code, antigravity_login_url, capture_login_url,
    claude_auth_code, claude_login_url, codex_device_url,
};
use std::{
    io,
    time::{Duration, Instant},
};

/// Which stock subscription sign-in a login screen drives.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum SignInRuntime {
    ChatGpt,
    Claude,
    Antigravity,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Outcome {
    SignedIn,
    /// The command succeeded, and the host cannot confirm the account.
    Unconfirmed,
    Failed,
}

/// The end of one sign-in, as the screen shows it.
#[derive(Clone, PartialEq, Eq, Debug)]
pub(super) struct SignInResult {
    pub(super) outcome: Outcome,
    pub(super) title: String,
    pub(super) detail: Option<String>,
}

/// How long the host keeps a sign-in whose phone is away.
const KEPT_BY_HOST: Duration = Duration::from_secs(10 * 60);

/// The way back to a sign-in the host keeps. The open session's rules decide
/// when to try and which answers end it; the host's lease ends it as well.
/// Only the host's own screen counts as back: a connection that opens and
/// drops before it is one more failed attempt.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Reattach {
    since: Option<Instant>,
    link: Recovery,
}

impl Reattach {
    /// The host showed the sign-in on the current connection.
    pub(super) fn shown(&mut self, now: Instant) {
        self.since = None;
        self.link.opened(now);
    }

    /// The connection closed, before or after the host showed the sign-in.
    pub(super) fn lost(&mut self, now: Instant) {
        if self.link.detached() {
            self.link.failed(io::ErrorKind::UnexpectedEof, now);
        } else {
            self.since = Some(now);
            self.link.transport_closed(now);
        }
    }

    pub(super) fn opening(&mut self) {
        self.link.opening();
    }

    pub(super) fn failed(&mut self, kind: io::ErrorKind, now: Instant) {
        self.link.failed(kind, now);
    }

    /// OX is in front again, so the next attempt does not sit out an old delay.
    pub(super) fn activated(&mut self, now: Instant) {
        self.link.activated(now);
    }

    /// How long until the next attempt, while one is planned.
    pub(super) fn wait(&self, now: Instant) -> Option<Duration> {
        self.link.wait(now)
    }

    /// The host no longer knows this phone.
    pub(super) fn refused(&self) -> bool {
        self.link.refused()
    }

    /// The host has ended the sign-in by now.
    pub(super) fn expired(&self, now: Instant) -> bool {
        self.since
            .is_some_and(|since| now.saturating_duration_since(since) >= KEPT_BY_HOST)
    }
}

impl SignInRuntime {
    pub(super) fn request(self) -> OpenTerminal {
        match self {
            Self::ChatGpt => OpenTerminal::CodexLogin,
            Self::Claude => OpenTerminal::ClaudeLogin,
            Self::Antigravity => OpenTerminal::AntigravityLogin,
        }
    }

    /// Claude Code and `agy acp --login` can both ask for a code pasted at the
    /// terminal prompt. The phone shows one masked field for either.
    pub(super) fn asks_for_code(self) -> bool {
        matches!(self, Self::Claude | Self::Antigravity)
    }

    /// Antigravity can echo a pasted Google OAuth code or redirect URL into
    /// the PTY, so its raw screen is never drawn in the app. ChatGPT and
    /// Claude keep their existing output.
    pub(super) fn shows_terminal_output(self) -> bool {
        !matches!(self, Self::Antigravity)
    }

    /// The only page this provider may open.
    ///
    /// ChatGPT and Claude keep the existing host-line-first, screen-fallback
    /// behaviour. Antigravity accepts only the complete line the host
    /// captured: a URL inside screen text may be wrapped or assembled, so it
    /// is not evidence that `agy` printed it in one piece.
    pub(super) fn sign_in_url(
        self,
        has_url: bool,
        host_line: Option<&str>,
        screen: &str,
    ) -> Option<String> {
        match self {
            Self::ChatGpt => capture_login_url(codex_device_url, has_url, host_line, screen),
            Self::Claude => capture_login_url(claude_login_url, has_url, host_line, screen),
            Self::Antigravity => {
                if has_url {
                    return None;
                }
                antigravity_login_url(host_line?).map(str::to_owned)
            }
        }
    }

    pub(super) fn name(self) -> &'static str {
        match self {
            Self::ChatGpt => "ChatGPT",
            Self::Claude => "Claude",
            Self::Antigravity => "Antigravity",
        }
    }

    /// What a finished sign-in command achieved.
    ///
    /// `signed_in` is the host's account as read after the command ended. It
    /// is `None` when the host could not say, and always for Antigravity,
    /// whose account the host does not report. The command's own output was
    /// discarded with it, so a failure names the exit status and what to check.
    pub(super) fn result(
        self,
        exit: Option<i32>,
        signed_in: Option<bool>,
        host: &str,
    ) -> SignInResult {
        let name = self.name();
        match (exit, signed_in) {
            (Some(0), Some(true)) => SignInResult {
                outcome: Outcome::SignedIn,
                title: format!("Signed in to {name} on {host}."),
                detail: None,
            },
            (Some(0), Some(false)) => SignInResult {
                outcome: Outcome::Failed,
                title: format!("{host} is still signed out of {name}."),
                detail: Some("The sign-in command finished without saving an account.".into()),
            },
            (Some(0), None) => SignInResult {
                outcome: Outcome::Unconfirmed,
                title: format!("The {name} sign-in finished on {host}."),
                detail: Some(
                    match self {
                        Self::Antigravity => "Start an Antigravity thread to check the account.",
                        Self::ChatGpt | Self::Claude => {
                            "The host did not say which account it saved."
                        }
                    }
                    .into(),
                ),
            },
            (code, _) => {
                let mut detail = match code {
                    Some(code) => format!("The sign-in command stopped with status {code}."),
                    None => "The sign-in command was stopped before it finished.".to_owned(),
                };
                if self == Self::ChatGpt {
                    detail.push_str(
                        " Check that device sign-in is on in ChatGPT's security settings.",
                    );
                }
                SignInResult {
                    outcome: Outcome::Failed,
                    title: format!("Could not sign in to {name} on {host}."),
                    detail: Some(detail),
                }
            }
        }
    }

    /// The one printable line the provider accepts at its code prompt.
    pub(super) fn auth_code(self, text: &str) -> Option<&str> {
        match self {
            Self::ChatGpt => None,
            Self::Claude => claude_auth_code(text),
            Self::Antigravity => antigravity_auth_code(text),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ox_host_web::terminal_protocol::MAX_KEY_BYTES;
    use serde_json::json;

    const GOOGLE: &str = concat!(
        "https://accounts.google.com/o/oauth2/auth?access_type=offline",
        "&client_id=fixture.apps.googleusercontent.com&code_challenge=fixture",
        "&code_challenge_method=S256",
        "&redirect_uri=https%3A%2F%2Fantigravity.google%2Foauth-callback",
        "&response_type=code",
        "&scope=https%3A%2F%2Fwww.googleapis.com%2Fauth%2Fuserinfo.email",
        "&state=fixture%2Bstate%2Fvalue",
    );

    #[test]
    fn only_a_saved_account_counts_as_signed_in() {
        let claude = SignInRuntime::Claude;
        let done = claude.result(Some(0), Some(true), "studio");
        assert_eq!(done.outcome, Outcome::SignedIn);
        assert_eq!(done.title, "Signed in to Claude on studio.");
        let empty = claude.result(Some(0), Some(false), "studio");
        assert_eq!(empty.outcome, Outcome::Failed);
        assert_eq!(empty.title, "studio is still signed out of Claude.");
        // The account from before a failed attempt is not this one's success.
        for exit in [Some(1), None] {
            assert_eq!(
                claude.result(exit, Some(true), "studio").outcome,
                Outcome::Failed
            );
        }
    }

    #[test]
    fn antigravity_claims_only_that_its_command_finished() {
        let done = SignInRuntime::Antigravity.result(Some(0), None, "studio");
        assert_eq!(done.outcome, Outcome::Unconfirmed);
        assert_eq!(done.title, "The Antigravity sign-in finished on studio.");
    }

    #[test]
    fn a_failed_chatgpt_sign_in_names_the_status_and_the_setting_it_needs() {
        let failed = SignInRuntime::ChatGpt.result(Some(3), Some(false), "studio");
        let detail = failed.detail.unwrap();
        assert!(detail.contains("status 3"), "{detail}");
        assert!(detail.contains("device sign-in"), "{detail}");
    }

    /// Attempts that all fail the same way, as the seconds before each.
    fn waits(reattach: &mut Reattach, now: &mut Instant, attempts: usize) -> Vec<u64> {
        (0..attempts)
            .map(|_| {
                let wait = reattach.wait(*now).unwrap();
                *now += wait;
                reattach.opening();
                assert!(reattach.wait(*now).is_none(), "one attempt at a time");
                reattach.failed(io::ErrorKind::TimedOut, *now);
                wait.as_secs()
            })
            .collect()
    }

    #[test]
    fn a_lost_sign_in_is_tried_at_once_and_until_the_host_lets_go() {
        let lost = Instant::now();
        let mut now = lost;
        let mut reattach = Reattach::default();
        reattach.shown(now);
        reattach.lost(now);
        assert_eq!(waits(&mut reattach, &mut now, 6), [0, 1, 3, 10, 30, 30]);
        assert!(!reattach.expired(lost + Duration::from_secs(599)));
        // Coming back to the front retries at once, within the same lease.
        reattach.activated(now);
        assert_eq!(reattach.wait(now), Some(Duration::ZERO));
        assert!(reattach.expired(lost + Duration::from_secs(600)));
    }

    #[test]
    fn a_connection_that_drops_before_the_sign_in_shows_does_not_restart_the_wait() {
        let lost = Instant::now();
        let mut reattach = Reattach::default();
        reattach.lost(lost);
        for seconds in [0, 1, 3, 10] {
            assert_eq!(reattach.wait(lost), Some(Duration::from_secs(seconds)));
            // It connects, and closes before the host's first frame.
            reattach.opening();
            reattach.lost(lost);
        }
        assert!(reattach.expired(lost + Duration::from_secs(600)));
    }

    #[test]
    fn a_sign_in_that_shows_and_drops_at_once_still_backs_off() {
        let mut now = Instant::now();
        let mut reattach = Reattach::default();
        for seconds in [0, 1, 3] {
            reattach.lost(now);
            assert_eq!(reattach.wait(now), Some(Duration::from_secs(seconds)));
            reattach.opening();
            now += Duration::from_secs(1);
            reattach.shown(now);
        }
        // Each time it showed, the host started a new lease.
        reattach.lost(now);
        assert!(!reattach.expired(now + Duration::from_secs(599)));
    }

    #[test]
    fn an_answer_from_the_host_ends_the_wait() {
        let now = Instant::now();
        for (kind, refused) in [
            (io::ErrorKind::PermissionDenied, true),
            (io::ErrorKind::Unsupported, false),
        ] {
            let mut reattach = Reattach::default();
            reattach.lost(now);
            reattach.opening();
            reattach.failed(kind, now);
            assert_eq!(reattach.wait(now), None);
            assert_eq!(reattach.refused(), refused);
        }
    }

    #[test]
    fn every_provider_opens_its_reviewed_preset() {
        for (runtime, preset) in [
            (SignInRuntime::ChatGpt, "codex-login"),
            (SignInRuntime::Claude, "claude-login"),
            (SignInRuntime::Antigravity, "antigravity-login"),
        ] {
            assert_eq!(
                serde_json::to_value(runtime.request()).unwrap(),
                json!({"preset": preset}),
                "{runtime:?}"
            );
        }
    }

    #[test]
    fn antigravity_opens_only_the_complete_host_captured_line() {
        let screen = format!(
            "Open this link in a browser to log in with Google:\n\n{GOOGLE}\n\nEnter the authorization code: "
        );
        // A URL in the terminal screen is not evidence that the program
        // printed it in one piece, so there is no screen fallback.
        assert_eq!(
            SignInRuntime::Antigravity.sign_in_url(false, None, &screen),
            None
        );
        // The host's captured line is accepted byte for byte.
        assert_eq!(
            SignInRuntime::Antigravity
                .sign_in_url(false, Some(GOOGLE), &screen)
                .as_deref(),
            Some(GOOGLE)
        );
        // A capture cut before the path is refused even though the screen
        // contains the whole URL.
        assert_eq!(
            SignInRuntime::Antigravity.sign_in_url(false, Some("https://acc"), &screen),
            None
        );
        // A look-alike origin is refused; the shared parser has the rules.
        let evil = "https://accounts.google.com.evil.test/o/oauth2/auth?client_id=x";
        assert_eq!(
            SignInRuntime::Antigravity.sign_in_url(false, Some(evil), &screen),
            None
        );
        // The first page survives later screen frames.
        assert_eq!(
            SignInRuntime::Antigravity.sign_in_url(true, Some(GOOGLE), &screen),
            None
        );
    }

    #[test]
    fn chatgpt_and_claude_keep_their_existing_capture_rules() {
        let codex = "1. Open this link in your browser\n   https://auth.openai.com/codex/device";
        assert_eq!(
            SignInRuntime::ChatGpt
                .sign_in_url(false, None, codex)
                .as_deref(),
            Some("https://auth.openai.com/codex/device")
        );
        let claude =
            "Browser didn't open? Visit: https://claude.ai/oauth/authorize?code=true&client_id=x";
        assert_eq!(
            SignInRuntime::Claude
                .sign_in_url(false, None, claude)
                .as_deref(),
            Some("https://claude.ai/oauth/authorize?code=true&client_id=x")
        );
        assert_eq!(SignInRuntime::ChatGpt.sign_in_url(true, None, codex), None);
    }

    #[test]
    fn antigravity_never_draws_the_terminal_but_still_uses_the_masked_code() {
        assert!(!SignInRuntime::Antigravity.shows_terminal_output());
        assert!(SignInRuntime::ChatGpt.shows_terminal_output());
        assert!(SignInRuntime::Claude.shows_terminal_output());
        assert!(SignInRuntime::Antigravity.asks_for_code());
        assert!(SignInRuntime::Claude.asks_for_code());
        assert!(!SignInRuntime::ChatGpt.asks_for_code());

        assert_eq!(
            SignInRuntime::Antigravity.auth_code("  fixture-code\n"),
            Some("fixture-code")
        );
        assert_eq!(SignInRuntime::Antigravity.auth_code("one\ntwo"), None);
        assert_eq!(SignInRuntime::Antigravity.auth_code("code\rvalue"), None);
        assert_eq!(SignInRuntime::Antigravity.auth_code("   "), None);
        // The caller appends the line ending, so one byte of the host's input
        // bound stays free.
        let longest = "x".repeat(MAX_KEY_BYTES - 1);
        assert_eq!(
            SignInRuntime::Antigravity.auth_code(&longest),
            Some(longest.as_str())
        );
        assert_eq!(
            SignInRuntime::Antigravity.auth_code(&"x".repeat(MAX_KEY_BYTES)),
            None
        );
    }
}
