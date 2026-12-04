//! What the agent is doing, as a pixel-art arcade scene: pure mapping from a
//! live transcript item to a scene, its plain-words label and its 20x11 sprite.
//!
//! Mirrors desktop's `ox-desktop/src/activity/scene.rs` so iOS and Android
//! share the exact 80s arcade animations without pulling desktop-only crates.

use ox_desk_core::{
    host_protocol::{SessionOutcome, SessionResult},
    pocket_arcade::{CartridgeGame, cartridge_for_thinking_variant},
    store::Store,
    transcript::{Row, item::Item},
};

/// Sprites are drawn on a 20 by 11 grid of two-pixel cells.
pub(crate) const GRID: (i32, i32) = (20, 11);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[allow(dead_code)]
pub(crate) enum Scene {
    Loading,
    Thinking,
    Typing,
    Reading,
    Building,
    Terminal,
    Testing,
    Web,
    Tool,
    Worker,
    Memory,
    Review,
    Shipping,
    Waiting,
    Done,
    GameOver,
    Stopped,
    Fire,
}

/// A semantic palette role resolved by the GPUI canvas painter.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Ink {
    Fg,
    Accent,
    OnAccent,
    Warning,
    Success,
    Error,
    Line,
    Panel,
}

impl Scene {
    #[cfg(test)]
    pub(crate) const ALL: [Self; 18] = [
        Self::Loading,
        Self::Thinking,
        Self::Typing,
        Self::Reading,
        Self::Building,
        Self::Terminal,
        Self::Testing,
        Self::Web,
        Self::Tool,
        Self::Worker,
        Self::Memory,
        Self::Review,
        Self::Shipping,
        Self::Waiting,
        Self::Done,
        Self::GameOver,
        Self::Stopped,
        Self::Fire,
    ];

    #[allow(dead_code)]
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Loading => "Loading…",
            Self::Thinking => "Thinking",
            Self::Typing => "Writing",
            Self::Reading => "Reading files",
            Self::Building => "Building",
            Self::Terminal => "Running a command",
            Self::Testing => "Running tests",
            Self::Web => "Searching the web",
            Self::Tool => "Using a tool",
            Self::Worker => "Delegating to a worker",
            Self::Memory => "Checking OX Memory",
            Self::Review => "Asking Antigravity",
            Self::Shipping => "Shipping to GitHub",
            Self::Waiting => "Waiting for you · INSERT COIN",
            Self::Done => "Done · HIGH SCORE",
            Self::GameOver => "GAME OVER · turn failed",
            Self::Stopped => "Stopped",
            Self::Fire => "YOLO",
        }
    }

    /// Milliseconds per frame. Waiting can last for hours, so it only blinks.
    #[allow(dead_code)]
    pub(crate) fn tick_ms(self) -> u64 {
        if self == Self::Waiting { 500 } else { 125 }
    }

    /// Frames a one-shot scene plays before leaving its slot. None loops.
    #[allow(dead_code)]
    pub(crate) fn one_shot(self) -> Option<u8> {
        match self {
            Self::Done => Some(16),
            Self::GameOver => Some(24),
            Self::Stopped => Some(12),
            _ => None,
        }
    }

    /// The most legible still frame shown when Reduce Motion is enabled.
    #[allow(dead_code)]
    pub(crate) fn key_frame(self) -> u8 {
        match self {
            Self::Building | Self::Testing | Self::Web | Self::Worker => 7,
            Self::Thinking | Self::Memory | Self::Review | Self::Shipping => 4,
            _ => 0,
        }
    }

    /// The scene for the newest item of a running turn.
    #[allow(dead_code)]
    pub(crate) fn for_item(item: Option<&Item>) -> Self {
        let live =
            |status: &str| matches!(status, "inProgress" | "in_progress" | "running" | "started");
        match item {
            Some(Item::AgentMessage { .. } | Item::Plan { .. }) => Self::Typing,
            Some(Item::AgentOperation { status, .. }) if live(status) => Self::Worker,
            Some(Item::CommandExecution {
                status, command, ..
            }) if live(status) => for_command(command),
            Some(Item::FileChange { status, .. }) if live(status) => Self::Building,
            Some(Item::McpToolCall { status, tool, .. } | Item::ToolCall { status, tool })
                if live(status) =>
            {
                for_tool(tool)
            }
            Some(Item::WebSearch { .. }) => Self::Web,
            _ => Self::Thinking,
        }
    }
}

