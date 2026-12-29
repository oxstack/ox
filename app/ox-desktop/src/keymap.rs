//! Resolve the documented shortcuts against GPUI's primary modifier for this platform.
use gpui::{App, Keystroke, Modifiers};
use ox_desk_core::keys::{BINDINGS, Command};

pub fn bindings(cx: &App) -> Vec<(Keystroke, Command)> {
    let primary = if Modifiers::secondary_key(cx).platform {
        "cmd-"
    } else {
        "ctrl-"
    };
    BINDINGS
        .iter()
        .map(|b| {
            (
                Keystroke::parse_with_os(&b.chord.replace("mod-", primary), cx.platform_info().os)
                    .expect("valid documented binding"),
                b.command,
            )
        })
        .collect()
}

/// The keys for `command`, as this platform writes them.
pub fn label(command: Command) -> String {
    command.keys(cfg!(target_os = "macos"))
}

/// Keys a program in a focused terminal keeps, although the app binds them elsewhere: Escape,
/// Ctrl with a letter where Ctrl is the app's own modifier, and Cmd+F, which searches the
/// terminal. Chords with Alt or Shift stay with the app.
pub fn program_keeps(key: &Keystroke, macos: bool) -> bool {
    let m = key.modifiers;
    let letter = key.key.len() == 1 && key.key.as_bytes()[0].is_ascii_lowercase();
    if m == Modifiers::default() {
        key.key == "escape"
    } else if macos {
        m == Modifiers::command() && key.key == "f"
    } else {
        m == Modifiers::control() && letter
    }
}

#[cfg(test)]
mod tests {
    use super::program_keeps;
    use gpui::Keystroke;

    #[test]
    fn a_focused_terminal_keeps_its_control_keys_and_the_app_keeps_a_way_out() {
        let keeps =
            |chord: &'static str, macos| program_keeps(&Keystroke::parse(chord).unwrap(), macos);
        for chord in ["ctrl-k", "ctrl-l", "ctrl-b", "ctrl-n", "ctrl-f", "escape"] {
            assert!(keeps(chord, false), "{chord}");
        }
        for chord in ["ctrl-shift-k", "ctrl-shift-l", "ctrl-alt-1", "ctrl-,"] {
            assert!(!keeps(chord, false), "{chord}");
        }
        assert!(keeps("cmd-f", true) && keeps("escape", true));
        for chord in ["cmd-k", "cmd-l", "cmd-b", "cmd-n"] {
            assert!(!keeps(chord, true), "{chord}");
        }
    }
}
