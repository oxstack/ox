//! Reviewed actions and screen updates exchanged on the operator WebSocket.
pub use ox_terminal_grid::{
    CellWidth, ClientTheme, CursorShape, Grid, Position, PromptMark, Row, Selection, Underline,
    smart_case,
};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// The host ends the operator connection on an input frame outside these
/// bounds, so a typed client refuses one before it costs the terminal.
pub const MAX_KEY_BYTES: usize = 8192;
/// The WebSocket frame ceiling for client-to-host traffic.
pub const MAX_FRAME_BYTES: usize = 32768;
/// How long the host waits for an answer to a `ClipboardRead` notice. After
/// it, the host answers the program with an empty clipboard and ignores the
/// client's reply, so the client drops its prompt.
pub const CLIPBOARD_ANSWER_TIME: std::time::Duration = std::time::Duration::from_secs(30);
pub const MIN_ROWS: u16 = 8;
pub const MAX_ROWS: u16 = 200;
pub const MIN_COLS: u16 = 20;
pub const MAX_COLS: u16 = 400;

mod viewport_wire;
pub(crate) use viewport_wire::{MAX_OUTPUT_BYTES, WireViewport};

/// Negotiation is part of the request covered by the terminal proof.
/// Keep each supported version's required codec here as new versions are added.
///
/// Version 3 sends each binary viewport as the next message of one zstd
/// stream per socket. Version 2 sent them uncompressed and is gone: a peer
/// that offers only it is told there is no common protocol.
pub(crate) const TERMINAL_PROTOCOLS: &[ProtocolSelection] = &[ProtocolSelection {
    version: 3,
    capability: "zstd-binary-viewport-rich-delta",
}];

/// Input frames added after version 3 that this host understands, named in
/// its `Selected` frame. A host closes the connection on an input frame it
/// does not know, so a client sends one of these only after it was named.
#[cfg(any(feature = "server", test))]
pub(crate) const HOST_FEATURES: &[&str] = &[SCROLL_TO_BOTTOM, REPLACE_TEXT];
/// Returns to the live end on request, and tells the client when the viewport
/// leaves and reaches it.
pub(crate) const SCROLL_TO_BOTTOM: &str = "scroll-to-bottom";
/// Changes the word typed last in an agent's prompt, when the host can prove
/// which word that is, and answers with [`TerminalNotice::Replaced`].
pub(crate) const REPLACE_TEXT: &str = "replace-text";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ProtocolSelection {
    pub version: u16,
    pub capability: &'static str,
}

#[derive(Default, Serialize, Deserialize)]
pub(crate) struct Offers {
    pub versions: Vec<u16>,
    pub capabilities: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub theme: Option<ClientTheme>,
    /// Client handles immediate `Control::Running` without an intervening
    /// `Control::Review` on launch presets when host confirmation is off.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub immediate_start: bool,
    /// The client can attach to its provider sign-in again after its socket
    /// closes, so the host keeps the process for it. A client that does not
    /// offer this would leave the process behind.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub keep_login: bool,
}

impl Offers {
    #[cfg(test)]
    pub fn local() -> Self {
        Self::with_theme(None)
    }

    pub fn with_theme(theme: Option<ClientTheme>) -> Self {
        Self {
            theme,
            immediate_start: true,
            keep_login: false,
            versions: TERMINAL_PROTOCOLS
                .iter()
                .map(|protocol| protocol.version)
                .collect(),
            capabilities: TERMINAL_PROTOCOLS
                .iter()
                .map(|protocol| protocol.capability.to_owned())
                .collect(),
        }
    }

    #[cfg(any(feature = "server", test))]
    pub fn select(&self) -> Option<ProtocolSelection> {
        self.select_from(TERMINAL_PROTOCOLS)
    }

    #[cfg(any(feature = "server", test))]
    fn select_from(&self, local: &[ProtocolSelection]) -> Option<ProtocolSelection> {
        local
            .iter()
            .copied()
            .filter(|protocol| {
                self.versions.contains(&protocol.version)
                    && self
                        .capabilities
                        .iter()
                        .any(|capability| capability == protocol.capability)
            })
            .max_by_key(|protocol| protocol.version)
    }
}

/// One scroll request moves at most a viewport. Positive deltas move down.
pub fn scroll_allowed(rows: i16) -> bool {
    rows != 0 && rows.unsigned_abs() <= MAX_ROWS
}

/// Materialized viewport delivered to the terminal view and sign-in consumers.
#[derive(Debug)]
pub struct Viewport {
    pub sequence: u64,
    pub grid: Grid,
    pub echo: Option<bool>,
    /// A complete provider sign-in line captured before terminal wrapping.
    pub login_url: Option<String>,
    /// Whether the grid shows history above the live end. `None` from a host
    /// without [`SCROLL_TO_BOTTOM`], which does not say.
    pub scrolled_back: Option<bool>,
    /// Whether the host takes [`Input::Replace`].
    pub replaces_text: bool,
}

/// The agents whose prompt takes a corrected word on a host with
/// [`REPLACE_TEXT`].
pub fn corrects_words(runtime: ox_desk_core::runtime::Runtime) -> bool {
    use ox_desk_core::runtime::Runtime;
    match runtime {
        Runtime::Claude | Runtime::Codex | Runtime::OpenCode => true,
        Runtime::Antigravity | Runtime::Oxa => false,
    }
}

pub fn size_allowed(rows: u16, cols: u16) -> bool {
    (MIN_ROWS..=MAX_ROWS).contains(&rows) && (MIN_COLS..=MAX_COLS).contains(&cols)
}

/// Clamp a requested terminal size into the supported host viewport bounds.
pub fn clamp_size(rows: u16, cols: u16) -> (u16, u16) {
    (
        rows.clamp(MIN_ROWS, MAX_ROWS),
        cols.clamp(MIN_COLS, MAX_COLS),
    )
}

