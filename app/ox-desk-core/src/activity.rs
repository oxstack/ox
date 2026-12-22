//! What the agent is doing, as a living pixel scene. Desktop and Mobile share this module and
//! only paint the rectangles it emits, so both platforms show the same animation.
//!
//! A [`Scene`] is what the agent is doing (thinking, reading, running tests…). Each scene has
//! several [`Act`]s, small pixel shows that fit it. A [`Stage`] plays one act at a time on a
//! 20 by 11 grid, ticking at the scene's low frame rate. Games such as Snake, Invaders,
//! Breakout and Pong are deterministic simulations from a seed that keep playing for as long
//! as the scene lasts, so they never jump back to a start. A change of act or scene is a short
//! sweep across the screen, and a game resets only through a game event (game over, new wave).
//!
//! Everything here is plain data with no heap: a `Stage` is `Copy`, stepping and drawing it
//! allocate nothing.

mod acts;
mod sims;

use crate::{
    pocket_arcade::CartridgeGame,
    transcript::{Row, Transcript, item::Item},
};
use sims::Sim;

/// Sprites are drawn on a 20 by 11 grid of cells; the painter picks the cell size.
pub const GRID: (i32, i32) = (20, 11);

/// What the agent is doing, as far as the activity slot is concerned.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Scene {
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
    /// Done, and the last test run passed.
    Cleared,
    /// Done, and the work was pushed.
    Shipped,
    /// Done, and the workers sent out came back.
    Reunited,
    GameOver,
    Stopped,
    Fire,
}

/// A palette role. The painter resolves it against the active theme.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Ink {
    Fg,
    Accent,
    OnAccent,
    Warning,
    Success,
    Error,
    Line,
    Panel,
}

/// The receiver of one frame's rectangles as (x, y, w, h, ink) in grid cells.
type Pen<'a> = dyn FnMut(i32, i32, i32, i32, Ink) + 'a;

