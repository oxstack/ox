//! Reviewed actions and screen updates exchanged on the operator WebSocket.
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// The host ends the operator connection on an input frame outside these
/// bounds, so a typed client refuses one before it costs the terminal.
pub const MAX_KEY_BYTES: usize = 8192;
/// The WebSocket frame ceiling the host upgrades the operator socket with.
pub const MAX_FRAME_BYTES: usize = 32768;
pub const MIN_ROWS: u16 = 8;
pub const MAX_ROWS: u16 = 60;
pub const MIN_COLS: u16 = 20;
pub const MAX_COLS: u16 = 180;

pub fn size_allowed(rows: u16, cols: u16) -> bool {
    (MIN_ROWS..=MAX_ROWS).contains(&rows) && (MIN_COLS..=MAX_COLS).contains(&cols)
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

#[derive(Serialize)]
#[serde(tag = "preset", rename_all = "kebab-case")]
pub enum OpenTerminal {
    Shell {
        project: PathBuf,
    },
    NativeSession {
        scope: ox_desk_core::host_protocol::Scope,
        thread: String,
    },
    CodexLogin,
    ClaudeLogin,
    AntigravityLogin,
}

impl OpenTerminal {
    pub fn login(runtime: ox_desk_core::runtime::Runtime) -> Option<Self> {
        use ox_desk_core::runtime::Runtime;
        match runtime {
            Runtime::Codex => Some(Self::CodexLogin),
            Runtime::Claude => Some(Self::ClaudeLogin),
            Runtime::Antigravity => Some(Self::AntigravityLogin),
            Runtime::OpenCode => None,
        }
    }
}
#[derive(Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Input {
    Run,
    Keys { text: String },
    Resize { rows: u16, cols: u16 },
    Cancel,
}
#[derive(Deserialize)]
#[serde(untagged)]
pub enum Event {
    Review {
        review: String,
        cwd: PathBuf,
    },
    Running {
        running: bool,
    },
    Screen {
        screen: String,
        echo: Option<bool>,
        /// A complete sign-in URL the host captured from the terminal's last
        /// line, when the program wrapped it across the screen.
        login_url: Option<String>,
    },
    Error {
        error: String,
    },
    Exit {
        #[serde(deserialize_with = "exit_code")]
        exit: Option<i32>,
    },
    Unknown(serde::de::IgnoredAny),
}

fn exit_code<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<i32>, D::Error> {
    Option::deserialize(d)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn terminal_events_accept_new_metadata_without_treating_unknown_events_as_exit() {
        assert!(matches!(
            serde_json::from_str::<Event>(r#"{"screen":"ok","echo":true,"revision":1}"#).unwrap(),
            Event::Screen { .. }
        ));
        assert!(matches!(
            serde_json::from_str::<Event>(r#"{"heartbeat":42}"#).unwrap(),
            Event::Unknown(_)
        ));
        assert!(matches!(
            serde_json::from_str::<Event>(r#"{"exit":null}"#).unwrap(),
            Event::Exit { exit: None }
        ));
    }

    // Fixtures below are the frames ox-host-web/src/operator.rs sends and
    // assets/operator.js reads. A change to either side has to keep them true.
    #[test]
    fn operator_events_from_the_host_reach_a_typed_client() {
        let Event::Review { review, cwd } =
            serde_json::from_str(r#"{"review":"ox login claude","cwd":"/work/ox"}"#).unwrap()
        else {
            panic!("expected the review frame");
        };
        assert_eq!(review, "ox login claude");
        assert_eq!(cwd, PathBuf::from("/work/ox"));

        assert!(matches!(
            serde_json::from_str::<Event>(r#"{"running":true}"#).unwrap(),
            Event::Running { running: true }
        ));

        let Event::Screen {
            screen,
            echo,
            login_url,
        } = serde_json::from_str(
            r#"{"screen":"Open this URL","echo":false,"login_url":"https://accounts.google.com/o/oauth2/auth?client_id=x"}"#,
        )
        .unwrap()
        else {
            panic!("expected a screen frame");
        };
        assert_eq!(screen, "Open this URL");
        assert_eq!(echo, Some(false));
        assert_eq!(
            login_url.as_deref(),
            Some("https://accounts.google.com/o/oauth2/auth?client_id=x")
        );

        let Event::Screen {
            echo, login_url, ..
        } = serde_json::from_str(r#"{"screen":"$ "}"#).unwrap()
        else {
            panic!("expected a screen frame");
        };
        assert_eq!(echo, None);
        assert_eq!(login_url, None);

        assert!(matches!(
            serde_json::from_str::<Event>(r#"{"error":"Terminal review expired."}"#).unwrap(),
            Event::Error { .. }
        ));
        assert!(matches!(
            serde_json::from_str::<Event>(r#"{"exit":0}"#).unwrap(),
            Event::Exit { exit: Some(0) }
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
}
