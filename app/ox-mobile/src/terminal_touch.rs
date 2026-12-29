//! The phone terminal's decisions that need no screen: how text is entered,
//! which rows stay in view, and when a dropped connection is opened again.
use ox_host_web::terminal_protocol::{TerminalKey, TerminalSession, TerminalTarget};
use std::time::{Duration, Instant};

/// What runs in a terminal. The choice between typing keys and writing in the
/// compose line is remembered for each.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    Agent,
    Shell,
}

impl Kind {
    pub(crate) fn of(target: &TerminalTarget) -> Self {
        match target {
            TerminalTarget::NativeSession { .. } => Self::Agent,
            TerminalTarget::ProjectShell { .. } | TerminalTarget::HostShell => Self::Shell,
        }
    }

    pub(crate) fn choice(compose: bool) -> &'static str {
        if compose { "compose" } else { "direct" }
    }
}

/// Whether a saved choice opens the compose line. Without one, keys go straight
/// to the program: agent menus, slash commands and @-files answer each key.
pub(crate) fn composes(saved: &str) -> bool {
    saved.trim() == "compose"
}

/// The key a held Control or Alt applies to when the keyboard commits `text`.
///
/// `None` for a swiped or dictated phrase: it is typed as it is, and the
/// modifier stays held for the key it was meant for.
pub(crate) fn sticky_key(text: &str) -> Option<TerminalKey> {
    let name = match text {
        "\r" | "\n" | "\r\n" => "enter",
        "\t" => "tab",
        "\x08" | "\x7f" => "backspace",
        _ => {
            let mut characters = text.chars();
            let character = characters.next()?;
            if characters.next().is_some() || character.is_control() {
                return None;
            }
            return Some(TerminalKey {
                name: text.to_lowercase(),
                text: Some(text.into()),
                shift: character.is_uppercase(),
                ..Default::default()
            });
        }
    };
    Some(TerminalKey {
        name: name.into(),
        ..Default::default()
    })
}

/// Keys a hardware keyboard sends to the terminal while the compose line has
/// focus. Escape and Control-C always mean the program. The rest would edit a
/// draft, so they reach the program only while there is none.
#[cfg_attr(target_os = "ios", allow(dead_code))]
pub(crate) fn passes_compose_line(key: &str, control: bool, draft_empty: bool) -> bool {
    match key {
        "escape" => true,
        "c" if control => true,
        "up" | "down" | "left" | "right" | "tab" | "enter" | "backspace" | "pageup"
        | "pagedown" => draft_empty,
        _ => control && draft_empty,
    }
}

/// How far to move the grid up so that the rows in use fit in `available`.
///
/// The host never makes a grid shorter than its minimum, which can be taller
/// than the space above a keyboard. The end of the content then sits at the
/// bottom edge, but never so far up that the cursor's row leaves the top.
pub(crate) fn grid_shift(
    cursor_row: Option<usize>,
    last_text_row: Option<usize>,
    scrolled_back: bool,
    line: f32,
    available: f32,
) -> f32 {
    if scrolled_back || line <= 0. || available <= 0. {
        return 0.;
    }
    let Some(last) = cursor_row.max(last_text_row) else {
        return 0.;
    };
    let shift = ((last + 1) as f32 * line - available).max(0.);
    cursor_row.map_or(shift, |row| shift.min(row as f32 * line))
}

/// The height of a terminal inside a conversation, given the height above the
/// keyboard. While the user types, it takes all but the conversation's header.
pub(crate) fn inline_height(available: f32, typing: bool) -> f32 {
    const HEADER: f32 = 96.;
    if typing {
        (available - HEADER).clamp(180., 470.)
    } else {
        (available * 0.58).clamp(210., 470.)
    }
}

/// Where the selection's actions go: above the selection, below it when there
/// is no room above, and at the bottom edge when it fills the screen.
pub(crate) fn selection_bar_top(top: f32, bottom: f32, bar: f32, available: f32) -> f32 {
    const GAP: f32 = 8.;
    if top - bar - GAP >= 0. {
        top - bar - GAP
    } else {
        (bottom + GAP).min(available - bar).max(0.)
    }
}

/// Whether the screen is away from its live end.
///
/// A host says so with each viewport. An older one does not, so there this
/// phone counts what it scrolled. The count can be wrong both ways: a drag at
/// the top of the history moves nothing, and new output moves the live end.
#[derive(Default)]
pub(crate) struct Scrollback {
    host: Option<bool>,
    rows: u32,
    /// Asked an older host for the live end, which may still be further down.
    returning: bool,
}