pub fn hyperlink_url(candidate: &str) -> Option<String> {
    if candidate.chars().any(char::is_control) {
        return None;
    }
    let url = url::Url::parse(candidate).ok()?;
    (matches!(url.scheme(), "http" | "https")
        && url.host_str().is_some()
        && url.username().is_empty()
        && url.password().is_none())
    .then(|| url.into())
}

/// Byte ranges and validated browser targets for URLs visible in a terminal frame.
pub fn web_links(text: &str) -> Vec<(std::ops::Range<usize>, String)> {
    let mut links = Vec::new();
    let mut offset = 0;
    while let Some(start) = text[offset..].find("http").map(|i| offset + i) {
        offset = start + "http".len();
        let rest = &text[start..];
        if !rest.starts_with("https://") && !rest.starts_with("http://") {
            continue;
        }
        let end = rest
            .find(|c: char| {
                c.is_whitespace() || c.is_control() || matches!(c, '<' | '>' | '"' | '\'' | '`')
            })
            .unwrap_or(rest.len());
        offset = start + end;
        let mut candidate = rest[..end].trim_end_matches(['.', ',', ';', ':', '!']);
        for (open, close) in [('(', ')'), ('[', ']'), ('{', '}')] {
            while let Some(prefix) = candidate.strip_suffix(close)
                && candidate.matches(close).count() > candidate.matches(open).count()
            {
                candidate = prefix;
            }
        }
        if let Some(url) = hyperlink_url(candidate) {
            links.push((start..start + candidate.len(), url));
        }
    }
    links
}

/// The stock ChatGPT device sign-in page, when the terminal shows it.
///
/// `codex login --device-auth` prints `https://auth.openai.com/codex/device`
/// and the one-time code separately (verified against codex-cli 0.172.0 and
/// OpenAI's [headless login documentation](https://learn.chatgpt.com/docs/auth)).
/// The phone may hand this exact page to the system browser after a tap, so
/// every other URL that happens to appear in the output is ignored: a
/// look-alike host, a port, credentials, a different path or any query is
/// not the stock page.
pub fn codex_device_url(screen: &str) -> Option<String> {
    screen.split_ascii_whitespace().find_map(|candidate| {
        let end = candidate
            .find(['<', '>', '"', '\''])
            .unwrap_or(candidate.len());
        let url = url::Url::parse(candidate.get(..end)?).ok()?;
        (url.scheme() == "https"
            && url.host_str() == Some("auth.openai.com")
            && url.port().is_none()
            && url.path() == "/codex/device"
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none())
        .then(|| url.to_string())
    })
}

/// Read the code on the line following the stock Codex device prompt.
pub fn codex_device_code(screen: &str) -> Option<&str> {
    let mut lines = screen.lines();
    lines.find(|line| line.contains("Enter this one-time code"))?;
    let code = lines.map(str::trim).find(|line| !line.is_empty())?;
    ((6..=32).contains(&code.len())
        && code.contains('-')
        && code
            .split('-')
            .all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_alphanumeric())))
    .then_some(code)
}

/// The stock Claude Code sign-in page, when the terminal shows it.
///
/// `claude auth login --claudeai` prints the page on its own line or after a
/// short "visit:" prefix. Keep the provider's existing OAuth origins and
/// the exact `/cai/oauth/authorize` endpoint on `claude.com` used by stock
/// Claude Code. Keep the same rules in the browser operator.
pub fn claude_login_url(text: &str) -> Option<String> {
    text.split_ascii_whitespace().find_map(|candidate| {
        let end = candidate
            .find(['<', '>', '"', '\''])
            .unwrap_or(candidate.len());
        let candidate = candidate.get(..end)?;
        if !candidate.starts_with("https://") {
            return None;
        }
        let url = url::Url::parse(candidate).ok()?;
        let official = match url.host_str() {
            Some("claude.ai" | "platform.claude.com" | "console.anthropic.com") => {
                url.path().contains("/oauth/")
            }
            Some("claude.com") => url.path() == "/cai/oauth/authorize",
            _ => false,
        };
        (official && url.port().is_none() && url.username().is_empty() && url.password().is_none())
            .then(|| url.to_string())
    })
}

/// A host-captured line can replace a screen fallback. Later terminal frames
/// may contain a wrapped copy and cannot replace the URL already captured.
pub fn capture_login_url(
    parse: fn(&str) -> Option<String>,
    has_url: bool,
    host_line: Option<&str>,
    screen: &str,
) -> Option<String> {
    host_line
        .and_then(parse)
        .or_else(|| if has_url { None } else { parse(screen) })
}

/// One code or redirect URL pasted at a stock sign-in prompt, when it is text
/// a single terminal line can receive. The caller sends it once and then
/// drops it; this function never stores or reports a value.
fn pasted_sign_in_code(text: &str) -> Option<&str> {
    let code = text.trim();
    (!code.is_empty() && code.len() < MAX_KEY_BYTES && !code.chars().any(char::is_control))
        .then_some(code)
}

/// The code or redirect URL pasted at the stock Claude prompt.
pub fn claude_auth_code(text: &str) -> Option<&str> {
    pasted_sign_in_code(text)
}

/// The authorization code pasted at the stock `agy acp --login` prompt.
///
/// Google's SSH-friendly flow prints the page and then accepts the code on
/// one terminal line. The phone masks its field, sends the value once and
/// drops it with the terminal.
pub fn antigravity_auth_code(text: &str) -> Option<&str> {
    pasted_sign_in_code(text)
}

