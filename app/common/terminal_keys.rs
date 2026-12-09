//! Soft keys for a touch terminal: the accessory row above the system
//! keyboard and the extended key panel that can take the keyboard's place.
//!
//! The phone sends `Key` actions as terminal key events, which the host
//! encodes for the terminal's current modes. `Text` actions are typed text.
//! `ox-pty` tests every key here against the bytes the host writes.

/// A key event for the host's terminal key encoder.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Key {
    /// Lowercase key name as the host encoder reads it (`tab`, `pageup`, `c`).
    pub(crate) name: &'static str,
    pub(crate) shift: bool,
    pub(crate) control: bool,
}

impl Key {
    pub(crate) const fn named(name: &'static str) -> Self {
        Self {
            name,
            shift: false,
            control: false,
        }
    }

    pub(crate) const fn shifted(name: &'static str) -> Self {
        Self {
            name,
            shift: true,
            control: false,
        }
    }

    pub(crate) const fn control(name: &'static str) -> Self {
        Self {
            name,
            shift: false,
            control: true,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Action {
    Key(Key),
    /// Typed text. A sticky modifier applies to it as to a typed character.
    Text(&'static str),
    /// Holds Control for the next key.
    StickyControl,
    /// Holds Alt for the next key.
    StickyAlt,
    /// Pastes the clipboard.
    Paste,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct SoftKey {
    pub(crate) id: &'static str,
    pub(crate) label: &'static str,
    pub(crate) accessible: &'static str,
    pub(crate) action: Action,
}

const fn key(id: &'static str, label: &'static str, accessible: &'static str, key: Key) -> SoftKey {
    SoftKey {
        id,
        label,
        accessible,
        action: Action::Key(key),
    }
}

const fn text(id: &'static str, label: &'static str, accessible: &'static str) -> SoftKey {
    SoftKey {
        id,
        label,
        accessible,
        action: Action::Text(label),
    }
}

/// One horizontally scrolling row, in reach of the thumb above the keyboard.
pub(crate) const ACCESSORY: &[SoftKey] = &[
    key("terminal-escape", "esc", "Escape", Key::named("escape")),
    key("terminal-tab", "tab", "Tab", Key::named("tab")),
    key("terminal-back-tab", "⇤", "Shift Tab", Key::shifted("tab")),
    SoftKey {
        id: "terminal-control",
        label: "ctrl",
        accessible: "Control",
        action: Action::StickyControl,
    },
    SoftKey {
        id: "terminal-alt",
        label: "alt",
        accessible: "Alt",
        action: Action::StickyAlt,
    },
    key(
        "terminal-interrupt",
        "^C",
        "Interrupt, Control C",
        Key::control("c"),
    ),
    key("terminal-enter", "↵", "Return", Key::named("enter")),
    key(
        "terminal-backspace",
        "⌫",
        "Backspace",
        Key::named("backspace"),
    ),
    key("terminal-left", "←", "Left arrow", Key::named("left")),
    key("terminal-up", "↑", "Up arrow", Key::named("up")),
    key("terminal-down", "↓", "Down arrow", Key::named("down")),
    key("terminal-right", "→", "Right arrow", Key::named("right")),
    text("terminal-slash", "/", "Slash"),
    text("terminal-question", "?", "Question mark"),
    text("terminal-pipe", "|", "Vertical bar"),
    text("terminal-tilde", "~", "Tilde"),
    text("terminal-dash", "-", "Hyphen"),
    SoftKey {
        id: "terminal-paste",
        label: "paste",
        accessible: "Paste",
        action: Action::Paste,
    },
];

/// The extended key panel, grouped under short section labels.
pub(crate) const PANEL: &[(&str, &[SoftKey])] = &[
    (
        "CONTROL",
        &[
            key("terminal-key-ctrl-c", "^C", "Control C", Key::control("c")),
            key("terminal-key-ctrl-d", "^D", "Control D", Key::control("d")),
            key("terminal-key-ctrl-z", "^Z", "Control Z", Key::control("z")),
            key("terminal-key-ctrl-l", "^L", "Control L", Key::control("l")),
            key("terminal-key-ctrl-r", "^R", "Control R", Key::control("r")),
            key("terminal-key-ctrl-a", "^A", "Control A", Key::control("a")),
            key("terminal-key-ctrl-e", "^E", "Control E", Key::control("e")),
            key("terminal-key-ctrl-u", "^U", "Control U", Key::control("u")),
            key("terminal-key-ctrl-w", "^W", "Control W", Key::control("w")),
            key("terminal-key-ctrl-k", "^K", "Control K", Key::control("k")),
        ],
    ),
    (
        "MOVE",
        &[
            key("terminal-key-home", "home", "Home", Key::named("home")),
            key("terminal-key-end", "end", "End", Key::named("end")),
            key(
                "terminal-key-pageup",
                "pgUp",
                "Page up",
                Key::named("pageup"),
            ),
            key(
                "terminal-key-pagedown",
                "pgDn",
                "Page down",
                Key::named("pagedown"),
            ),
            key("terminal-key-delete", "del", "Delete", Key::named("delete")),
            key("terminal-key-insert", "ins", "Insert", Key::named("insert")),
            key("terminal-key-left", "←", "Left arrow", Key::named("left")),
            key("terminal-key-up", "↑", "Up arrow", Key::named("up")),
            key("terminal-key-down", "↓", "Down arrow", Key::named("down")),
            key(
                "terminal-key-right",
                "→",
                "Right arrow",
                Key::named("right"),
            ),
        ],
    ),
    (
        "SYMBOLS",
        &[
            text("terminal-key-brace-open", "{", "Left brace"),
            text("terminal-key-brace-close", "}", "Right brace"),
            text("terminal-key-bracket-open", "[", "Left bracket"),
            text("terminal-key-bracket-close", "]", "Right bracket"),
            text("terminal-key-paren-open", "(", "Left parenthesis"),
            text("terminal-key-paren-close", ")", "Right parenthesis"),
            text("terminal-key-less", "<", "Less than"),
            text("terminal-key-greater", ">", "Greater than"),
            text("terminal-key-equals", "=", "Equals"),
            text("terminal-key-colon", ":", "Colon"),
            text("terminal-key-semicolon", ";", "Semicolon"),
            text("terminal-key-bang", "!", "Exclamation mark"),
            text("terminal-key-star", "*", "Asterisk"),
            text("terminal-key-dollar", "$", "Dollar"),
            text("terminal-key-percent", "%", "Percent"),
            text("terminal-key-caret", "^", "Caret"),
            text("terminal-key-at", "@", "At sign"),
            text("terminal-key-amp", "&", "Ampersand"),
            text("terminal-key-hash", "#", "Number sign"),
            text("terminal-key-underscore", "_", "Underscore"),
            text("terminal-key-plus", "+", "Plus"),
            text("terminal-key-backslash", "\\", "Backslash"),
            text("terminal-key-backtick", "`", "Backtick"),
            text("terminal-key-quote", "'", "Apostrophe"),
            text("terminal-key-double-quote", "\"", "Quotation mark"),
        ],
    ),
    (
        "FUNCTION",
        &[
            key("terminal-key-f1", "F1", "F1", Key::named("f1")),
            key("terminal-key-f2", "F2", "F2", Key::named("f2")),
            key("terminal-key-f3", "F3", "F3", Key::named("f3")),
            key("terminal-key-f4", "F4", "F4", Key::named("f4")),
            key("terminal-key-f5", "F5", "F5", Key::named("f5")),
            key("terminal-key-f6", "F6", "F6", Key::named("f6")),
            key("terminal-key-f7", "F7", "F7", Key::named("f7")),
            key("terminal-key-f8", "F8", "F8", Key::named("f8")),
            key("terminal-key-f9", "F9", "F9", Key::named("f9")),
            key("terminal-key-f10", "F10", "F10", Key::named("f10")),
            key("terminal-key-f11", "F11", "F11", Key::named("f11")),
            key("terminal-key-f12", "F12", "F12", Key::named("f12")),
        ],
    ),
];

/// Every soft key, accessory row first.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn all() -> impl Iterator<Item = &'static SoftKey> {
    ACCESSORY
        .iter()
        .chain(PANEL.iter().flat_map(|(_, keys)| keys.iter()))
}

#[cfg(test)]
mod soft_key_tests {
    use super::*;

    #[test]
    fn soft_key_ids_are_unique() {
        let mut ids = std::collections::HashSet::new();
        for key in all() {
            assert!(ids.insert(key.id), "duplicate soft key {}", key.id);
            assert!(
                !key.label.is_empty() && !key.accessible.is_empty(),
                "{}",
                key.id
            );
        }
    }

    #[test]
    fn the_accessory_row_reaches_enter_and_the_basics_without_a_keyboard() {
        let actions: Vec<Action> = ACCESSORY.iter().map(|key| key.action).collect();
        for expected in [
            Action::Key(Key::named("enter")),
            Action::Key(Key::named("escape")),
            Action::Key(Key::named("tab")),
            Action::Key(Key::shifted("tab")),
            Action::Key(Key::named("backspace")),
            Action::Key(Key::control("c")),
            Action::Key(Key::named("up")),
            Action::Key(Key::named("down")),
            Action::Key(Key::named("left")),
            Action::Key(Key::named("right")),
            Action::Text("/"),
            Action::Text("?"),
            Action::Text("|"),
            Action::Text("~"),
            Action::Text("-"),
            Action::StickyControl,
            Action::StickyAlt,
            Action::Paste,
        ] {
            assert!(actions.contains(&expected), "{expected:?}");
        }
    }

    #[test]
    fn the_panel_keeps_every_extended_key() {
        let names: Vec<&str> = all()
            .filter_map(|key| match key.action {
                Action::Key(key) if !key.control && !key.shift => Some(key.name),
                _ => None,
            })
            .collect();
        for name in [
            "home", "end", "pageup", "pagedown", "insert", "delete", "f1", "f2", "f3", "f4", "f5",
            "f6", "f7", "f8", "f9", "f10", "f11", "f12",
        ] {
            assert!(names.contains(&name), "{name}");
        }
        for letter in ["c", "d", "z", "l", "r", "a", "e"] {
            assert!(
                all().any(|key| key.action == Action::Key(Key::control(letter))),
                "^{letter}"
            );
        }
    }
}