impl Scene {
    pub const ALL: [Self; 21] = [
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
        Self::Cleared,
        Self::Shipped,
        Self::Reunited,
        Self::GameOver,
        Self::Stopped,
        Self::Fire,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Loading => "Loading history…",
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
            Self::Cleared => "STAGE CLEAR · tests passed",
            Self::Shipped => "Done · lift-off",
            Self::Reunited => "Done · the herd is back",
            Self::GameOver => "GAME OVER · turn failed",
            Self::Stopped => "Stopped",
            Self::Fire => "YOLO",
        }
    }

    /// Milliseconds per frame: 8 fps. Waiting can last for hours, so it only blinks at 2 fps.
    pub fn tick_ms(self) -> u64 {
        if self == Self::Waiting { 500 } else { 125 }
    }

    /// Frames a one-shot scene plays before it leaves the slot. None loops.
    pub fn one_shot(self) -> Option<u8> {
        match self {
            Self::Done | Self::Cleared | Self::Shipped | Self::Reunited => Some(16),
            Self::GameOver => Some(24),
            Self::Stopped => Some(12),
            _ => None,
        }
    }

    /// A finale for a turn that completed.
    pub fn is_success(self) -> bool {
        matches!(
            self,
            Self::Done | Self::Cleared | Self::Shipped | Self::Reunited
        )
    }

    /// Loading and Fire are full-size ox sprites that each painter draws itself.
    pub fn painted_by_stage(self) -> bool {
        !matches!(self, Self::Loading | Self::Fire)
    }

    /// The acts that fit this scene. A stage starts on one picked by the turn's seed and moves
    /// on to the next after a while, so a long stretch of one activity does not repeat.
    pub fn acts(self) -> &'static [Act] {
        use Act::*;
        match self {
            Self::Thinking => &[Bubble, Snake, Pong, Bulb, Invaders, Ponder, Breakout],
            Self::Typing => &[Notepad, Quill],
            Self::Reading => &[Book, Scroll, Magnifier],
            Self::Building => &[Tower, Coder, Blueprint],
            Self::Terminal => &[Prompt, Progress],
            Self::Testing => &[Race, Checklist, Flag],
            Self::Web => &[Globe, Dish],
            Self::Tool => &[Screen, Gears],
            Self::Worker => &[Herd, Crew],
            Self::Memory => &[Cassette],
            Self::Review => &[Prism],
            Self::Shipping => &[Rocket],
            Self::Waiting => &[Coin, RaisedHand],
            Self::Done => &[Trophy, Fireworks, Chomp, Saucer],
            Self::Cleared => &[Checkered],
            Self::Shipped => &[Liftoff],
            Self::Reunited => &[Homecoming],
            Self::GameOver => &[KnockedOut, ShipDown],
            Self::Stopped => &[StopSign],
            Self::Loading | Self::Fire => &[Own],
        }
    }

    /// The scene for the newest item of the running turn.
    pub fn for_item(item: Option<&Item>) -> Self {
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

/// The finale of `turn`, which completed: what it finished, as far as the transcript proves it.
/// Read once when the turn ends.
pub fn finale_for(transcript: &Transcript, turn: &str) -> Scene {
    let rows = (0..transcript.len())
        .rev()
        .filter_map(|ix| transcript.row(ix))
        .skip_while(|row| row.turn() != Some(turn))
        .take_while(|row| row.turn() == Some(turn));
    let newest_first = rows.flat_map(|row| {
        let (message, tools) = match row {
            Row::Message(key) => (Some(key), None),
            Row::Tools(keys) => (None, Some(keys.iter().rev())),
        };
        message.into_iter().chain(tools.into_iter().flatten())
    });
    finished(newest_first.filter_map(|key| Some(&transcript.entry(key)?.item)))
}

/// What a turn's items, newest first, show it finished. The newest test run speaks for the
/// tests: a failure that was fixed does not count, and a pass that later broke does not either.
fn finished<'a>(items: impl Iterator<Item = &'a Item>) -> Scene {
    let (mut tests, mut pushed, mut workers) = (None, false, false);
    for item in items {
        match item {
            Item::CommandExecution {
                status,
                command,
                exit_code,
                ..
            } => {
                let passed = status == "completed"
                    && matches!(exit_code, None | Some(0))
                    && exit_speaks_for_all(command);
                match for_command(command) {
                    Scene::Testing => {
                        tests.get_or_insert(passed);
                    }
                    Scene::Shipping => pushed |= passed,
                    _ => {}
                }
            }
            // Codex reports a spawn as completed while the agent has only started.
            Item::AgentOperation { status, tool, .. } => {
                workers |= status == "completed" && tool != "spawnAgent";
            }
            _ => {}
        }
    }
    if pushed {
        Scene::Shipped
    } else if tests == Some(true) {
        Scene::Cleared
    } else if workers {
        Scene::Reunited
    } else {
        Scene::Done
    }
}

/// Whether success of the whole command means every part of it succeeded. `cargo test | tail`
/// and `cargo test; date` exit with zero when the tests fail.
fn exit_speaks_for_all(command: &str) -> bool {
    !command.trim_end().ends_with('&')
        && !command.replace("&&", "").replace(">&", "").contains('&')
        && !command.trim().contains(['|', ';', '\n'])
}

/// Claude, Codex, and OX MCP tool names. Anything unknown is the generic tool scene.
pub fn for_tool(tool: &str) -> Scene {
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
pub fn for_command(command: &str) -> Scene {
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
    // Codex wraps commands as `bash -lc "…"`: skip the shell and its flags.
    // A leading `cd dir`, flags and `KEY=value` words are not the program either.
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

/// A stable seed for one turn of one thread (FNV-1a), so a re-render never reshuffles.
pub fn seed(thread: &str, turn: &str) -> u64 {
    thread
        .bytes()
        .chain([0])
        .chain(turn.bytes())
        .fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
            (hash ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3)
        })
}