/// Claude, Codex, and OX MCP tool names. Anything unknown is the generic tool scene.
pub(crate) fn for_tool(tool: &str) -> Scene {
    let lower = tool.to_ascii_lowercase();
    let bare = lower
        .rsplit("__")
        .next()
        .unwrap_or(&lower)
        .rsplit([':', '/'])
        .next()
        .unwrap_or(&lower);
    match bare {
        "read" | "glob" | "grep" | "ls" | "notebookread" | "read_file" | "list_dir" | "view" => {
            Scene::Reading
        }
        "edit" | "write" | "multiedit" | "notebookedit" | "apply_patch" | "file_change" => {
            Scene::Building
        }
        "bash" | "bashoutput" | "powershell" | "shell" | "exec_command" | "command_execution" => {
            Scene::Terminal
        }
        "websearch" | "webfetch" | "web_search" | "web_fetch" => Scene::Web,
        "task" | "agent" | "workflow" | "spawn_agent" | "start_ox_worker" | "list_ox_workers"
        | "steer_ox_worker" | "ox_worker_status" | "answer_ox_worker" | "cancel_ox_worker"
        | "list_ox_models" | "ask_ox_model" => Scene::Worker,
        "recall_ox_memory" | "save_ox_memory" | "forget_ox_memory" | "ox_memory" => Scene::Memory,
        "ask_ox_antigravity" | "ask_antigravity" | "consult_antigravity" | "antigravity_review" => {
            Scene::Review
        }
        _ => Scene::Tool,
    }
}

/// A shell command: a test run anywhere in it wins, then the first program decides.
pub(crate) fn for_command(command: &str) -> Scene {
    let words: Vec<&str> = command
        .split(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | ';' | '&' | '|' | '(' | ')'))
        .filter(|w| !w.is_empty())
        .map(|w| w.rsplit('/').next().unwrap_or(w))
        .collect();
    let runs_tests = words.iter().enumerate().any(|(i, word)| {
        let next = words.get(i + 1).copied().unwrap_or_default();
        let after = words.get(i + 2).copied().unwrap_or_default();
        match *word {
            "pytest" | "nextest" => true,
            "cargo" | "go" | "make" | "just" => next == "test" || next == "nextest",
            "npm" | "pnpm" | "yarn" | "bun" => next == "test" || (next == "run" && after == "test"),
            _ => false,
        }
    });
    if runs_tests {
        return Scene::Testing;
    }
    let ships_code = words.iter().enumerate().any(|(i, word)| {
        let next = words.get(i + 1).copied().unwrap_or_default();
        let after = words.get(i + 2).copied().unwrap_or_default();
        (*word == "git" && next == "push")
            || (*word == "gh" && next == "pr" && matches!(after, "create" | "merge"))
    });
    if ships_code {
        return Scene::Shipping;
    }
    if words.windows(2).any(|pair| pair == ["ox", "memory"]) {
        return Scene::Memory;
    }
    let mut rest = words.iter().copied();
    let program = loop {
        match rest.next() {
            Some("cd") => drop(rest.next()),
            Some("bash" | "zsh" | "sh" | "env" | "sudo") => {}
            Some(word) if word.starts_with('-') || word.contains('=') => {}
            other => break other.unwrap_or_default(),
        }
    };
    match program {
        "cat" | "rg" | "grep" | "ls" | "find" | "fd" | "head" | "tail" | "tree" | "wc" | "less"
        | "bat" => Scene::Reading,
        "apply_patch" => Scene::Building,
        "curl" | "wget" => Scene::Web,
        _ => Scene::Terminal,
    }
}

/// A stable FNV-1a seed for one turn of one thread so re-renders never reshuffle.
#[allow(dead_code)]
pub(crate) fn seed(thread: &str, turn: &str) -> u64 {
    thread
        .bytes()
        .chain([0])
        .chain(turn.bytes())
        .fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
            (hash ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3)
        })
}

pub(crate) const THINKING_VARIANTS: u64 = 6;
pub(crate) const BONUS_KINDS: u8 = 3;
const VARIANT_SECONDS: u64 = 12;

/// Rotates through the six thinking mini-scenes every 12 seconds.
#[allow(dead_code)]
pub(crate) fn thinking_variant(seed: u64, seconds: u64) -> u8 {
    ((seed % THINKING_VARIANTS + seconds / VARIANT_SECONDS) % THINKING_VARIANTS) as u8
}

/// Choose the playable Pocket Cabinet cartridge that matches the tapped sprite.
#[allow(dead_code)]
pub(crate) const fn cartridge_for_scene(scene: Scene, thinking_variant: u8) -> CartridgeGame {
    match scene {
        Scene::Thinking => cartridge_for_thinking_variant(thinking_variant),
        Scene::Shipping | Scene::Web | Scene::Review => CartridgeGame::Invaders,
        Scene::Building | Scene::Reading | Scene::Memory => CartridgeGame::Snake,
        _ => CartridgeGame::OxJump,
    }
}

/// The one-shot finale a turn earns when it leaves the active slot. `previous`
/// and `current` are the active turn ids of the same selected thread, so
/// switching conversations does not play a finale.
#[allow(dead_code)]
pub(crate) fn finale(
    previous: Option<&str>,
    current: Option<&str>,
    result: Option<&SessionResult>,
) -> Option<Scene> {
    let result =
        result.filter(|result| current.is_none() && previous == Some(result.turn.as_str()))?;
    Some(match result.outcome {
        SessionOutcome::Completed => Scene::Done,
        SessionOutcome::Failed => Scene::GameOver,
        SessionOutcome::Stopped => Scene::Stopped,
    })
}

