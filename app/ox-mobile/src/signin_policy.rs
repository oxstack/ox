//! Provider rules for the native stock sign-in screen.
//!
//! The screen renders these decisions and the host tests cover them without a
//! device: which reviewed preset to open, whether the provider asks for a
//! pasted code, whether its raw terminal may be drawn, and which complete
//! sign-in page may be handed to the system browser.
use ox_host_web::terminal_protocol::{
    OpenTerminal, antigravity_auth_code, antigravity_login_url, capture_login_url,
    claude_auth_code, claude_login_url, codex_device_url,
};
use std::time::{Duration, Instant};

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

/// How long to wait before the given attempt to return to a sign-in, or `None`
/// once the host has ended it. The phone waits as long as the host keeps the
/// sign-in for it. The first attempt is immediate: the connection usually died
/// while OX was suspended and works again the moment it is back.
fn reattach_delay(attempt: u32, away: Duration) -> Option<Duration> {
    const KEPT_BY_HOST: Duration = Duration::from_secs(10 * 60);
    (away < KEPT_BY_HOST).then(|| match attempt {
        0 => Duration::ZERO,
        1..=3 => Duration::from_secs(1 << (attempt - 1)),
        _ => Duration::from_secs(8),
    })
}

/// The attempts to return to one sign-in the host keeps. Only the host's own
/// screen counts as back: a connection that opens and drops before it is one
/// more failed attempt.
#[derive(Clone, Copy, Debug)]
pub(super) struct Reattach {
    since: Instant,
    attempt: u32,
}

impl Reattach {
    pub(super) fn lost(now: Instant) -> Self {
        Self {
            since: now,
            attempt: 0,
        }
    }

    /// How long to wait before the next attempt, or `None` once the host has
    /// ended the sign-in.
    pub(super) fn next(&mut self, now: Instant) -> Option<Duration> {
        let delay = reattach_delay(self.attempt, now.saturating_duration_since(self.since))?;
        self.attempt += 1;
        Some(delay)
    }

    /// OX is in front again, so the next attempt does not sit out an old delay.
    pub(super) fn retry_now(&mut self) {
        self.attempt = 0;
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

    #[test]
    fn a_lost_sign_in_is_tried_at_once_and_until_the_host_lets_go() {
        assert_eq!(reattach_delay(0, Duration::ZERO), Some(Duration::ZERO));
        let seconds: Vec<_> = (1..6)
            .map(|attempt| reattach_delay(attempt, Duration::ZERO).unwrap().as_secs())
            .collect();
        assert_eq!(seconds, [1, 2, 4, 8, 8]);
        assert!(reattach_delay(0, Duration::from_secs(599)).is_some());
        assert_eq!(reattach_delay(0, Duration::from_secs(600)), None);
    }

    #[test]
    fn a_connection_that_drops_before_the_sign_in_shows_does_not_restart_the_wait() {
        let lost = Instant::now();
        let mut reattach = Reattach::lost(lost);
        let seconds: Vec<_> = (0..5)
            .map(|_| reattach.next(lost).unwrap().as_secs())
            .collect();
        assert_eq!(seconds, [0, 1, 2, 4, 8]);
        reattach.retry_now();
        assert_eq!(reattach.next(lost), Some(Duration::ZERO));
        // Coming back to the front does not extend the host's lease.
        assert_eq!(reattach.next(lost + Duration::from_secs(600)), None);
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
