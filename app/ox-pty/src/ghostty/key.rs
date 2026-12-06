use super::{Engine, checked, ffi::*};
use std::{ffi::c_int, io, ptr::null};

/// A GPUI-style key press, independent of the UI toolkit and wire protocol.
/// Send committed IME text directly as terminal input.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct KeyEvent<'a> {
    /// Lowercase named key (such as "pageup") or a logical printable key.
    /// A logical name cannot identify the physical position or keypad origin.
    pub key: &'a str,
    /// Text produced by the key before Ctrl/Meta transformations, if available.
    pub utf8: Option<&'a str>,
    pub shift: bool,
    pub control: bool,
    /// Terminal Alt/Meta.
    pub alt: bool,
    /// Super/Command. Filter application shortcuts before encoding.
    pub platform: bool,
    pub repeat: bool,
}

pub(super) struct Encoder {
    encoder: Handle,
    event: Handle,
}

impl Encoder {
    pub(super) fn new() -> io::Result<Self> {
        let mut keys = Self {
            encoder: std::ptr::null_mut(),
            event: std::ptr::null_mut(),
        };
        // SAFETY: Each out pointer belongs to the input state being constructed.
        unsafe {
            checked(
                "key encoder creation",
                ghostty_key_encoder_new(null(), &mut keys.encoder),
            )?;
            checked(
                "key event creation",
                ghostty_key_event_new(null(), &mut keys.event),
            )?;
        }
        Ok(keys)
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        // SAFETY: These are owned handles or null during partial construction.
        unsafe {
            ghostty_key_event_free(self.event);
            ghostty_key_encoder_free(self.encoder);
        }
    }
}

impl Engine {
    pub(crate) fn encode_key(&self, key: KeyEvent<'_>) -> io::Result<Vec<u8>> {
        let special = named_key(key.key);
        let name = if key.key == "space" { " " } else { key.key };
        let logical = single_printable(name);
        // Some platforms omit text for Ctrl/Alt and return C0 or function-key
        // codes for special keys. Ghostty expects printable text only.
        let supplied = key
            .utf8
            .filter(|text| !text.is_empty() && text.chars().all(printable));
        let text = if special != KEY_UNIDENTIFIED && special != KEY_SPACE {
            ""
        } else if let Some(text) = supplied {
            text
        } else if logical.is_some_and(|ch| ch.is_ascii())
            && (key.control || key.alt || special == KEY_SPACE)
        {
            name
        } else {
            ""
        };
        let mut shifted = [0; 4];
        let text = if supplied.is_none() && key.shift && text.len() == 1 {
            char::from(text.as_bytes()[0].to_ascii_uppercase()).encode_utf8(&mut shifted)
        } else {
            text
        };
        // GPUI can supply an ASCII equivalent in the logical name for a
        // non-ASCII layout. Prefer actual layout text when Shift is inactive.
        let codepoint = single_printable(text);
        let unshifted = if key.shift {
            logical.or(codepoint)
        } else {
            codepoint.or(logical)
        };
        let mods = (u16::from(key.shift) * MOD_SHIFT)
            | (u16::from(key.control) * MOD_CTRL)
            | (u16::from(key.alt) * MOD_ALT)
            | (u16::from(key.platform) * MOD_SUPER);
        let consumed = if key.shift && supplied.is_some() && logical.is_some() && text != name {
            MOD_SHIFT
        } else {
            0
        };

        let Encoder { encoder, event } = self.encoder;
        // SAFETY: The screen mutex serializes access to both native handles.
        // The event borrows text only until the encoding below is complete.
        unsafe {
            checked(
                "key encoder modes",
                ghostty_key_encoder_set_from_terminal(encoder, self.terminal),
            )?;
            // The client already resolved macOS Option composition. Only
            // a portable Alt modifier belongs in Ghostty's Meta path.
            if key.alt {
                checked(
                    "key encoder Alt",
                    ghostty_key_encoder_set(
                        encoder,
                        KEY_OPT_MACOS_OPTION_AS_ALT,
                        (&OPTION_AS_ALT_TRUE as *const c_int).cast(),
                    ),
                )?;
            }
            checked("key code", ghostty_key_event_set_key(event, special))?;
            checked(
                "key action",
                ghostty_key_event_set_action(
                    event,
                    if key.repeat { KEY_REPEAT } else { KEY_PRESS },
                ),
            )?;
            checked("key modifiers", ghostty_key_event_set_mods(event, mods))?;
            checked(
                "key consumed modifiers",
                ghostty_key_event_set_consumed_mods(event, consumed),
            )?;
            checked(
                "key codepoint",
                ghostty_key_event_set_unshifted_codepoint(event, unshifted.map_or(0, u32::from)),
            )?;
            checked(
                "key text",
                ghostty_key_event_set_utf8(
                    event,
                    Utf8 {
                        ptr: text.as_ptr(),
                        len: text.len(),
                    },
                ),
            )?;

            let mut bytes = vec![0; 32];
            let mut written = 0;
            let mut result = ghostty_key_encoder_encode(
                encoder,
                event,
                bytes.as_mut_ptr(),
                bytes.len(),
                &mut written,
            );
            if result == OUT_OF_SPACE {
                bytes.resize(written, 0);
                result = ghostty_key_encoder_encode(
                    encoder,
                    event,
                    bytes.as_mut_ptr(),
                    bytes.len(),
                    &mut written,
                );
            }
            checked(
                "clear borrowed key text",
                ghostty_key_event_set_utf8(
                    event,
                    Utf8 {
                        ptr: null(),
                        len: 0,
                    },
                ),
            )?;
            checked("key encoding", result)?;
            bytes.truncate(written);
            Ok(bytes)
        }
    }
}

fn printable(ch: char) -> bool {
    !ch.is_control() && !('\u{f700}'..='\u{f8ff}').contains(&ch)
}

fn single_printable(text: &str) -> Option<char> {
    let mut chars = text.chars();
    let ch = chars.next()?;
    (chars.next().is_none() && printable(ch)).then_some(ch)
}

fn named_key(key: &str) -> c_int {
    match key {
        "backspace" => KEY_BACKSPACE,
        "enter" | "return" => KEY_ENTER,
        "space" | " " => KEY_SPACE,
        "tab" => KEY_TAB,
        "delete" => KEY_DELETE,
        "end" => KEY_END,
        "home" => KEY_HOME,
        "insert" => KEY_INSERT,
        "pagedown" => KEY_PAGE_DOWN,
        "pageup" => KEY_PAGE_UP,
        "down" => KEY_ARROW_DOWN,
        "left" => KEY_ARROW_LEFT,
        "right" => KEY_ARROW_RIGHT,
        "up" => KEY_ARROW_UP,
        "escape" => KEY_ESCAPE,
        _ => key
            .strip_prefix('f')
            .filter(|number| !number.starts_with('0') && number.bytes().all(|b| b.is_ascii_digit()))
            .and_then(|number| number.parse::<u8>().ok())
            .filter(|number| (1..=25).contains(number))
            .map_or(KEY_UNIDENTIFIED, |number| KEY_F1 + c_int::from(number - 1)),
    }
}