/// The conversation's one-shot finale across renders.
///
/// A new finale always gets a fresh seed so the runner replays its one-shot
/// even when the previous finale used the same scene, and a thread switch
/// discards both the remembered turn and the finale.
#[derive(Default)]
pub(crate) struct FinaleState {
    last: Option<(String, String)>,
    playing: Option<(String, Scene)>,
    seed: u64,
}

impl FinaleState {
    /// Observe one render of `thread` and return the finale to show, with its
    /// seed. `motion` is the in-app Reduce Motion answer (`Palette::motion`):
    /// the transition is recorded but no finale animation starts without it.
    pub(crate) fn observe(
        &mut self,
        thread: &str,
        current: Option<&str>,
        result: Option<&SessionResult>,
        motion: bool,
    ) -> Option<(Scene, u64)> {
        if self.last.as_ref().is_some_and(|(id, _)| id != thread) {
            self.last = None;
            self.playing = None;
        }
        if self.playing.as_ref().is_some_and(|(id, _)| id != thread) {
            self.playing = None;
        }
        let previous = self
            .last
            .as_ref()
            .filter(|(id, _)| id == thread)
            .map(|(_, turn)| turn.as_str());
        if previous != current {
            let next = finale(previous, current, result);
            // The replica can render the idle timeline before it has the
            // result for this turn. Keep waiting for the matching result.
            if current.is_none() && motion && next.is_none() {
                return self.shown();
            }
            match next {
                Some(scene) if motion => {
                    self.seed = self.seed.wrapping_add(1);
                    if self.seed == 0 {
                        self.seed = 1;
                    }
                    self.playing = Some((thread.to_owned(), scene));
                }
                _ => self.playing = None,
            }
            self.last = current.map(|turn| (thread.to_owned(), turn.to_owned()));
        }
        self.shown()
    }

    /// The finale already playing, with the seed it started with.
    pub(crate) fn shown(&self) -> Option<(Scene, u64)> {
        self.playing.as_ref().map(|(_, scene)| (*scene, self.seed))
    }

    /// Drop the finale without forgetting the last turn seen on the thread.
    pub(crate) fn clear(&mut self) {
        self.playing = None;
    }
}

/// Older hosts may send only the transcript error or interruption flag.
#[allow(dead_code)]
pub(crate) fn turn_ended(last_result: Option<&SessionResult>, transcript_ended: bool) -> bool {
    match last_result {
        Some(result) => result.outcome != SessionOutcome::Completed,
        None => transcript_ended,
    }
}

/// The one-word state shown in the compressed conversation header.
#[allow(dead_code)]
pub(crate) fn status_label(has_ask: bool, active: bool, ended: bool) -> &'static str {
    if has_ask {
        "NEEDS YOU"
    } else if active {
        "LIVE"
    } else if ended {
        "ENDED"
    } else {
        "IDLE"
    }
}

/// Choose the live arcade scene and stable seed for an open conversation thread.
#[allow(dead_code)]
pub(crate) fn live_for_thread(store: &Store, id: &str) -> Option<(Scene, u64)> {
    if store
        .asks()
        .iter()
        .any(|ask| ask.thread.as_deref() == Some(id))
    {
        return Some((Scene::Waiting, 0));
    }
    let transcript = store.transcript(id)?;
    if transcript.is_loading() {
        return Some((Scene::Loading, 0));
    }
    let active = transcript.active_turn()?;
    let tail = transcript
        .len()
        .checked_sub(1)
        .and_then(|i| transcript.row(i));
    let key = match tail {
        Some(Row::Message(key)) => Some(key),
        Some(Row::Tools(group)) => group.back(),
        None => None,
    };
    let item = key
        .filter(|key| key.turn == active)
        .and_then(|key| transcript.entry(key));
    Some((
        Scene::for_item(item.map(|entry| &entry.item)),
        seed(id, active),
    ))
}

/// The front-facing mini ox: seven wide, from two above `y` to four below.
fn face(r: &mut impl FnMut(i32, i32, i32, i32, Ink), x: i32, y: i32) {
    r(x, y, 7, 4, Ink::Accent);
    for dx in [1, 5] {
        r(x + dx, y - 2, 1, 2, Ink::Fg);
        r(x + dx, y + 1, 1, 1, Ink::OnAccent);
        r(x + dx, y + 4, 1, 1, Ink::Accent);
    }
}