impl Scrollback {
    /// Find and prompt jumps do not say how far they went.
    const JUMP: u32 = 2_000;

    /// Follow a scroll of `rows`; negative rows go back in history.
    pub(crate) fn scroll(&mut self, rows: i16) {
        self.rows = self.rows.saturating_add_signed(-i32::from(rows));
        self.returning = false;
    }

    pub(crate) fn jump(&mut self) {
        self.rows = self.rows.saturating_add(Self::JUMP);
        self.returning = false;
    }

    /// The user typed, which takes every host to its live end.
    pub(crate) fn reset(&mut self) {
        self.rows = 0;
        self.returning = false;
    }

    /// Live was pressed. An older host moved down by [`Self::rows`], which may
    /// fall short, so the button stays until the cursor shows.
    pub(crate) fn return_to_live(&mut self) {
        if self.host.is_some() {
            self.reset();
        } else {
            self.returning = true;
        }
    }

    /// Follow a new viewport.
    pub(crate) fn observe(&mut self, scrolled_back: Option<bool>, cursor: bool) {
        self.host = scrolled_back;
        if self.returning && cursor {
            self.reset();
        }
    }

    pub(crate) fn rows(&self) -> u32 {
        self.rows
    }

    /// Known to be reading history. A count alone is no proof: a program that
    /// hides its cursor looks the same, and its prompt must stay in view.
    pub(crate) fn reading_history(&self) -> bool {
        self.host == Some(true)
    }

    /// Without the host's word, a cursor on screen means the live end is in
    /// view, and a program that reads the mouse scrolls its own content.
    pub(crate) fn offers_live(&self, cursor: bool, mouse_tracking: bool) -> bool {
        self.host
            .unwrap_or(self.rows > 0 && !cursor && !mouse_tracking)
    }
}

/// When to open a dropped connection again without being asked.
///
/// One try per drop: a host that keeps closing the connection gets the
/// Reconnect button, not a loop.
#[derive(Default)]
pub(crate) struct Reattach {
    wanted: bool,
    tried: bool,
    connected: Option<Instant>,
}

impl Reattach {
    /// A connection that lasted this long earns the next drop its own try.
    const STABLE: Duration = Duration::from_secs(10);

    pub(crate) fn connected(&mut self, now: Instant) {
        self.wanted = false;
        self.connected = Some(now);
    }

    /// The connection closed without the program or the user ending it.
    pub(crate) fn dropped(&mut self, now: Instant) {
        self.wanted = true;
        if self
            .connected
            .take()
            .is_some_and(|since| now.duration_since(since) >= Self::STABLE)
        {
            self.tried = false;
        }
    }

    /// The user or the program ended it, so there is nothing to go back to.
    pub(crate) fn finished(&mut self) {
        *self = Self::default();
    }

    /// The app came to the front. The network may be back, so try again.
    pub(crate) fn activated(&mut self) {
        self.tried = false;
    }

    /// Take the try if there is one. Opening asks for Face ID or a PIN when
    /// the user protects terminals, and that must stay their own action.
    pub(crate) fn take(&mut self, active: bool, protected: bool) -> bool {
        let take = self.wanted && !self.tried && active && !protected;
        if take {
            self.tried = true;
        }
        take
    }
}

/// The button of a terminal that is no longer connected, and what it does for
/// a screen reader.
pub(crate) fn restart_label(exited: bool, resumable: bool) -> (&'static str, &'static str) {
    if exited {
        ("New terminal", "Start a new terminal")
    } else if resumable {
        ("Reconnect", "Reconnect to the host terminal")
    } else {
        ("Try again", "Try opening the terminal again")
    }
}

/// A running terminal in the list: what it is, then where it is.
pub(crate) fn session_label(session: &TerminalSession) -> (String, String) {
    let kind = match session.target {
        TerminalTarget::HostShell => "Host",
        TerminalTarget::ProjectShell { .. } => "Project",
        TerminalTarget::NativeSession { .. } => "Session",
    };
    let title = session
        .title
        .as_deref()
        .map(str::trim)
        .filter(|title| !title.is_empty())
        .map_or_else(|| format!("{kind} terminal"), str::to_owned);
    let directory = session.working_directory.as_ref().unwrap_or(&session.cwd);
    (
        title,
        format!("{kind} · {}", path_tail(&directory.display().to_string())),
    )
}