/// The Google sign-in page `agy acp --login` prints as one complete line.
///
/// The CLI prints a long OAuth URL, and the host captures the line as the
/// program wrote it before the terminal wraps it. Only that complete captured
/// line may be opened: a URL pieced together from the screen is not evidence
/// that the program printed it in one piece, so this takes a whole line and
/// never searches for a candidate inside one. The bytes are returned
/// unchanged after the origin, path and query are checked, so the browser
/// receives exactly the URL Google printed.
pub fn antigravity_login_url(line: &str) -> Option<&str> {
    (line.bytes().all(|byte| byte.is_ascii_graphic())
        && url::Url::parse(line).is_ok_and(|url| {
            url.scheme() == "https"
                && url.host_str() == Some("accounts.google.com")
                && url.port().is_none()
                && matches!(url.path(), "/o/oauth2/auth" | "/o/oauth2/v2/auth")
                && url.query().is_some_and(|query| !query.is_empty())
                && url.username().is_empty()
                && url.password().is_none()
                && url.fragment().is_none()
        }))
    .then_some(line)
}

/// A suggested command as it should wait at a shell prompt: without the
/// surrounding blank lines, whose final newline would run it.
pub fn prompt_text(text: &str) -> Option<String> {
    let text = text.replace("\r\n", "\n");
    let text = text.trim_matches(['\n', '\r']).trim_end();
    (!text.is_empty()).then(|| text.to_owned())
}

#[derive(Clone, Serialize)]
#[serde(tag = "preset", rename_all = "kebab-case")]
pub enum OpenTerminal {
    Shell {
        project: PathBuf,
    },
    /// Start the configured shell in the host home directory.
    #[serde(rename = "shell")]
    HostShell,
    NativeSession {
        scope: ox_desk_core::host_protocol::Scope,
        thread: String,
    },
    /// Execute a live Codex approval's exact reviewed command on its host.
    ReviewedApproval {
        scope: ox_desk_core::host_protocol::Scope,
        thread: String,
        ask: ox_desk_core::runtime::RequestId,
        token: String,
    },
    List,
    ShellFrom {
        session: String,
    },
    Attach {
        session: String,
    },
    Close {
        session: String,
    },
    CodexLogin,
    ClaudeLogin,
    AntigravityLogin,
}

impl OpenTerminal {
    pub fn is_shell(&self) -> bool {
        matches!(
            self,
            Self::Shell { .. } | Self::HostShell | Self::ShellFrom { .. }
        )
    }

    pub fn login(runtime: ox_desk_core::runtime::Runtime) -> Option<Self> {
        use ox_desk_core::runtime::Runtime;
        match runtime {
            Runtime::Codex => Some(Self::CodexLogin),
            Runtime::Claude => Some(Self::ClaudeLogin),
            Runtime::Antigravity => Some(Self::AntigravityLogin),
            Runtime::OpenCode | Runtime::Oxa => None,
        }
    }
}

#[derive(Serialize)]
pub(crate) struct VersionedOpenTerminal {
    pub protocols: Offers,
    #[serde(flatten)]
    pub request: OpenTerminal,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Input {
    Run,
    Close,
    Keys {
        text: String,
    },
    Key {
        event: TerminalKey,
    },
    KeySequence {
        events: Vec<TerminalKey>,
    },
    Paste {
        text: String,
    },
    PasteChunk {
        text: String,
        first: bool,
        last: bool,
    },
    Resize {
        rows: u16,
        cols: u16,
    },
    Scroll {
        rows: i16,
    },
    ScrollAt {
        rows: i16,
        pointer: Pointer,
    },
    /// Change `old`, the text typed last, into `new` and `suffix`. The host
    /// refuses when it cannot prove that `old` stands before the cursor, and
    /// then types only `suffix`. `old` and `new` have 1 to 64 characters and
    /// `suffix` at most one. The client never sends the same change again.
    Replace {
        /// Pairs the answer with this request.
        id: u64,
        old: String,
        new: String,
        suffix: String,
    },
    /// Return to the live end of the terminal.
    ScrollToBottom {
        /// How far this client scrolled up. It stays on the client, which
        /// scrolls down as far on a host without [`SCROLL_TO_BOTTOM`].
        #[serde(skip)]
        scrolled_rows: u32,
    },
    Mouse {
        pointer: Pointer,
    },
    Focus {
        focused: bool,
    },
    Theme {
        theme: ClientTheme,
    },
    Find {
        query: String,
        backwards: bool,
    },
    JumpPrompt {
        backwards: bool,
    },
    CopyCommandOutput {
        sequence: u64,
        row: u16,
        column: u16,
    },
    ClipboardReply {
        id: u64,
        text: Option<String>,
    },
    Resync,
    Cancel,
}

impl Input {
    pub fn fits_frame(&self) -> bool {
        if let Self::KeySequence { events } = self
            && !key_sequence_fits(events)
        {
            return false;
        }
        if let Self::Paste { text } | Self::PasteChunk { text, .. } | Self::Keys { text } = self
            && text.len() > MAX_KEY_BYTES
        {
            return false;
        }
        serde_json::to_vec(self).is_ok_and(|encoded| encoded.len() <= MAX_FRAME_BYTES)
    }
}

pub(crate) fn key_sequence_fits(events: &[TerminalKey]) -> bool {
    (1..=3).contains(&events.len())
        && events.iter().all(|event| {
            matches!(event.name.as_str(), "backspace" | "delete") && event.fits_frame()
        })
}

/// The same distance for a host that has no `ScrollToBottom`.
#[cfg(any(feature = "client", test))]
pub(crate) fn scroll_steps(mut rows: u32) -> impl Iterator<Item = Input> {
    std::iter::from_fn(move || {
        let step = rows.min(u32::from(MAX_ROWS));
        rows -= step;
        (step != 0).then_some(Input::Scroll { rows: step as i16 })
    })
}

/// Split only at UTF-8 boundaries and budget for worst-case JSON escaping.
#[cfg(any(feature = "client", test))]
pub(crate) fn paste_chunks(mut text: &str) -> impl Iterator<Item = Input> {
    const CHUNK_BYTES: usize = (MAX_FRAME_BYTES - 128) / 6;
    let mut first = true;
    std::iter::from_fn(move || {
        if text.is_empty() && !first {
            return None;
        }
        let (chunk, rest) = text.split_at(text.floor_char_boundary(CHUNK_BYTES.min(MAX_KEY_BYTES)));
        text = rest;
        let frame = Input::PasteChunk {
            text: chunk.into(),
            first,
            last: rest.is_empty(),
        };
        first = false;
        Some(frame)
    })
}

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize)]
pub struct Pointer {
    pub row: u16,
    pub column: u16,
    pub action: PointerAction,
    pub button: Option<PointerButton>,
    pub pressed: bool,
    pub shift: bool,
    pub control: bool,
    pub alt: bool,
    pub platform: bool,
}

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PointerAction {
    Press,
    Release,
    #[default]
    Motion,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PointerButton {
    Left,
    Middle,
    Right,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TerminalNotice {
    Bell,
    CopyUnavailable,
    CommandOutput {
        text: String,
    },
    Title {
        title: String,
    },
    ClipboardWrite {
        text: String,
    },
    ClipboardRead {
        id: u64,
    },
    SearchResult {
        found: bool,
    },
    Notification {
        title: String,
        body: String,
    },
    /// Sent only to the client that asked with [`Input::Replace`].
    Replaced {
        id: u64,
        outcome: ReplaceOutcome,
    },
}

/// What became of one [`Input::Replace`].
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ReplaceOutcome {
    /// The program shows the new text.
    Applied,
    /// The new text was written and the program did not show it in time.
    Unconfirmed,
    /// Nothing was changed and only the suffix was typed. `reason` is for
    /// diagnosis: newer hosts can give one this client does not know.
    Refused { reason: String },
}

#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TerminalKey {
    pub name: String,
    pub text: Option<String>,
    pub shift: bool,
    pub control: bool,
    pub alt: bool,
    pub repeat: bool,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub additional_presses: u8,
}

fn is_zero(value: &u8) -> bool {
    *value == 0
}

impl TerminalKey {
    pub fn fits_frame(&self) -> bool {
        self.name.len() <= 64
            && self.text.as_ref().is_none_or(|text| text.len() <= 128)
            && (self.additional_presses == 0
                || (self.additional_presses < 128
                    && matches!(self.name.as_str(), "backspace" | "delete")
                    && self.text.is_none()
                    && !self.shift
                    && !self.control
                    && !self.alt
                    && !self.repeat))
    }
}
/// A running host-owned PTY. IDs are valid for the lifetime of this host process.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct TerminalSession {
    pub id: String,
    pub cwd: PathBuf,
    pub target: TerminalTarget,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub working_directory: Option<PathBuf>,
}