/// One small pixel show. Games are simulations; the rest are drawn from the tick alone.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Act {
    /// A thought bubble counting its dots.
    Bubble,
    /// Snake steering toward food, growing, and shedding its tail at a high score.
    Snake,
    /// Two paddles rallying, with the odd miss and a new serve.
    Pong,
    /// A light bulb: dim, then the idea lands.
    Bulb,
    /// Invaders march and step down, the ship shoots them, a new wave enters.
    Invaders,
    /// The ox ponders: dots rise to a question mark.
    Ponder,
    /// A paddle knocks bricks out of a wall that is rebuilt when it is cleared.
    Breakout,
    /// A notepad filling with prose that scrolls up.
    Notepad,
    /// A quill writing line after line down a scrolling page.
    Quill,
    /// The ox reads a book: the highlighted line moves down both pages, then a page turns.
    Book,
    /// The ox reads a long scroll that keeps unrolling.
    Scroll,
    /// A magnifying glass sweeps a page and lights up what it finds.
    Magnifier,
    /// Bricks drop into a tower that keeps growing; the camera follows it up.
    Tower,
    /// An editor with code being typed, indented, and scrolled.
    Coder,
    /// A hammer taps out lines on a blueprint that scrolls up as it fills.
    Blueprint,
    /// A terminal prompt: a command is typed, output scrolls, a new prompt.
    Prompt,
    /// A progress bar fills unevenly; finished bars scroll away.
    Progress,
    /// Three pixel cars race past lane markings toward a checkered line.
    Race,
    /// A list of tests turning green one by one, scrolling as it goes.
    Checklist,
    /// A checkered flag waving while result lamps chase.
    Flag,
    /// A turning globe sends out waves.
    Globe,
    /// A satellite dish beams packets out and gets answers back.
    Dish,
    /// A screen with a scanning bar: a tool at work.
    Screen,
    /// Two meshing gears.
    Gears,
    /// The ox sends mini oxen off to work.
    Herd,
    /// Three workers, each filling its own progress bar.
    Crew,
    /// A cassette tape spinning both reels.
    Cassette,
    /// A hovering prism scans a blueprint sheet.
    Prism,
    /// A rocket in flight through a field of streaming stars.
    Rocket,
    /// PLAYER 1 blinks while a coin hangs over the slot.
    Coin,
    /// The ox raises a hand with a blinking exclamation mark.
    RaisedHand,
    /// A trophy with a travelling shine and twinkling stars.
    Trophy,
    /// Fireworks bursting over the skyline.
    Fireworks,
    /// A hungry mini ox eats its way across the cabinet.
    Chomp,
    /// A saucer drops by, shines its beam and stays.
    Saucer,
    /// A checkered flag is up and the result lamps turn green.
    Checkered,
    /// A rocket leaves the pad and the screen.
    Liftoff,
    /// The mini oxen walk back to the big one.
    Homecoming,
    /// The ox is out: crossed eyes, flashing red.
    KnockedOut,
    /// The player's ship breaks apart.
    ShipDown,
    /// A still stop square: neutral, no trophy and no alarm.
    StopSign,
    /// Drawn by the platform painter (Loading and Fire).
    Own,
}

impl Act {
    /// The playable Pocket Cabinet cartridge that matches the act, for a click on the sprite.
    pub const fn cartridge(self) -> CartridgeGame {
        match self {
            Self::Snake | Self::Tower | Self::Book | Self::Scroll | Self::Magnifier => {
                CartridgeGame::Snake
            }
            Self::Invaders
            | Self::Rocket
            | Self::Liftoff
            | Self::Saucer
            | Self::Globe
            | Self::Dish
            | Self::Prism => CartridgeGame::Invaders,
            Self::Breakout | Self::Coder | Self::Blueprint => CartridgeGame::Breakout,
            Self::Pong => CartridgeGame::Pong,
            _ => CartridgeGame::OxJump,
        }
    }

    /// Ticks into the act whose frame is shown alone when motion is reduced.
    fn key_tick(self) -> u32 {
        match self {
            Self::Tower | Self::Flag | Self::Globe | Self::Herd | Self::Crew => 7,
            Self::Bubble | Self::Bulb | Self::Ponder | Self::Cassette | Self::Prism => 4,
            Self::Snake | Self::Invaders | Self::Breakout | Self::Pong | Self::Race => 14,
            Self::Notepad | Self::Coder | Self::Prompt | Self::Checklist | Self::Progress => 12,
            Self::Saucer | Self::Checkered | Self::Homecoming => 12,
            Self::Quill | Self::Scroll | Self::Magnifier | Self::Blueprint => 10,
            Self::Rocket
            | Self::Dish
            | Self::Gears
            | Self::Fireworks
            | Self::ShipDown
            | Self::Chomp
            | Self::Liftoff => 5,
            _ => 0,
        }
    }
}

/// How long an act holds the slot before the next one sweeps in.
const DWELL_MS: u64 = 16_000;
/// Ticks a sweep takes from one act to the next.
const SWEEP_TICKS: u8 = 5;