/// The end of a long path, which is the part that tells two apart.
pub(crate) fn path_tail(path: &str) -> String {
    const LONGEST: usize = 40;
    let length = path.chars().count();
    if length <= LONGEST {
        return path.to_owned();
    }
    let tail: String = path.chars().skip(length - LONGEST).collect();
    // Start at a whole directory name when there is one.
    let tail = tail.find('/').map_or(tail.as_str(), |at| &tail[at..]);
    format!("…{tail}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use ox_desk_core::{
        host_protocol::Scope,
        runtime::{Billing, Route, Runtime},
    };
    use std::path::PathBuf;

    #[test]
    fn keys_go_to_the_program_until_the_user_chooses_the_compose_line() {
        assert!(!composes(""));
        assert!(!composes("from a newer OX"));
        assert!(composes(Kind::choice(true)));
        assert!(!composes(Kind::choice(false)));
    }

    #[test]
    fn a_session_in_a_stock_client_is_an_agent() {
        assert_eq!(Kind::of(&TerminalTarget::HostShell), Kind::Shell);
        let session = TerminalTarget::NativeSession {
            scope: Scope {
                project: "/work/ox".into(),
                route: Route {
                    runtime: Runtime::Claude,
                    billing: Billing::Subscription,
                },
            },
            thread: "1".into(),
        };
        assert_eq!(Kind::of(&session), Kind::Agent);
    }

    #[test]
    fn a_held_modifier_waits_through_a_phrase_for_its_key() {
        assert!(sticky_key("hello world").is_none());
        assert!(sticky_key("").is_none());
        let key = sticky_key("C").unwrap();
        assert_eq!(
            (key.name.as_str(), key.text.as_deref(), key.shift),
            ("c", Some("C"), true)
        );
        assert_eq!(sticky_key("\n").unwrap().name, "enter");
        assert_eq!(sticky_key("\x7f").unwrap().name, "backspace");
        assert_eq!(sticky_key("å").unwrap().name, "å");
    }

    #[test]
    fn a_draft_keeps_its_editing_keys() {
        for draft_empty in [true, false] {
            assert!(passes_compose_line("escape", false, draft_empty));
            assert!(passes_compose_line("c", true, draft_empty));
            assert!(!passes_compose_line("c", false, draft_empty));
        }
        for key in ["up", "tab", "enter", "backspace"] {
            assert!(passes_compose_line(key, false, true), "{key}");
            assert!(!passes_compose_line(key, false, false), "{key}");
        }
        assert!(passes_compose_line("r", true, true));
        assert!(!passes_compose_line("a", true, false));
    }

    #[test]
    fn the_prompt_stays_in_view_when_the_grid_is_taller_than_its_space() {
        // Eight rows, the host's minimum, in room for four.
        let shift = |cursor, last| grid_shift(cursor, last, false, 20., 80.);
        assert_eq!(shift(Some(7), Some(7)), 80.);
        assert_eq!(shift(Some(5), Some(5)), 40.);
        // A short screen starts at the top as before.
        assert_eq!(shift(Some(2), Some(2)), 0.);
        assert_eq!(shift(None, None), 0.);
        // A status line under the prompt shows too, while there is room.
        assert_eq!(shift(Some(5), Some(7)), 80.);
        assert_eq!(shift(Some(1), Some(7)), 20.);
        // A program that hides the cursor keeps its last text in view.
        assert_eq!(shift(None, Some(6)), 60.);
        assert_eq!(grid_shift(Some(7), Some(7), true, 20., 80.), 0.);
        assert_eq!(grid_shift(Some(7), Some(7), false, 20., 200.), 0.);
    }

    #[test]
    fn a_terminal_in_a_conversation_grows_into_the_room_a_keyboard_leaves() {
        assert_eq!(inline_height(700., false), 406.);
        assert_eq!(inline_height(400., false), 232.);
        assert_eq!(inline_height(400., true), 304.);
        assert_eq!(inline_height(200., true), 180.);
    }

    #[test]
    fn selection_actions_stay_beside_the_selection_and_on_screen() {
        assert_eq!(selection_bar_top(100., 120., 44., 300.), 48.);
        assert_eq!(selection_bar_top(20., 40., 44., 300.), 48.);
        assert_eq!(selection_bar_top(0., 300., 44., 300.), 256.);
        assert_eq!(selection_bar_top(0., 30., 44., 30.), 0.);
    }

    #[test]
    fn an_older_host_offers_the_way_back_by_what_was_scrolled() {
        let mut scrollback = Scrollback::default();
        assert!(!scrollback.offers_live(false, false));
        scrollback.scroll(-12);
        assert_eq!(scrollback.rows(), 12);
        assert!(scrollback.offers_live(false, false));
        assert!(!scrollback.offers_live(true, false));
        assert!(!scrollback.offers_live(false, true));
        scrollback.scroll(20);
        assert_eq!(scrollback.rows(), 0);
        scrollback.jump();
        assert!(scrollback.offers_live(false, false));
        scrollback.reset();
        assert!(!scrollback.offers_live(false, false));
    }

    #[test]
    fn a_hidden_cursor_never_drops_the_prompt_behind_the_keyboard() {
        // Dragged at the top of a short history: nothing moved.
        let mut scrollback = Scrollback::default();
        scrollback.scroll(-40);
        scrollback.observe(None, false);
        let shift = |scrollback: &Scrollback| {
            grid_shift(None, Some(7), scrollback.reading_history(), 20., 80.)
        };
        assert_eq!(shift(&scrollback), 80.);
        // A newer host knows that it is still at the live end.
        scrollback.observe(Some(false), false);
        assert!(!scrollback.offers_live(false, false));
        assert_eq!(shift(&scrollback), 80.);
        // And that it is not, whatever this phone scrolled itself.
        scrollback.reset();
        scrollback.observe(Some(true), true);
        assert!(scrollback.offers_live(true, false));
        assert_eq!(shift(&scrollback), 0.);
    }

    #[test]
    fn live_stays_until_an_older_host_shows_the_prompt() {
        let mut scrollback = Scrollback::default();
        // A match further back than a jump is counted for.
        scrollback.jump();
        scrollback.return_to_live();
        scrollback.observe(None, false);
        assert!(scrollback.offers_live(false, false));
        assert_eq!(scrollback.rows(), Scrollback::JUMP, "it moves as far again");
        scrollback.return_to_live();
        scrollback.observe(None, true);
        assert!(
            !scrollback.offers_live(false, false),
            "a program may hide it"
        );

        // A viewport from before a scroll does not end that scroll.
        scrollback.scroll(-5);
        scrollback.observe(None, true);
        assert!(scrollback.offers_live(false, false));

        scrollback.observe(Some(true), false);
        scrollback.return_to_live();
        assert_eq!(scrollback.rows(), 0);
    }

    #[test]
    fn a_drop_is_retried_once_until_the_connection_holds() {
        let start = Instant::now();
        let mut reattach = Reattach::default();
        assert!(!reattach.take(true, false), "nothing dropped");

        reattach.connected(start);
        reattach.dropped(start + Duration::from_secs(1));
        assert!(!reattach.take(false, false), "in the background");
        assert!(!reattach.take(true, true), "device protection");
        assert!(reattach.take(true, false));
        assert!(!reattach.take(true, false), "already tried");

        // Opening it again failed quickly: no loop.
        reattach.connected(start + Duration::from_secs(2));
        reattach.dropped(start + Duration::from_secs(3));
        assert!(!reattach.take(true, false));

        // Coming back to the app is a new reason to try.
        reattach.activated();
        assert!(reattach.take(true, false));

        reattach.connected(start + Duration::from_secs(5));
        reattach.dropped(start + Duration::from_secs(60));
        assert!(reattach.take(true, false), "it held in between");

        reattach.dropped(start + Duration::from_secs(61));
        reattach.finished();
        reattach.activated();
        assert!(!reattach.take(true, false), "the user closed it");
    }

    #[test]
    fn the_restart_button_says_what_it_will_do() {
        assert_eq!(restart_label(true, false).0, "New terminal");
        assert_eq!(restart_label(false, true).0, "Reconnect");
        assert_eq!(restart_label(false, false).0, "Try again");
    }

    #[test]
    fn listed_terminals_are_named_by_title_kind_and_current_directory() {
        let mut session = TerminalSession {
            id: "1".into(),
            cwd: PathBuf::from("/work/ox"),
            target: TerminalTarget::ProjectShell { project: None },
            title: None,
            working_directory: None,
        };
        assert_eq!(
            session_label(&session),
            ("Project terminal".into(), "Project · /work/ox".into())
        );
        session.title = Some("cargo test".into());
        session.working_directory = Some("/work/ox/app".into());
        assert_eq!(
            session_label(&session),
            ("cargo test".into(), "Project · /work/ox/app".into())
        );
    }

    #[test]
    fn a_long_path_keeps_its_end() {
        assert_eq!(path_tail("/work/ox"), "/work/ox");
        let long = "/home/someone/projects/customers/ærlig/services/terminal";
        let tail = path_tail(long);
        assert_eq!(tail, "…/customers/ærlig/services/terminal");
        assert!(tail.chars().count() <= 41);
    }
}
