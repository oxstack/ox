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
}