/// One act in progress.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Show {
    act: Act,
    /// Index of `act` in its scene's list.
    order: u8,
    tick: u32,
    sim: Sim,
}

impl Show {
    fn new(scene: Scene, order: u8, rng: &mut u32) -> Self {
        let acts = scene.acts();
        let order = order % acts.len() as u8;
        let act = acts[usize::from(order)];
        Self {
            act,
            order,
            tick: 0,
            sim: Sim::new(act, rng),
        }
    }

    fn step(&mut self, rng: &mut u32) {
        self.tick = self.tick.wrapping_add(1);
        self.sim.step(rng);
    }

    fn draw(&self, pen: &mut Pen<'_>) {
        if !self.sim.draw(pen) {
            acts::draw(self.act, self.tick, pen);
        }
    }
}

/// The living activity sprite: a scene, the act it is playing and the act it is leaving.
///
/// A stage keeps the act it left for the last two other scenes, so when the agent goes from
/// thinking to reading a file and back, the snake carries on where it was.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Stage {
    scene: Scene,
    rng: u32,
    show: Show,
    /// The act being swept away, and how far the sweep has come.
    leaving: Option<(Show, u8)>,
    /// Acts set aside when their scene was left, newest first.
    parked: [Option<(Scene, Show)>; 2],
}

impl Stage {
    /// A stage for `scene`, starting on the act the seed picks.
    pub fn new(scene: Scene, seed: u64) -> Self {
        let mut rng = rng_seed(seed);
        let show = Show::new(scene, (seed % 251) as u8, &mut rng);
        Self {
            scene,
            rng,
            show,
            leaving: None,
            parked: [None; 2],
        }
    }

    /// The single frame shown when motion is reduced: stable for a seed, never rotating.
    pub fn still(scene: Scene, seed: u64) -> Self {
        let mut stage = Self::new(scene, seed);
        for _ in 0..stage.show.act.key_tick() {
            stage.show.step(&mut stage.rng);
        }
        stage
    }

    /// The stage a runner shows: this one while it moves, or the still frame of its scene and
    /// `seed` when motion is reduced. Runners draw it and open its cartridge on a click, so the
    /// game opened is the game on screen.
    pub fn shown(&self, seed: u64, motion: bool) -> Self {
        if motion {
            *self
        } else {
            Self::still(self.scene, seed)
        }
    }

    pub fn scene(&self) -> Scene {
        self.scene
    }

    pub fn act(&self) -> Act {
        self.show.act
    }

    /// Ticks the current act has played.
    pub fn tick(&self) -> u32 {
        self.show.tick
    }

    /// A frame counter for painters that draw their own eight-frame sprite (Loading, Fire).
    pub fn frame(&self) -> u8 {
        (self.show.tick % 8) as u8
    }

    /// The matching playable cartridge for a click on the sprite.
    pub fn cartridge(&self) -> CartridgeGame {
        self.show.act.cartridge()
    }

    /// Move to another scene with a sweep. A scene seen recently resumes the act it was
    /// playing; a finale always starts fresh. The same scene keeps playing untouched, even
    /// for a new turn, so nothing restarts between turns that do the same thing. Asking for the
    /// finale that is already showing replays it: that is a second turn that ended the same way.
    pub fn set_scene(&mut self, scene: Scene, seed: u64) {
        if scene == self.scene {
            if scene.one_shot().is_some() {
                self.show = Show::new(scene, (seed % 251) as u8, &mut self.rng);
                self.leaving = None;
            }
            return;
        }
        let old = self.show;
        let resumed = self.parked.iter_mut().find_map(|slot| match slot {
            Some((parked, show)) if *parked == scene && scene.one_shot().is_none() => {
                let show = *show;
                *slot = None;
                Some(show)
            }
            _ => None,
        });
        if self.scene.one_shot().is_none() && self.scene.painted_by_stage() {
            let keep = self.parked[0].or(self.parked[1]);
            self.parked = [Some((self.scene, old)), keep];
        }
        self.show = resumed.unwrap_or_else(|| Show::new(scene, (seed % 251) as u8, &mut self.rng));
        self.leaving = self.scene.painted_by_stage().then_some((old, 0));
        self.scene = scene;
    }

