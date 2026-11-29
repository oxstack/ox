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

/// Which stock subscription sign-in a login screen drives.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum SignInRuntime {
    ChatGpt,
    Claude,
    Antigravity,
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