/// Emit the rectangles of one frame as (x, y, w, h, ink) in grid cells.
/// Loading and Fire are full-size ox sprites and are drawn by the painter itself.
#[allow(dead_code)]
pub(crate) fn draw(
    scene: Scene,
    variant: u8,
    frame: u8,
    r: &mut impl FnMut(i32, i32, i32, i32, Ink),
) {
    use Ink::*;
    let b = i32::from(frame % 8);
    match scene {
        Scene::Thinking => match variant % THINKING_VARIANTS as u8 {
            // A thought bubble counting its dots.
            0 => {
                r(3, 2, 13, 5, Accent);
                r(2, 3, 1, 3, Accent);
                r(16, 3, 1, 3, Accent);
                r(5, 7, 3, 1, Accent);
                r(4, 8, 1, 1, Accent);
                for i in 0..3 {
                    r(
                        5 + i * 4,
                        4,
                        2,
                        1,
                        if b / 2 % 3 == i { Fg } else { OnAccent },
                    );
                }
            }
            // A rally of Pong while the answer loads.
            1 => {
                const BALL: [(i32, i32); 8] = [
                    (3, 4),
                    (7, 6),
                    (11, 8),
                    (15, 6),
                    (16, 4),
                    (12, 2),
                    (8, 4),
                    (4, 6),
                ];
                let (x, y) = BALL[b as usize];
                let follow = (y - 1).clamp(0, 7);
                r(1, if x < 10 { follow } else { 3 }, 1, 4, Fg);
                r(18, if x >= 10 { follow } else { 3 }, 1, 4, Fg);
                for i in 0..5 {
                    r(10, 1 + i * 2, 1, 1, Line);
                }
                r(x, y, 1, 1, Warning);
            }
            // The light bulb: dim, then the idea lands.
            2 => {
                let lit = b >= 3;
                let glass = if lit { Warning } else { Line };
                r(8, 1, 5, 1, glass);
                r(7, 2, 7, 4, glass);
                r(8, 6, 5, 1, glass);
                r(9, 4, 3, 1, if lit { Fg } else { Panel });
                r(9, 7, 3, 2, Accent);
                r(10, 9, 1, 1, Accent);
                if lit {
                    let reach = b % 2;
                    r(4 - reach, 3, 2, 1, Warning);
                    r(15 + reach, 3, 2, 1, Warning);
                    r(5, 0, 1, 1, Warning);
                    r(15, 0, 1, 1, Warning);
                }
            }
            // The ox ponders: dots rise to a question mark.
            3 => {
                face(r, 2, 4);
                if b >= 1 {
                    r(10, 6, 1, 1, Fg);
                }
                if b >= 2 {
                    r(12, 4, 1, 1, Fg);
                }
                if b >= 3 {
                    let ink = if b % 2 == 0 { Warning } else { Fg };
                    r(14, 1, 3, 1, ink);
                    r(16, 2, 1, 2, ink);
                    r(15, 4, 1, 2, ink);
                    r(15, 7, 1, 1, ink);
                }
            }
            // Breakout: paddle bounces a ball into arcade bricks.
            4 => {
                const BALL: [(i32, i32); 8] = [
                    (5, 8),
                    (7, 6),
                    (9, 4),
                    (11, 3),
                    (13, 5),
                    (14, 7),
                    (11, 8),
                    (8, 7),
                ];
                let (bx, by) = BALL[b as usize];
                for col in 0..4 {
                    let hit = b >= 3 && col == 2;
                    if !hit {
                        r(
                            2 + col * 4,
                            1,
                            3,
                            1,
                            if col % 2 == 0 { Accent } else { Success },
                        );
                    }
                    r(3 + col * 4, 3, 2, 1, Line);
                }
                let paddle = (bx - 2).clamp(2, 14);
                r(paddle, 9, 4, 1, Fg);
                r(bx, by, 1, 1, Warning);
            }
            // Mini-Snake slithering toward a glowing arcade pellet.
            _ => {
                const PATH: [(i32, i32); 11] = [
                    (2, 7),
                    (4, 7),
                    (6, 7),
                    (8, 7),
                    (10, 7),
                    (10, 5),
                    (10, 3),
                    (12, 3),
                    (14, 3),
                    (16, 3),
                    (16, 5),
                ];
                r(1, 1, 18, 1, Line);
                r(1, 9, 18, 1, Line);
                let head = (b as usize + 3).min(PATH.len() - 1);
                for seg in 0..4 {
                    let (sx, sy) = PATH[head - seg];
                    let ink = if seg == 0 {
                        Fg
                    } else if seg % 2 == 1 {
                        Success
                    } else {
                        Accent
                    };
                    r(sx, sy, 2, 2, ink);
                }
                if b < 6 {
                    r(16, 5, 2, 2, Warning);
                }
            }
        },
        Scene::Typing | Scene::Tool => {
            r(2, 1, 15, 8, Accent);
            r(3, 2, 13, 6, Panel);
            r(4, 3, 1, 1, Fg);
            r(5, 4, 1, 1, Fg);
            r(4, 5, 1, 1, Fg);
            if scene == Scene::Typing {
                r(7, 5, 1 + b, 1, Accent);
            } else {
                r(7 + b / 2, 6, 3, 1, Warning);
            }
            r(6, 9, 7, 1, Line);
        }
        // The ox reads: highlighted line moves down both pages, then a page turns.
        Scene::Reading => {
            face(r, 1, 4);
            r(10, 3, 4, 6, Fg);
            r(15, 3, 4, 6, Fg);
            r(14, 4, 1, 6, Line);
            r(10, 9, 9, 1, Line);
            for i in 0..4 {
                let ink = if b / 2 == i { Accent } else { Line };
                r(11 + (i / 2) * 5, 4 + (i % 2) * 2, 2, 1, ink);
            }
            if b == 7 {
                r(14, 1, 1, 3, Fg);
                r(13, 2, 1, 1, Fg);
            }
        }
        // Bricks drop into a wall, one per frame.
        Scene::Building => {
            const SLOTS: [(i32, i32); 8] = [
                (2, 8),
                (7, 8),
                (12, 8),
                (4, 5),
                (9, 5),
                (14, 5),
                (2, 2),
                (7, 2),
            ];
            r(1, 10, 18, 1, Line);
            for (i, (x, y)) in SLOTS.iter().enumerate() {
                match (i as i32).cmp(&b) {
                    std::cmp::Ordering::Less => r(*x, *y, 4, 2, Accent),
                    std::cmp::Ordering::Equal => r(*x, *y - 1, 4, 2, Warning),
                    std::cmp::Ordering::Greater => {}
                }
            }
        }
        // A cabinet with a prompt, a blinking cursor and one key going down.
        Scene::Terminal => {
            r(2, 0, 15, 8, Accent);
            r(3, 1, 13, 6, Panel);
            r(4, 2, 1, 1, Fg);
            r(5, 3, 1, 1, Fg);
            r(4, 4, 1, 1, Fg);
            let typed = b.min(6);
            if typed > 0 {
                r(7, 3, typed, 1, Accent);
            }
            if b % 2 == 0 {
                r(7 + typed, 3, 1, 1, Warning);
            }
            r(3, 9, 14, 2, Line);
            r(4 + (b * 5) % 12, 9, 2, 1, Fg);
        }
        // A checkered flag waves while three result lamps turn green.
        Scene::Testing => {
            r(2, 0, 1, 11, Fg);
            for col in 0..5 {
                for row in 0..3 {
                    let ink = if (col + row) % 2 == 0 { Fg } else { Line };
                    r(3 + col * 2, 1 + row * 2 + (col + b / 2) % 2, 2, 2, ink);
                }
            }
            for i in 0..3 {
                r(15, 1 + i * 3, 3, 2, if b / 2 > i { Success } else { Line });
            }
        }
        // A turning globe sends out waves.
        Scene::Web => {
            for (i, half) in [2, 3, 4, 4, 4, 4, 4, 3, 2].iter().enumerate() {
                r(8 - half, 1 + i as i32, half * 2 + 1, 1, Accent);
            }
            r(4, 5, 9, 1, OnAccent);
            r(5 + b * 7 / 8, 2, 1, 7, OnAccent);
            for i in 0..3 {
                if b / 2 > i || b == 7 {
                    r(14 + i * 2, 4 - i, 1, 3 + i * 2, Warning);
                }
            }
        }
        // The ox sends out mini oxen, one more every other frame.
        Scene::Worker => {
            face(r, 1, 3);
            if b % 2 == 1 {
                r(8, 4, 1, 1, Warning);
            }
            for k in 0..3 {
                if b / 2 >= k {
                    let x = 9 + k * 4;
                    let y = 7 + (b + k) % 2;
                    r(x, y, 3, 2, Accent);
                    r(x, y - 1, 1, 1, Fg);
                    r(x + 2, y - 1, 1, 1, Fg);
                }
            }
        }
        // A retro cassette tape spins both reels while recalling memory.
        Scene::Memory => {
            r(2, 1, 16, 9, Accent);
            r(3, 2, 14, 5, Panel);
            r(5, 8, 10, 2, Panel);
            r(6, 9, 2, 1, Line);
            r(12, 9, 2, 1, Line);
            for cx in [6, 13] {
                r(cx - 1, 3, 3, 3, Line);
                r(cx, 4, 1, 1, Panel);
                let (sx, sy) = match b % 4 {
                    0 => (cx, 3),
                    1 => (cx + 1, 4),
                    2 => (cx, 5),
                    _ => (cx - 1, 4),
                };
                r(sx, sy, 1, 1, Warning);
            }
            r(9, 4, 2, 1, Fg);
        }
        // A hovering prism scans a blueprint sheet during an Antigravity review.
        Scene::Review => {
            let hover = i32::from(matches!(b, 2 | 3 | 6 | 7));
            r(9, hover, 2, 1, Fg);
            r(8, 1 + hover, 4, 1, Accent);
            r(7, 2 + hover, 6, 1, Accent);
            r(9, 2 + hover, 2, 1, Warning);
            r(8, 3 + hover, 4, 1, Accent);
            r(9, 4 + hover, 2, 1, Fg);
            r(4, 7, 12, 4, Panel);
            r(4, 7, 12, 1, Line);
            r(4, 10, 12, 1, Line);
            r(6 + (b % 4) * 2, 8, 2, 1, Warning);
            r(6, 9, 8, 1, Accent);
        }
        // An 8-bit pixel rocket lifts off with flickering exhaust sparks.
        Scene::Shipping => {
            let top = if b < 4 { 3 - b } else { 0 };
            r(9, top, 2, 1, Fg);
            r(8, top + 1, 4, 4, Fg);
            r(9, top + 2, 2, 1, Accent);
            r(7, top + 3, 1, 2, Accent);
            r(12, top + 3, 1, 2, Accent);
            if top + 5 < GRID.1 {
                let flame_h = (GRID.1 - (top + 5)).min(2 + b % 2);
                r(
                    9,
                    top + 5,
                    2,
                    flame_h,
                    if b % 2 == 0 { Warning } else { Error },
                );
            }
            r(2, (b + 1) % 9, 1, 1, Line);
            r(16, (b + 5) % 9, 1, 1, if b % 2 == 0 { Fg } else { Line });
            r(4, (b + 6) % 9, 1, 1, Warning);
        }
        // PLAYER 1 blinks while a coin hangs over the slot.
        Scene::Waiting => {
            if b % 2 == 0 {
                r(2, 2, 1, 5, Fg);
                r(1, 3, 1, 1, Fg);
                r(1, 7, 3, 1, Fg);
                r(5, 2, 1, 6, Fg);
                r(6, 2, 2, 1, Fg);
                r(8, 3, 1, 2, Fg);
                r(6, 5, 2, 1, Fg);
            }
            let drop = b % 4;
            r(13, drop, 3, 1, Warning);
            r(12, drop + 1, 5, 2, Warning);
            r(13, drop + 3, 3, 1, Warning);
            r(14, drop + 1, 1, 2, OnAccent);
            r(11, 7, 8, 4, Accent);
            r(13, 8, 4, 1, Panel);
        }
        // A trophy with a travelling shine and four twinkling stars.
        Scene::Done => {
            r(5, 2, 10, 1, Warning);
            r(5, 3, 1, 2, Warning);
            r(14, 3, 1, 2, Warning);
            r(7, 3, 6, 3, Warning);
            r(8, 6, 4, 1, Warning);
            r(9, 7, 2, 2, Warning);
            r(7, 9, 6, 1, Fg);
            r(8 + b % 4, 3, 1, 2, Fg);
            for (i, (x, y)) in [(2, 2), (17, 1), (16, 7), (3, 7)].iter().enumerate() {
                r(*x, *y, 1, 1, Fg);
                if (b + i as i32 * 2) % 4 < 2 {
                    r(*x - 1, *y, 3, 1, Fg);
                    r(*x, *y - 1, 1, 3, Fg);
                }
            }
        }
        // The ox is out: crossed eyes, flashing red.
        Scene::GameOver => {
            let body = if b % 4 < 2 { Error } else { Line };
            r(5, 3, 10, 6, body);
            r(6, 1, 1, 2, Fg);
            r(13, 1, 1, 2, Fg);
            for x in [6, 11] {
                for (dx, dy) in [(0, 0), (2, 0), (1, 1), (0, 2), (2, 2)] {
                    r(x + dx, 4 + dy, 1, 1, Panel);
                }
            }
            r(8, 7, 4, 1, Panel);
            r(4, 10, 12, 1, Line);
        }
        // A still stop square: neutral, no trophy and no alarm.
        Scene::Stopped => {
            r(7, 3, 6, 6, Line);
            r(8, 4, 4, 4, Panel);
            r(9, 5, 2, 2, Fg);
        }
        Scene::Loading | Scene::Fire => {}
    }
}