    /// Advance one tick: the act plays on, a sweep progresses, and after a while the next act
    /// of the scene sweeps in. Finales play one act from start to end.
    pub fn step(&mut self) {
        self.show.step(&mut self.rng);
        if let Some((_, swept)) = &mut self.leaving {
            *swept += 1;
            if *swept >= SWEEP_TICKS {
                self.leaving = None;
            }
        }
        let acts = self.scene.acts();
        let dwell = (DWELL_MS / self.scene.tick_ms()) as u32;
        if acts.len() > 1
            && self.scene.one_shot().is_none()
            && self.leaving.is_none()
            && self.show.tick >= dwell
            && self.show.sim.at_rest()
        {
            let old = self.show;
            self.show = Show::new(self.scene, old.order.wrapping_add(1), &mut self.rng);
            self.leaving = Some((old, 0));
        }
    }

    /// Emit the rectangles of the current frame as (x, y, w, h, ink) in grid cells. Shapes
    /// that slide off the edge are clipped to the grid, so every rectangle is on it.
    pub fn draw(&self, r: &mut impl FnMut(i32, i32, i32, i32, Ink)) {
        if !self.scene.painted_by_stage() {
            return;
        }
        match self.leaving {
            None => self.show.draw(&mut clip(r, 0, GRID.0)),
            Some((old, swept)) => {
                // A bright bar sweeps right: the new act left of it, the old one right of it.
                let edge = (i32::from(swept) + 1) * GRID.0 / (i32::from(SWEEP_TICKS) + 1);
                self.show.draw(&mut clip(r, 0, edge));
                old.draw(&mut clip(r, edge + 1, GRID.0));
                r(edge, 0, 1, GRID.1, Ink::Accent);
            }
        }
    }
}

/// Pass on only the part of each rectangle inside columns `left..right` of the grid.
fn clip<'a>(
    r: &'a mut (impl FnMut(i32, i32, i32, i32, Ink) + ?Sized),
    left: i32,
    right: i32,
) -> impl FnMut(i32, i32, i32, i32, Ink) + 'a {
    move |x, y, w, h, ink| {
        let (x0, y0) = (x.max(left), y.max(0));
        let (x1, y1) = ((x + w).min(right), (y + h).min(GRID.1));
        if x1 > x0 && y1 > y0 {
            r(x0, y0, x1 - x0, y1 - y0, ink);
        }
    }
}

fn rng_seed(seed: u64) -> u32 {
    let folded = (seed ^ (seed >> 32)) as u32;
    if folded == 0 { 0x9e37_79b9 } else { folded }
}

/// Deterministic xorshift32, so a seed always plays the same game.
fn rand(state: &mut u32) -> u32 {
    let mut x = *state;
    x ^= x << 13;
    x ^= x >> 17;
    x ^= x << 5;
    *state = x;
    x
}

/// A number in `0..n` from the generator.
fn roll(state: &mut u32, n: u32) -> u32 {
    rand(state) % n.max(1)
}

/// A fixed pseudo-random number for a position, for patterns drawn from the tick alone.
fn hash(n: u32) -> u32 {
    let mut x = n.wrapping_mul(0x9e37_79b9) ^ 0x85eb_ca6b;
    x ^= x >> 15;
    x = x.wrapping_mul(0x2c1b_3c6d);
    x ^= x >> 12;
    x
}

/// An ox that can be petted. It answers each pet for a moment and holds still in between, and
/// every tenth pet earns a heart that stays until the next one.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Pet(u8);

impl Pet {
    const FOR_A_HEART: u8 = 10;

    pub fn pet(&mut self) {
        self.0 = self.0 % Self::FOR_A_HEART + 1;
    }

    pub fn heart(self) -> bool {
        self.0 == Self::FOR_A_HEART
    }
}

/// A heart of 5 by 5 cells, as (x, y, w, h).
pub const HEART: [(i32, i32, i32, i32); 5] = [
    (1, 0, 1, 1),
    (3, 0, 1, 1),
    (0, 1, 5, 2),
    (1, 3, 3, 1),
    (2, 4, 1, 1),
];

/// A rising 1UP badge on the activity grid, shown when a game sets a new best. It settles
/// after eight frames.
pub fn draw_one_up(frame: u8, r: &mut impl FnMut(i32, i32, i32, i32, Ink)) {
    acts::one_up(frame, r);
}

#[cfg(test)]
mod tests;
