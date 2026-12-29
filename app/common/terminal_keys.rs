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
    /// Whether holding the key repeats it, as on a hardware keyboard.
    pub(crate) fn repeats(self) -> bool {
        matches!(
            self.name,
            "left" | "right" | "up" | "down" | "backspace" | "delete"
        )
    }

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

/// A key face drawn in pixels. The fonts the Android app loads have no
/// `⇤`, `↵` or `⌫`, and the arrows depend on the font a key cap falls back to,
/// so these keys look the same on every phone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Glyph {
    BackTab,
    Return,
    Backspace,
    Left,
    Up,
    Down,
    Right,
}

impl Glyph {
    /// Columns in each row of [`Glyph::pixels`]; the leftmost is the high bit.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) const WIDTH: usize = 11;

    /// 11x9 pixels, one row per entry.
    pub(crate) const fn pixels(self) -> [u16; 9] {
        match self {
            Self::BackTab => [
                0b00000000000, // ...........
                0b10001000000, // #...#......
                0b10010000000, // #..#.......
                0b10100000000, // #.#........
                0b11111111110, // ##########.
                0b10100000000, // #.#........
                0b10010000000, // #..#.......
                0b10001000000, // #...#......
                0b00000000000, // ...........
            ],
            Self::Return => [
                0b00000000000, // ...........
                0b00000000001, // ..........#
                0b00010000001, // ...#......#
                0b00110000001, // ..##......#
                0b01111111111, // .##########
                0b00110000000, // ..##.......
                0b00010000000, // ...#.......
                0b00000000000, // ...........
                0b00000000000, // ...........
            ],
            Self::Backspace => [
                0b00011111111, // ...########
                0b00100000001, // ..#.......#
                0b01001000101, // .#..#...#.#
                0b10000101001, // #....#.#..#
                0b10000010001, // #.....#...#
                0b10000101001, // #....#.#..#
                0b01001000101, // .#..#...#.#
                0b00100000001, // ..#.......#
                0b00011111111, // ...########
            ],
            Self::Left => [
                0b00000000000, // ...........
                0b00001000000, // ....#......
                0b00010000000, // ...#.......
                0b00100000000, // ..#........
                0b01111111110, // .#########.
                0b00100000000, // ..#........
                0b00010000000, // ...#.......
                0b00001000000, // ....#......
                0b00000000000, // ...........
            ],
            Self::Right => [
                0b00000000000, // ...........
                0b00000010000, // ......#....
                0b00000001000, // .......#...
                0b00000000100, // ........#..
                0b01111111110, // .#########.
                0b00000000100, // ........#..
                0b00000001000, // .......#...
                0b00000010000, // ......#....
                0b00000000000, // ...........
            ],
            Self::Up => [
                0b00000100000, // .....#.....
                0b00001110000, // ....###....
                0b00010101000, // ...#.#.#...
                0b00100100100, // ..#..#..#..
                0b00000100000, // .....#.....
                0b00000100000, // .....#.....
                0b00000100000, // .....#.....
                0b00000100000, // .....#.....
                0b00000100000, // .....#.....
            ],
            Self::Down => [
                0b00000100000, // .....#.....
                0b00000100000, // .....#.....
                0b00000100000, // .....#.....
                0b00000100000, // .....#.....
                0b00000100000, // .....#.....
                0b00100100100, // ..#..#..#..
                0b00010101000, // ...#.#.#...
                0b00001110000, // ....###....
                0b00000100000, // .....#.....
            ],
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct SoftKey {
    pub(crate) id: &'static str,
    /// Printable ASCII, which every font the phone loads can draw. A key
    /// with a [`Glyph`] shows the glyph instead.
    pub(crate) label: &'static str,
    pub(crate) glyph: Option<Glyph>,
    pub(crate) accessible: &'static str,
    pub(crate) action: Action,
}

const fn key(id: &'static str, label: &'static str, accessible: &'static str, key: Key) -> SoftKey {
    SoftKey {
        id,
        label,
        glyph: None,
        accessible,
        action: Action::Key(key),
    }
}

const fn drawn(id: &'static str, glyph: Glyph, accessible: &'static str, key: Key) -> SoftKey {
    SoftKey {
        id,
        label: accessible,
        glyph: Some(glyph),
        accessible,
        action: Action::Key(key),
    }
}

const fn text(id: &'static str, label: &'static str, accessible: &'static str) -> SoftKey {
    SoftKey {
        id,
        label,
        glyph: None,
        accessible,
        action: Action::Text(label),
    }
}

const fn modifier(
    id: &'static str,
    label: &'static str,
    accessible: &'static str,
    action: Action,
) -> SoftKey {
    SoftKey {
        id,
        label,
        glyph: None,
        accessible,
        action,
    }
}

/// One horizontally scrolling row, in reach of the thumb above the keyboard.
/// A narrow phone shows about five keys, so the ones an agent's menus need come
/// first. Return and Backspace are on the system keyboard as well and close it.
pub(crate) const ACCESSORY: &[SoftKey] = &[
    key("terminal-escape", "esc", "Escape", Key::named("escape")),
    drawn("terminal-up", Glyph::Up, "Up arrow", Key::named("up")),
    drawn(
        "terminal-down",
        Glyph::Down,
        "Down arrow",
        Key::named("down"),
    ),
    modifier("terminal-control", "ctrl", "Control", Action::StickyControl),
    key("terminal-tab", "tab", "Tab", Key::named("tab")),
    drawn(
        "terminal-left",
        Glyph::Left,
        "Left arrow",
        Key::named("left"),
    ),
    drawn(
        "terminal-right",
        Glyph::Right,
        "Right arrow",
        Key::named("right"),
    ),
    key(
        "terminal-interrupt",
        "^C",
        "Interrupt, Control C",
        Key::control("c"),
    ),
    text("terminal-slash", "/", "Slash"),
    drawn(
        "terminal-back-tab",
        Glyph::BackTab,
        "Shift Tab",
        Key::shifted("tab"),
    ),
    modifier("terminal-alt", "alt", "Alt", Action::StickyAlt),
    text("terminal-dash", "-", "Hyphen"),
    text("terminal-pipe", "|", "Vertical bar"),
    text("terminal-tilde", "~", "Tilde"),
    text("terminal-question", "?", "Question mark"),
    modifier("terminal-paste", "paste", "Paste", Action::Paste),
    drawn(
        "terminal-enter",
        Glyph::Return,
        "Return",
        Key::named("enter"),
    ),
    drawn(
        "terminal-backspace",
        Glyph::Backspace,
        "Backspace",
        Key::named("backspace"),
    ),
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
            drawn(
                "terminal-key-left",
                Glyph::Left,
                "Left arrow",
                Key::named("left"),
            ),
            drawn("terminal-key-up", Glyph::Up, "Up arrow", Key::named("up")),
            drawn(
                "terminal-key-down",
                Glyph::Down,
                "Down arrow",
                Key::named("down"),
            ),
            drawn(
                "terminal-key-right",
                Glyph::Right,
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

    /// Android loads Roboto, Noto Sans, Droid Sans and the terminal fonts; none
    /// has `⇤`, `↵` or `⌫`. A face that is not ASCII is drawn as a glyph.
    #[test]
    fn every_key_face_renders_without_a_symbol_font() {
        for key in all() {
            assert!(
                key.label.chars().all(|c| c.is_ascii_graphic() || c == ' '),
                "{} label {:?} needs a font the phone may lack",
                key.id,
                key.label
            );
        }
        for (id, glyph) in [
            ("terminal-back-tab", Glyph::BackTab),
            ("terminal-enter", Glyph::Return),
            ("terminal-backspace", Glyph::Backspace),
            ("terminal-left", Glyph::Left),
            ("terminal-up", Glyph::Up),
            ("terminal-down", Glyph::Down),
            ("terminal-right", Glyph::Right),
            ("terminal-key-left", Glyph::Left),
            ("terminal-key-up", Glyph::Up),
            ("terminal-key-down", Glyph::Down),
            ("terminal-key-right", Glyph::Right),
        ] {
            assert_eq!(
                all().find(|key| key.id == id).and_then(|key| key.glyph),
                Some(glyph),
                "{id}"
            );
        }
    }

    #[test]
    fn glyphs_fit_their_grid_and_differ() {
        let glyphs = [
            Glyph::BackTab,
            Glyph::Return,
            Glyph::Backspace,
            Glyph::Left,
            Glyph::Up,
            Glyph::Down,
            Glyph::Right,
        ];
        for glyph in glyphs {
            let pixels = glyph.pixels();
            assert!(
                pixels.iter().all(|row| *row < 1 << Glyph::WIDTH),
                "{glyph:?}"
            );
            for other in glyphs.iter().filter(|other| **other != glyph) {
                assert_ne!(pixels, other.pixels(), "{glyph:?} and {other:?}");
            }
        }
        // The arrows mirror each other, so they read as one set.
        let flip = |row: u16| row.reverse_bits() >> (16 - Glyph::WIDTH);
        assert_eq!(Glyph::Left.pixels().map(flip), Glyph::Right.pixels());
        let mut up = Glyph::Up.pixels();
        up.reverse();
        assert_eq!(up, Glyph::Down.pixels());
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
    fn a_narrow_phone_shows_the_menu_keys_first() {
        let first: Vec<&str> = ACCESSORY.iter().take(5).map(|key| key.id).collect();
        assert_eq!(
            first,
            [
                "terminal-escape",
                "terminal-up",
                "terminal-down",
                "terminal-control",
                "terminal-tab"
            ]
        );
    }

    #[test]
    fn only_moving_and_deleting_keys_repeat() {
        for key in all() {
            let Action::Key(name) = key.action else {
                continue;
            };
            let expected = ["arrow", "Backspace", "Delete"]
                .iter()
                .any(|part| key.accessible.contains(part));
            assert_eq!(name.repeats(), expected, "{}", key.id);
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