/// Tap easter eggs cycled when tapping the live arcade sprite.
#[allow(dead_code)]
pub(crate) fn draw_bonus(kind: u8, frame: u8, r: &mut impl FnMut(i32, i32, i32, i32, Ink)) {
    use Ink::*;
    let b = i32::from(frame % 8);
    match kind % BONUS_KINDS {
        // 0: Classic hovering arcade saucer dropping a laser shot.
        0 => {
            let lift = i32::from((2..6).contains(&(frame % 8)));
            r(8, 1 + lift, 4, 1, Fg);
            r(6, 2 + lift, 8, 2, Accent);
            r(3, 4 + lift, 14, 2, Fg);
            r(5, 6 + lift, 10, 1, Accent);
            for i in 0..3 {
                r(
                    6 + i * 3,
                    5 + lift,
                    1,
                    1,
                    if (b / 2) % 3 == i { Warning } else { Line },
                );
            }
            r(7 + b % 6, 8, 1, 2, Warning);
        }
        // 1: Hungry mini Pac-Ox chomping glowing pellets across the cabinet.
        1 => {
            let ox_x = 1 + b * 2;
            let body_w = (GRID.0 - ox_x).min(5);
            if body_w >= 3 {
                r(ox_x, 4, body_w, 4, Accent);
                r(ox_x, 3, 1, 1, Fg);
                r(ox_x + 2, 3, 1, 1, Fg);
                if b % 2 == 0 && ox_x + 4 < GRID.0 {
                    r(ox_x + 3, 5, 2, 2, Panel);
                }
                r(ox_x + 1, 5, 1, 1, OnAccent);
            }
            for dot_x in [5, 9, 13, 17] {
                if dot_x > ox_x + 3 {
                    r(dot_x, 5, 2, 2, Warning);
                }
            }
            r(0, 9, GRID.0, 1, Line);
        }
        // 2: Rising 1UP badge with 8-bit fireworks sparks.
        _ => {
            let y = (5 - b / 2).max(2);
            r(3, y, 1, 5, Success);
            r(2, y + 1, 1, 1, Success);
            r(6, y, 1, 5, Success);
            r(9, y, 1, 5, Success);
            r(7, y + 4, 2, 1, Success);
            r(12, y, 1, 5, Success);
            r(13, y, 2, 1, Success);
            r(15, y + 1, 1, 1, Success);
            r(13, y + 2, 2, 1, Success);
            let spark = if b % 2 == 0 { Warning } else { Accent };
            r(1, (y + 3).min(9), 1, 1, spark);
            r(17, y.saturating_sub(1), 1, 1, spark);
            r(18, (y + 2).min(9), 1, 1, Fg);
            r(10, y.saturating_sub(2), 1, 1, Warning);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn result(turn: &str, outcome: SessionOutcome) -> SessionResult {
        SessionResult {
            turn: turn.to_owned(),
            completed_at: 1,
            outcome,
        }
    }

    #[test]
    fn a_repeat_finale_starts_a_fresh_one_shot() {
        let mut state = FinaleState::default();
        assert_eq!(state.observe("A", Some("t1"), None, true), None);
        let (scene, first_seed) = state
            .observe(
                "A",
                None,
                Some(&result("t1", SessionOutcome::Completed)),
                true,
            )
            .expect("a finished turn plays Done");
        assert_eq!(scene, Scene::Done);
        // A new turn, then another Done: the same scene must still restart.
        assert_eq!(state.observe("A", Some("t2"), None, true), None);
        let (scene, second_seed) = state
            .observe(
                "A",
                None,
                Some(&result("t2", SessionOutcome::Completed)),
                true,
            )
            .expect("the second finished turn plays Done too");
        assert_eq!(scene, Scene::Done);
        assert_ne!(first_seed, second_seed, "a repeat finale needs a new seed");
    }

    #[test]
    fn a_recovered_turn_waits_for_its_own_result() {
        let mut state = FinaleState::default();
        let failed = result("first", SessionOutcome::Failed);
        let recovered = result("second", SessionOutcome::Completed);
        assert_eq!(state.observe("A", Some("first"), None, true), None);
        assert_eq!(
            state
                .observe("A", None, Some(&failed), true)
                .map(|(scene, _)| scene),
            Some(Scene::GameOver)
        );
        assert_eq!(
            state.observe("A", Some("second"), Some(&failed), true),
            None
        );
        assert_eq!(state.observe("A", None, Some(&failed), true), None);
        assert_eq!(
            state
                .observe("A", None, Some(&recovered), true)
                .map(|(scene, _)| scene),
            Some(Scene::Done)
        );
    }

    #[test]
    fn switching_threads_clears_the_finale_and_never_replays_it() {
        let mut state = FinaleState::default();
        let completed = result("t1", SessionOutcome::Completed);
        assert_eq!(state.observe("A", Some("t1"), None, true), None);
        assert_eq!(
            state
                .observe("A", None, Some(&completed), true)
                .map(|(s, _)| s),
            Some(Scene::Done)
        );
        // Switching to B, whose turn already finished, shows nothing for A.
        assert_eq!(state.observe("B", None, Some(&completed), true), None);
        assert_eq!(state.shown(), None);
        // And switching back to A does not resurrect A's old finale.
        assert_eq!(state.observe("A", None, Some(&completed), true), None);
    }

    #[test]
    fn reduce_motion_records_the_transition_without_playing_it() {
        let mut state = FinaleState::default();
        let stopped = result("t1", SessionOutcome::Stopped);
        assert_eq!(state.observe("A", Some("t1"), None, false), None);
        assert_eq!(state.observe("A", None, Some(&stopped), false), None);
        assert_eq!(state.shown(), None);
        // Motion coming back does not replay an old transition.
        assert_eq!(state.observe("A", None, Some(&stopped), true), None);
    }

    #[test]
    fn clear_drops_only_the_playing_finale() {
        let mut state = FinaleState::default();
        state.observe("A", Some("t1"), None, true);
        let completed = result("t1", SessionOutcome::Completed);
        assert!(state.observe("A", None, Some(&completed), true).is_some());
        state.clear();
        assert_eq!(state.shown(), None);
    }

    #[test]
    fn every_frame_stays_inside_the_pixel_grid() {
        for scene in Scene::ALL {
            for variant in 0..THINKING_VARIANTS as u8 {
                for frame in 0..8 {
                    let mut count = 0;
                    draw(scene, variant, frame, &mut |x, y, w, h, _| {
                        count += 1;
                        assert!(
                            x >= 0
                                && y >= 0
                                && w > 0
                                && h > 0
                                && x + w <= GRID.0
                                && y + h <= GRID.1,
                            "{scene:?} variant {variant} frame {frame}: {x},{y} {w}x{h}"
                        );
                    });
                    let own_painter = matches!(scene, Scene::Loading | Scene::Fire);
                    assert_eq!(count == 0, own_painter, "{scene:?}");
                    assert!(count <= 40, "{scene:?} draws {count} rects");
                }
            }
            assert!(scene.key_frame() < 8);
            assert!(!scene.label().is_empty());
        }
    }

    #[test]
    fn command_and_tool_scenes_match_desktop_rules() {
        assert_eq!(for_tool("Read"), Scene::Reading);
        assert_eq!(for_tool("apply_patch"), Scene::Building);
        assert_eq!(for_tool("web_search"), Scene::Web);
        assert_eq!(for_tool("spawn_agent"), Scene::Worker);
        assert_eq!(for_tool("start_ox_worker"), Scene::Worker);
        assert_eq!(for_tool("mcp__ox_workers__steer_ox_worker"), Scene::Worker);
        assert_eq!(for_tool("recall_ox_memory"), Scene::Memory);
        assert_eq!(for_tool("mcp__ox_workers__save_ox_memory"), Scene::Memory);
        assert_eq!(for_tool("ask_ox_antigravity"), Scene::Review);
        assert_eq!(for_command("cargo test -p ox-mobile"), Scene::Testing);
        assert_eq!(for_command("bash -lc 'rg -n foo src'"), Scene::Reading);
        assert_eq!(for_command("git push origin main"), Scene::Shipping);
        assert_eq!(for_command("gh pr create --fill"), Scene::Shipping);
        assert_eq!(for_command("ox memory brief"), Scene::Memory);
        assert_eq!(for_command("git status"), Scene::Terminal);
    }

    #[test]
    fn every_bonus_cameo_stays_inside_the_pixel_grid() {
        for kind in 0..BONUS_KINDS {
            for frame in 0..8 {
                let mut count = 0;
                draw_bonus(kind, frame, &mut |x, y, w, h, _| {
                    count += 1;
                    assert!(
                        x >= 0 && y >= 0 && w > 0 && h > 0 && x + w <= GRID.0 && y + h <= GRID.1,
                        "bonus {kind} frame {frame}: {x},{y} {w}x{h}"
                    );
                });
                assert!(count > 0 && count <= 40, "bonus {kind} draws {count} rects");
            }
        }
    }

    #[test]
    fn thinking_rotates_deterministically_every_twelve_seconds() {
        let s = seed("thread-a", "turn-1");
        assert_eq!(s, seed("thread-a", "turn-1"));
        assert_ne!(s, seed("thread-a", "turn-2"));
        assert_eq!(thinking_variant(s, 0), thinking_variant(s, 11));
        assert_ne!(thinking_variant(s, 11), thinking_variant(s, 12));
    }

    #[test]
    fn a_finished_turn_plays_one_finale_scene() {
        for (outcome, scene) in [
            (SessionOutcome::Completed, Scene::Done),
            (SessionOutcome::Failed, Scene::GameOver),
            (SessionOutcome::Stopped, Scene::Stopped),
        ] {
            assert_eq!(
                finale(Some("turn-1"), None, Some(&result("turn-1", outcome))),
                Some(scene)
            );
        }
        // Still running, just started, or another conversation: no finale.
        let completed = result("turn-1", SessionOutcome::Completed);
        assert_eq!(
            finale(Some("turn-1"), Some("turn-1"), Some(&completed)),
            None
        );
        assert_eq!(finale(None, None, Some(&completed)), None);
        assert_eq!(
            finale(Some("turn-1"), Some("turn-2"), Some(&completed)),
            None
        );
        assert_eq!(Scene::Done.label(), "Done · HIGH SCORE");
        assert_eq!(Scene::GameOver.label(), "GAME OVER · turn failed");
        assert!(Scene::Done.one_shot().is_some());
        assert!(Scene::GameOver.one_shot().is_some());
        assert!(Scene::Stopped.one_shot().is_some());
    }

    #[test]
    fn conversation_status_prefers_the_waiting_approval() {
        assert_eq!(status_label(true, true, false), "NEEDS YOU");
        assert_eq!(status_label(false, true, false), "LIVE");
        assert_eq!(status_label(false, false, true), "ENDED");
        assert_eq!(status_label(false, false, false), "IDLE");
    }

    #[test]
    fn header_recovers_after_a_successful_turn_with_a_retained_error() {
        let failed = result("first", SessionOutcome::Failed);
        let recovered = result("second", SessionOutcome::Completed);
        assert!(turn_ended(Some(&failed), true));
        assert_eq!(
            status_label(false, false, turn_ended(Some(&recovered), true)),
            "IDLE"
        );
        assert!(turn_ended(
            Some(&result("third", SessionOutcome::Stopped)),
            false
        ));
        assert!(turn_ended(None, true));
        assert!(!turn_ended(None, false));
    }
}
