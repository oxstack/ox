use gpui::{KeyDownEvent, Keystroke};
use ox_host_web::terminal_protocol::TerminalKey;

pub(crate) enum Input {
    Key(TerminalKey),
    Paste,
    Copy,
    Ignore,
}

/// Resolve platform shortcuts before applying terminal-only modifiers.
pub(crate) fn key(event: &KeyDownEvent, option_as_alt: bool, control: bool, alt: bool) -> Input {
    let k = &event.keystroke;
    let m = k.modifiers;
    if m.platform || (m.control && m.shift) {
        match k.key.as_str() {
            "v" => return Input::Paste,
            "c" => return Input::Copy,
            _ if m.platform => return Input::Ignore,
            _ => {}
        }
    }
    let key = terminal_key(
        k,
        event.is_held,
        cfg!(any(target_os = "macos", target_os = "ios")),
        option_as_alt,
        control,
        alt,
    );
    if cfg!(any(target_os = "ios", target_os = "android"))
        && event.prefer_character_input
        && key.text.as_deref().is_some_and(arrives_as_text)
        && !key.control
        && !key.alt
    {
        Input::Ignore
    } else {
        Input::Key(key)
    }
}

/// Whether the platform's text input delivers a key's text after the key. It
/// leaves out control characters, so Android's Enter and Tab, which carry one,
/// have to be sent as keys.
fn arrives_as_text(text: &str) -> bool {
    !text.is_empty() && !text.chars().any(char::is_control)
}

fn terminal_key(
    key: &Keystroke,
    repeat: bool,
    apple: bool,
    option_as_alt: bool,
    control: bool,
    alt: bool,
) -> TerminalKey {
    let m = key.modifiers;
    // Option composes a symbol on a printable key. A named key such as an arrow
    // has nothing to compose, so there it is Alt.
    let named = key.key_char.is_none() && key.key.chars().nth(1).is_some();
    TerminalKey {
        name: key.key.clone(),
        // AppKit provides the composed symbol as text. For terminal Meta use
        // the logical key instead so Option+7 can encode Alt+7.
        text: if apple && m.alt && option_as_alt {
            None
        } else {
            key.key_char.clone()
        },
        shift: m.shift,
        control: m.control || control,
        alt: alt || (m.alt && (!apple || option_as_alt || named)),
        repeat,
        additional_presses: 0,
    }
}

pub(crate) fn clipboard(cx: &gpui::App) -> Option<String> {
    cx.read_from_clipboard().and_then(|item| item.text())
}

pub(crate) fn confirm_paste(enabled: bool, bracketed: bool, text: &str) -> bool {
    enabled && !bracketed && text.contains(['\r', '\n'])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn norwegian_option_composes_text_unless_terminal_meta_is_enabled() {
        for (name, text) in [("7", "|"), ("2", "@")] {
            let stroke = Keystroke {
                key: name.into(),
                key_char: Some(text.into()),
                modifiers: gpui::Modifiers {
                    alt: true,
                    ..Default::default()
                },
            };
            let composed = terminal_key(&stroke, false, true, false, false, false);
            assert_eq!(composed.text.as_deref(), Some(text));
            assert!(!composed.alt);
            let meta = terminal_key(&stroke, false, true, true, false, false);
            assert_eq!(meta.name, name);
            assert_eq!(meta.text, None);
            assert!(meta.alt);
            assert!(terminal_key(&stroke, false, false, false, false, false).alt);
        }
    }

    #[test]
    fn enter_and_tab_do_not_wait_for_text_input() {
        for text in ["a", "7", "å", " "] {
            assert!(arrives_as_text(text), "{text:?}");
        }
        for text in ["\n", "\r", "\t", ""] {
            assert!(!arrives_as_text(text), "{text:?}");
        }
    }

    #[test]
    fn option_with_an_arrow_is_alt_on_apple_keyboards() {
        let stroke = |name: &str| Keystroke {
            key: name.into(),
            key_char: None,
            modifiers: gpui::Modifiers {
                alt: true,
                ..Default::default()
            },
        };
        assert!(terminal_key(&stroke("left"), false, true, false, false, false).alt);
        // A dead key waits for its letter and must not become Alt.
        assert!(!terminal_key(&stroke("e"), false, true, false, false, false).alt);
    }

    #[test]
    fn command_clipboard_shortcuts_leave_control_c_for_the_terminal() {
        let event = |name: &str, platform, control, shift| KeyDownEvent {
            keystroke: Keystroke {
                key: name.into(),
                key_char: None,
                modifiers: gpui::Modifiers {
                    platform,
                    control,
                    shift,
                    ..Default::default()
                },
            },
            is_held: false,
            prefer_character_input: false,
        };
        assert!(matches!(
            key(&event("v", true, false, false), false, false, false),
            Input::Paste
        ));
        assert!(matches!(
            key(&event("c", true, false, false), false, false, false),
            Input::Copy
        ));
        assert!(matches!(
            key(&event("v", false, true, true), false, false, false),
            Input::Paste
        ));
        assert!(
            matches!(key(&event("c", false, true, false), false, false, false), Input::Key(key) if key.control)
        );
    }

    #[test]
    fn confirms_only_unbracketed_multiline_paste_when_enabled() {
        assert!(confirm_paste(true, false, "first\rsecond"));
        assert!(confirm_paste(true, false, "first\n"));
        assert!(!confirm_paste(false, false, "first\nsecond"));
        assert!(!confirm_paste(true, true, "first\nsecond"));
        assert!(!confirm_paste(true, false, "first"));
    }
}