impl TerminalSession {
    pub fn matches(&self, request: &OpenTerminal) -> bool {
        match (&self.target, request) {
            (TerminalTarget::ProjectShell { project: owner }, OpenTerminal::Shell { project }) => {
                owner.as_ref().unwrap_or(&self.cwd) == project
            }
            (TerminalTarget::HostShell, OpenTerminal::HostShell) => true,
            (
                TerminalTarget::NativeSession { scope, thread },
                OpenTerminal::NativeSession {
                    scope: target,
                    thread: target_thread,
                },
            ) => scope == target && thread == target_thread,
            _ => false,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TerminalTarget {
    ProjectShell {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        project: Option<PathBuf>,
    },
    HostShell,
    NativeSession {
        scope: ox_desk_core::host_protocol::Scope,
        thread: String,
    },
}

/// Text frames have an explicit tag. Binary frames carry only viewport updates.
#[derive(Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(crate) enum Control {
    Selected {
        version: u16,
        capability: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        features: Vec<String>,
    },
    Review {
        review: String,
        cwd: PathBuf,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        cancels_turn: bool,
    },
    Running {
        running: bool,
    },
    Session {
        session: TerminalSession,
    },
    Sessions {
        sessions: Vec<TerminalSession>,
    },
    /// The ID that attaches to this provider sign-in again. Sent only to a
    /// client that offers `keep_login`.
    Login {
        login: String,
    },
    Notice {
        notice: TerminalNotice,
    },
    Closed {
        closed: bool,
    },
    /// Whether the viewports that follow show history. Sent before the first
    /// one it changed for; a client without this frame ignores it.
    ScrolledBack {
        scrolled_back: bool,
    },
    Error {
        error: String,
    },
    Exit {
        #[serde(deserialize_with = "required_exit")]
        exit: Option<i32>,
    },
    #[serde(other)]
    Unknown,
}

fn required_exit<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<i32>, D::Error> {
    Option::deserialize(d)
}

pub enum Event {
    Review {
        review: String,
        cwd: PathBuf,
        cancels_turn: bool,
    },
    Running {
        running: bool,
    },
    Viewport(Viewport),
    Session {
        session: TerminalSession,
    },
    Sessions {
        sessions: Vec<TerminalSession>,
    },
    Notice {
        notice: TerminalNotice,
    },
    Closed {
        closed: bool,
    },
    /// This provider sign-in can be attached to again with this ID.
    Login {
        login: String,
    },
    Error {
        error: String,
    },
    Exit {
        exit: Option<i32>,
    },
    Unknown(serde::de::IgnoredAny),
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_suggested_command_waits_at_the_prompt_without_a_final_newline() {
        assert_eq!(prompt_text("\nsudo id\r\n\n").as_deref(), Some("sudo id"));
        assert_eq!(
            prompt_text("cd demo\r\n  make \\\n    install\n").as_deref(),
            Some("cd demo\n  make \\\n    install")
        );
        assert_eq!(prompt_text(" \n\n"), None);
    }

    #[test]
    fn oversized_paste_frames_preserve_utf8_and_bound_json() {
        let text = "\0".repeat(5408) + &"🙂ø".repeat(5000);
        let frames: Vec<_> = paste_chunks(&text).collect();
        let len = frames.len();
        assert!(len > 2);
        let mut joined = String::new();
        for (index, frame) in frames.into_iter().enumerate() {
            assert!(frame.fits_frame());
            let Input::PasteChunk { text, first, last } = frame else {
                panic!("paste chunk expected")
            };
            assert_eq!(first, index == 0);
            assert_eq!(last, index + 1 == len);
            joined.push_str(&text);
        }
        assert_eq!(joined, text);
    }

    #[test]
    fn a_project_shell_without_an_explicit_project_uses_its_starting_directory() {
        let session: TerminalSession = serde_json::from_value(serde_json::json!({
            "id": "test",
            "cwd": "/workspace",
            "target": { "kind": "project_shell" }
        }))
        .unwrap();
        assert!(session.matches(&OpenTerminal::Shell {
            project: "/workspace".into(),
        }));
    }

    #[test]
    fn keeping_a_login_is_offered_only_by_a_client_that_can_return_to_it() {
        // An older client says nothing, and its sign-in ends with its socket.
        let older: Offers =
            serde_json::from_value(json!({"versions": [3], "capabilities": []})).unwrap();
        assert!(!older.keep_login);
        // Clients that did not ask send the bytes they always sent.
        let plain = serde_json::to_value(Offers::local()).unwrap();
        assert!(plain.get("keep_login").is_none());
        let kept = Offers {
            keep_login: true,
            ..Offers::local()
        };
        assert_eq!(serde_json::to_value(kept).unwrap()["keep_login"], true);
        assert!(matches!(
            serde_json::from_str::<Control>(r#"{"type":"login","login":"id"}"#).unwrap(),
            Control::Login { login } if login == "id"
        ));
    }

    #[test]
    fn terminal_events_require_tags_and_ignore_unknown_tags() {
        assert!(serde_json::from_str::<Control>(r#"{"exit":null}"#).is_err());
        assert!(serde_json::from_str::<Control>(r#"{"type":"exit"}"#).is_err());
        assert!(matches!(
            serde_json::from_str::<Control>(r#"{"type":"heartbeat","exit":null}"#).unwrap(),
            Control::Unknown
        ));
        assert!(matches!(
            serde_json::from_str::<Control>(r#"{"type":"exit","exit":null}"#).unwrap(),
            Control::Exit { exit: None }
        ));
    }

    #[test]
    fn terminal_scroll_uses_bounded_signed_row_deltas() {
        assert_eq!(
            serde_json::to_value(Input::Scroll { rows: -12 }).unwrap(),
            json!({"type": "scroll", "rows": -12})
        );
        assert!(scroll_allowed(-(MAX_ROWS as i16)));
        assert!(scroll_allowed(MAX_ROWS as i16));
        assert!(!scroll_allowed(0));
        assert!(!scroll_allowed(MAX_ROWS as i16 + 1));
        assert!(!scroll_allowed(i16::MIN));
    }

    #[test]
    fn returning_to_the_live_end_works_on_every_host_generation() {
        // The distance is the client's own and never reaches the host.
        assert_eq!(
            serde_json::to_value(Input::ScrollToBottom { scrolled_rows: 9 }).unwrap(),
            json!({"type": "scroll_to_bottom"})
        );
        assert!(matches!(
            serde_json::from_str(r#"{"type":"scroll_to_bottom"}"#).unwrap(),
            Input::ScrollToBottom { .. }
        ));
        let steps: Vec<_> = scroll_steps(450)
            .map(|step| match step {
                Input::Scroll { rows } => {
                    assert!(scroll_allowed(rows));
                    rows
                }
                _ => panic!("an older host only knows scroll"),
            })
            .collect();
        assert_eq!(steps, [200, 200, 50]);
        assert_eq!(scroll_steps(0).count(), 0);
    }

    #[test]
    fn a_selection_frame_without_features_is_an_older_host() {
        let selected = |frame: &str| match serde_json::from_str(frame).unwrap() {
            Control::Selected { features, .. } => features,
            _ => panic!("expected the selection frame"),
        };
        assert!(selected(r#"{"type":"selected","version":3,"capability":"c"}"#).is_empty());
        assert_eq!(
            selected(
                r#"{"type":"selected","version":3,"capability":"c","features":["scroll-to-bottom","later"]}"#
            ),
            ["scroll-to-bottom", "later"]
        );
    }

    #[test]
    fn replacement_frames_keep_their_shape() {
        assert_eq!(
            serde_json::to_value(Input::Replace {
                id: 7,
                old: "teh".into(),
                new: "the".into(),
                suffix: " ".into(),
            })
            .unwrap(),
            json!({"type": "replace", "id": 7, "old": "teh", "new": "the", "suffix": " "})
        );
        for (outcome, frame) in [
            (ReplaceOutcome::Applied, json!("applied")),
            (ReplaceOutcome::Unconfirmed, json!("unconfirmed")),
            (
                ReplaceOutcome::Refused {
                    reason: "timeout".into(),
                },
                json!({"refused": {"reason": "timeout"}}),
            ),
        ] {
            let frame = json!({"kind": "replaced", "id": 7, "outcome": frame});
            let notice = TerminalNotice::Replaced { id: 7, outcome };
            assert_eq!(serde_json::to_value(&notice).unwrap(), frame);
            assert!(matches!(
                serde_json::from_value(frame).unwrap(),
                TerminalNotice::Replaced { id: 7, .. }
            ));
        }
        assert!(HOST_FEATURES.contains(&"replace-text"));
    }

    #[test]
    fn terminal_links_preserve_unicode_ranges_and_validate_browser_targets() {
        let text = "→ (https://example.com/a(b)), <http://localhost:8000?q=1&b=2>\nhttps://user:pass@example.com";
        let links = web_links(text);
        assert_eq!(links.len(), 2);
        assert_eq!(&text[links[0].0.clone()], "https://example.com/a(b)");
        assert_eq!(links[0].1.as_str(), "https://example.com/a(b)");
        assert_eq!(&text[links[1].0.clone()], "http://localhost:8000?q=1&b=2");
    }

    // Fixtures below are the frames ox-host-web/src/operator.rs sends to the
    // paired client. A change to either side has to keep them true.
    #[test]
    fn operator_events_from_the_host_reach_a_typed_client() {
        let Control::Review {
            review,
            cwd,
            cancels_turn,
        } = serde_json::from_str(
            r#"{"type":"review","review":"ox login claude","cwd":"/work/ox"}"#,
        )
        .unwrap()
        else {
            panic!("expected the review frame");
        };
        assert_eq!(review, "ox login claude");
        assert_eq!(cwd, PathBuf::from("/work/ox"));
        assert!(!cancels_turn);
        assert!(matches!(
            serde_json::from_str::<Control>(
                r#"{"type":"review","review":"sudo -- true","cwd":"/work/ox","cancels_turn":true}"#
            )
            .unwrap(),
            Control::Review {
                cancels_turn: true,
                ..
            }
        ));

        assert!(matches!(
            serde_json::from_str::<Control>(r#"{"type":"running","running":true}"#).unwrap(),
            Control::Running { running: true }
        ));

        assert!(matches!(
            serde_json::from_str::<Control>(
                r#"{"type":"error","error":"Terminal review expired."}"#
            )
            .unwrap(),
            Control::Error { .. }
        ));
        assert!(matches!(
            serde_json::from_str::<Control>(r#"{"type":"exit","exit":0}"#).unwrap(),
            Control::Exit { exit: Some(0) }
        ));
    }

    #[test]
    fn operator_input_frames_are_the_ones_the_host_accepts() {
        assert_eq!(
            serde_json::to_value(Input::Run).unwrap(),
            json!({"type":"run"})
        );
        assert_eq!(
            serde_json::to_value(Input::Keys {
                text: "text".into()
            })
            .unwrap(),
            json!({"type":"keys","text":"text"})
        );
        assert_eq!(
            serde_json::to_value(Input::Resize { rows: 24, cols: 80 }).unwrap(),
            json!({"type":"resize","rows":24,"cols":80})
        );
        // The same bytes must parse back where the host reads them.
        for frame in [
            r#"{"type":"run"}"#,
            r#"{"type":"keys","text":"ls\r"}"#,
            r#"{"type":"resize","rows":8,"cols":20}"#,
            r#"{"type":"resync"}"#,
            r#"{"type":"cancel"}"#,
        ] {
            serde_json::from_str::<Input>(frame).unwrap();
        }
        // The tag is what selects a frame: none, or an unknown one, is refused.
        assert!(serde_json::from_str::<Input>(r#"{"type":"unknown"}"#).is_err());
        assert!(serde_json::from_str::<Input>(r#"{"text":"x"}"#).is_err());
        assert!(serde_json::from_str::<Input>(r#"{}"#).is_err());
    }

    #[test]
    fn operator_input_bounds_match_the_hosts_frame_rules() {
        assert_eq!(MAX_KEY_BYTES, 8192);
        assert_eq!(MAX_FRAME_BYTES, 32768);
        assert!(size_allowed(MIN_ROWS, MIN_COLS));
        assert!(size_allowed(MAX_ROWS, MAX_COLS));
        assert!(!size_allowed(MIN_ROWS - 1, MIN_COLS));
        assert!(!size_allowed(MAX_ROWS + 1, MAX_COLS));
        assert!(!size_allowed(MIN_ROWS, MIN_COLS - 1));
        assert!(!size_allowed(MAX_ROWS, MAX_COLS + 1));
    }

    #[test]
    fn only_the_stock_codex_device_page_is_opened() {
        let stock = "\
Follow these steps to sign in with ChatGPT using device code authorization:
1. Open this link in your browser and sign in to your account
   https://auth.openai.com/codex/device
2. Enter this one-time code
   ABCD-1234
(expires in 15 minutes)";
        assert_eq!(
            codex_device_url(stock).as_deref(),
            Some("https://auth.openai.com/codex/device")
        );
        // The host may also hand the complete line over on its own.
        assert_eq!(
            codex_device_url("https://auth.openai.com/codex/device").as_deref(),
            Some("https://auth.openai.com/codex/device")
        );
        // A screen without the exact stock page yields no link at all, so
        // nothing else the program prints can reach the browser.
        for screen in [
            "no link here",
            "https://auth.openai.com.evil.test/codex/device",
            "http://auth.openai.com/codex/device",
            "https://auth.openai.com@evil.test/codex/device",
            "https://auth.openai.com:8443/codex/device",
            "https://auth.openai.com/codex/device/extra",
            "https://auth.openai.com/codex/device?next=https://evil.test",
            "https://evil.test/?next=https://auth.openai.com/codex/device",
            "https://chatgpt.com/codex/device",
            "https://accounts.google.com/o/oauth2/auth?client_id=x",
        ] {
            assert_eq!(codex_device_url(screen), None, "{screen}");
        }
    }
    #[test]
    fn device_code_requires_the_stock_prompt_and_a_code_shaped_line() {
        assert_eq!(
            codex_device_code(
                "2. Enter this one-time code (expires in 15 minutes)\n  ABCD-EFGH-1234 "
            ),
            Some("ABCD-EFGH-1234")
        );
        assert_eq!(codex_device_code("ABCD-EFGH-1234"), None);
        assert_eq!(
            codex_device_code("Enter this one-time code\nhttps://example.test/token"),
            None
        );
    }

    #[test]
    fn only_the_official_claude_sign_in_pages_are_opened() {
        let stock = "\
Opening your browser to sign in.
If the browser didn't open, visit:
https://platform.claude.com/oauth/authorize?code=true&client_id=fixture&state=fixture
Paste code here if prompted > ";
        assert_eq!(
            claude_login_url(stock).as_deref(),
            Some(
                "https://platform.claude.com/oauth/authorize?code=true&client_id=fixture&state=fixture"
            )
        );
        for (text, expected) in [
            (
                "Browser didn't open? Visit: https://claude.ai/oauth/authorize?code=true&client_id=x",
                Some("https://claude.ai/oauth/authorize?code=true&client_id=x"),
            ),
            (
                "https://console.anthropic.com/oauth/authorize?code=true&client_id=x",
                Some("https://console.anthropic.com/oauth/authorize?code=true&client_id=x"),
            ),
            // The browser operator checks the origin and a `/oauth/` path, not
            // one exact pathname.
            (
                "https://claude.ai/v1/oauth/authorize?code=true",
                Some("https://claude.ai/v1/oauth/authorize?code=true"),
            ),
            // A different host, scheme, port, credentials or path is not the
            // stock page and never reaches the system browser.
            ("http://claude.ai/oauth/authorize?code=true", None),
            (
                "https://claude.ai.evil.test/oauth/authorize?code=true",
                None,
            ),
            ("https://evil@claude.ai/oauth/authorize?code=true", None),
            ("https://claude.ai:8443/oauth/authorize?code=true", None),
            ("https://claude.ai/not-oauth/authorize?code=true", None),
            (
                "https://claude.com/cai/oauth/authorize?client_id=fixture&state=fixture",
                Some("https://claude.com/cai/oauth/authorize?client_id=fixture&state=fixture"),
            ),
            ("https://claude.com/other/oauth/authorize?code=true", None),
            (
                "https://user@claude.com/cai/oauth/authorize?code=true",
                None,
            ),
            ("https:claude.ai/oauth/authorize?code=true", None),
            (
                "https://evil.test/?next=https://claude.ai/oauth/authorize",
                None,
            ),
            ("https://", None),
            ("no link here", None),
        ] {
            assert_eq!(claude_login_url(text).as_deref(), expected, "{text}");
        }
    }

    #[test]
    fn wrapped_terminal_frames_cannot_replace_the_host_captured_page() {
        let complete = "https://claude.com/cai/oauth/authorize?client_id=fixture&state=long-state";
        let wrapped = "https://claude.com/cai/oauth/authorize?client_id=fix\nture&state=long-state";
        assert!(capture_login_url(claude_login_url, false, None, wrapped).is_some());
        assert_eq!(
            capture_login_url(claude_login_url, true, Some(complete), wrapped).as_deref(),
            Some(complete),
        );
        assert_eq!(
            capture_login_url(claude_login_url, true, None, wrapped),
            None
        );
    }

    #[test]
    fn a_pasted_claude_code_is_one_printable_line_inside_the_input_bound() {
        assert_eq!(claude_auth_code("  fixture-code\n"), Some("fixture-code"));
        assert_eq!(
            claude_auth_code("https://claude.ai/oauth/authorize?code=fixture&state=fixture"),
            Some("https://claude.ai/oauth/authorize?code=fixture&state=fixture")
        );
        assert_eq!(claude_auth_code("   "), None);
        assert_eq!(claude_auth_code("one\ntwo"), None);
        assert_eq!(claude_auth_code("code\rvalue"), None);
        // One byte of the host's input bound is left for the line ending the
        // caller appends, so the terminal receives the whole code.
        let longest = "x".repeat(MAX_KEY_BYTES - 1);
        assert_eq!(claude_auth_code(&longest), Some(longest.as_str()));
        assert_eq!(claude_auth_code(&"x".repeat(MAX_KEY_BYTES)), None);
    }

    #[test]
    fn a_pasted_antigravity_code_is_one_printable_line_inside_the_input_bound() {
        // `agy acp --login` accepts the Google authorization code at its
        // prompt after the host captured the complete sign-in page.
        assert_eq!(
            antigravity_auth_code("  4/fixture-code\n"),
            Some("4/fixture-code")
        );
        assert_eq!(antigravity_auth_code("   "), None);
        assert_eq!(antigravity_auth_code("one\ntwo"), None);
        assert_eq!(antigravity_auth_code("code\rvalue"), None);
        let longest = "x".repeat(MAX_KEY_BYTES - 1);
        assert_eq!(antigravity_auth_code(&longest), Some(longest.as_str()));
        assert_eq!(antigravity_auth_code(&"x".repeat(MAX_KEY_BYTES)), None);
    }

    #[test]
    fn login_presets_are_the_ones_the_host_accepts() {
        for (terminal, preset) in [
            (OpenTerminal::CodexLogin, "codex-login"),
            (OpenTerminal::ClaudeLogin, "claude-login"),
            (OpenTerminal::AntigravityLogin, "antigravity-login"),
        ] {
            assert_eq!(
                serde_json::to_value(terminal).unwrap(),
                json!({"preset": preset})
            );
        }
        assert_eq!(
            serde_json::to_value(OpenTerminal::login(ox_desk_core::runtime::Runtime::Claude))
                .unwrap(),
            json!({"preset":"claude-login"})
        );
        assert_eq!(
            serde_json::to_value(OpenTerminal::login(
                ox_desk_core::runtime::Runtime::Antigravity
            ))
            .unwrap(),
            json!({"preset":"antigravity-login"})
        );
    }

    #[test]
    fn shell_requests_keep_the_project_and_host_wire_forms_distinct() {
        // The browser opens the host shell with no project, and each paired
        // shell names its exact registered project. Both are `shell` presets.
        assert_eq!(
            serde_json::to_value(OpenTerminal::HostShell).unwrap(),
            json!({"preset": "shell"})
        );
        assert_eq!(
            serde_json::to_value(OpenTerminal::Shell {
                project: "/srv/work".into()
            })
            .unwrap(),
            json!({"preset": "shell", "project": "/srv/work"})
        );
    }

    #[test]
    fn terminal_protocol_offers_are_part_of_the_signed_launch_payload() {
        let request = VersionedOpenTerminal {
            protocols: Offers::local(),
            request: OpenTerminal::HostShell,
        };
        assert_eq!(
            serde_json::to_value(request).unwrap(),
            json!({
                "protocols": {
                    "versions": [3],
                    "capabilities": ["zstd-binary-viewport-rich-delta"],
                    "immediate_start": true
                },
                "preset": "shell"
            })
        );
    }

    #[test]
    fn negotiation_uses_a_common_version_and_capability() {
        let mut peer = Offers::local();
        peer.versions.extend([1, 2, 4, u16::MAX]);
        peer.capabilities.push("future-codec".into());
        assert_eq!(peer.select(), Some(TERMINAL_PROTOCOLS[0]));
        peer.versions.retain(|&version| version != 3);
        assert_eq!(peer.select(), None);
        peer.versions.push(3);
        peer.capabilities.swap_remove(0);
        assert_eq!(peer.select(), None);
    }

    #[test]
    fn either_upgrade_order_selects_the_retained_codec() {
        let stable = Offers::local();
        let mut newer = Offers::local();
        newer.versions.push(4);
        newer.capabilities.push("next-viewport-codec".into());
        let upgraded_host = [
            TERMINAL_PROTOCOLS[0],
            ProtocolSelection {
                version: 4,
                capability: "next-viewport-codec",
            },
        ];
        assert_eq!(
            stable.select_from(&upgraded_host),
            Some(TERMINAL_PROTOCOLS[0])
        );
        assert_eq!(newer.select(), Some(TERMINAL_PROTOCOLS[0]));
        assert_eq!(newer.select_from(&upgraded_host), Some(upgraded_host[1]));

        // Opening parameters can grow within the signed offer without forcing
        // an existing peer to accept new fields on the operation itself.
        #[derive(Deserialize)]
        struct EarlierOffer {
            versions: Vec<u16>,
            capabilities: Vec<String>,
        }
        let themed = Offers::with_theme(Some(ClientTheme {
            foreground: [1, 2, 3],
            background: [4, 5, 6],
            cursor: [7, 8, 9],
            ansi: [[0; 3]; 16],
        }));
        let decoded: EarlierOffer =
            serde_json::from_value(serde_json::to_value(themed).unwrap()).unwrap();
        assert_eq!(decoded.versions, stable.versions);
        assert_eq!(decoded.capabilities, stable.capabilities);
    }

    #[test]
    fn antigravity_login_url_keeps_the_complete_line_google_prints() {
        // The shape `agy acp --login` prints, byte for byte as the host captures
        // it and as the browser fixture expects to open it.
        let stock = concat!(
            "https://accounts.google.com/o/oauth2/auth?access_type=offline",
            "&client_id=fixture.apps.googleusercontent.com&code_challenge=fixture",
            "&code_challenge_method=S256",
            "&redirect_uri=https%3A%2F%2Fantigravity.google%2Foauth-callback",
            "&response_type=code",
            "&scope=https%3A%2F%2Fwww.googleapis.com%2Fauth%2Fuserinfo.email",
            "&state=fixture%2Bstate%2Fvalue",
        );
        assert_eq!(antigravity_login_url(stock), Some(stock));
        // The v2 endpoint is the other path the CLI is known to print, and the
        // bytes survive untouched: no re-serialisation, plus signs stay plus.
        let v2 = "https://accounts.google.com/o/oauth2/v2/auth?client_id=c&state=a+b&scope=s%3A1";
        assert_eq!(antigravity_login_url(v2), Some(v2));
        // A cut in the scheme, authority or path is refused, not repaired.
        for cut in [
            "https://acc",
            "https://accounts.google.com",
            "https://accounts.google.com/o/oauth2/aut",
        ] {
            assert_eq!(antigravity_login_url(cut), None, "{cut:?}");
        }
        // A cut inside the query is still a well-formed URL, so the parser
        // cannot tell a wrapped tail from a complete page. That is why the
        // caller must pass the host's captured line and never a screen: the
        // capture keeps the line whole before the terminal wraps it.
        assert!(antigravity_login_url(&stock[..stock.len() / 2]).is_some());
    }

    #[test]
    fn antigravity_login_url_refuses_anything_but_the_exact_google_page() {
        let stock = "https://accounts.google.com/o/oauth2/auth?client_id=x";
        // The same URL inside a screen is not one complete captured line, so a
        // terminal that wrapped or prefixed it cannot authorize a browser open.
        for screen in [
            format!("Open this link in a browser to log in with Google:\n\n{stock}"),
            format!("{stock}\n\nEnter the authorization code: "),
            format!("  {stock}"),
            format!("{stock} extra"),
            format!("{stock}\u{0}"),
        ] {
            assert_eq!(antigravity_login_url(&screen), None, "{screen:?}");
        }
        for line in [
            "",
            "Open this link in a browser to log in with Google:",
            "http://accounts.google.com/o/oauth2/auth?client_id=x",
            "https://accounts.google.com.evil.test/o/oauth2/auth?client_id=x",
            "https://evil.test/o/oauth2/auth?client_id=x",
            "https://accounts.google.com@evil.test/o/oauth2/auth?client_id=x",
            "https://user:pass@accounts.google.com/o/oauth2/auth?client_id=x",
            "https://accounts.google.com:8443/o/oauth2/auth?client_id=x",
            "https://accounts.google.com/o/oauth2/auth",
            "https://accounts.google.com/o/oauth2/auth?",
            "https://accounts.google.com/o/oauth2/auth/?client_id=x",
            "https://accounts.google.com/o/oauth2/consent?client_id=x",
            "https://accounts.google.com/o/oauth2/auth?client_id=x#fragment",
        ] {
            assert_eq!(antigravity_login_url(line), None, "{line:?}");
        }
    }
}
