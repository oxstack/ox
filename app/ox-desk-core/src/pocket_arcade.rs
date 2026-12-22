//! Pure-Rust, zero-allocation playable micro-arcade engine shared by OX Mobile
//! and OX Desktop.
//!
//! Design goals:
//! - **Microscopic RAM:** Every cartridge lives inside one fixed-size `Copy`
//!   enum (`<= 256` bytes total), allocated lazily only while the Pocket
//!   Cabinet is open and dropped immediately on close.
//! - **Zero assets / zero heap per frame:** Rendering emits logical rectangles
//!   on a `40×24` pixel grid using semantic `Ink` roles mapped directly to the
//!   active OX Arcade or Omarchy palette.
//! - **Nothing starts without the player:** A game opens on its first frame and
//!   waits for a move.
//! - **Auto-pause & keep score:** Turns finishing or asking for approval pause
//!   the active game cleanly without losing board state or score.

mod stash;
mod turn;

pub use stash::Stash;
pub use turn::{TurnStatus, TurnView, TurnWatch};

/// Logical pixel playfield dimensions (`40×24` cells).
pub const BOARD_W: i32 = 40;
pub const BOARD_H: i32 = 24;

/// Number of playable cartridges in the Pocket Cabinet.
pub const GAME_COUNT: usize = 5;

/// Semantic palette roles resolved by the GPUI canvas painter.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ink {
    Bg,
    Panel,
    Line,
    Fg,
    Accent,
    OnAccent,
    Warning,
    Success,
    Error,
}

/// The five playable OX Arcade cartridges.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CartridgeGame {
    Breakout = 0,
    Pong = 1,
    OxJump = 2,
    Snake = 3,
    Invaders = 4,
}

impl CartridgeGame {
    pub const ALL: [Self; GAME_COUNT] = [
        Self::Breakout,
        Self::Pong,
        Self::OxJump,
        Self::Snake,
        Self::Invaders,
    ];

    pub const fn index(self) -> usize {
        self as usize
    }

    pub const fn title(self) -> &'static str {
        match self {
            Self::Breakout => "Breakout",
            Self::Pong => "Pong",
            Self::OxJump => "Ox Jump",
            Self::Snake => "Snake",
            Self::Invaders => "Invaders",
        }
    }

    pub const fn short_label(self) -> &'static str {
        match self {
            Self::Breakout => "BRK",
            Self::Pong => "PNG",
            Self::OxJump => "JMP",
            Self::Snake => "SNK",
            Self::Invaders => "INV",
        }
    }

    /// Stepped retro frame cadence in milliseconds (never 120 Hz).
    pub const fn tick_ms(self) -> u64 {
        match self {
            Self::Breakout => 45,
            Self::Pong => 45,
            Self::OxJump => 45,
            Self::Snake => 120,
            Self::Invaders => 55,
        }
    }

    /// Short control hint for phone touch users.
    pub const fn touch_hint(self) -> &'static str {
        match self {
            Self::Breakout => "Slide or tap ◀ ▶",
            Self::Pong => "Slide or tap ▲ ▼",
            Self::OxJump => "Tap anywhere to jump",
            Self::Snake => "Swipe or use the arrows",
            Self::Invaders => "Slide ◀ ▶ · auto-fire",
        }
    }

    /// Short control hint for desktop keyboard/mouse users.
    pub const fn desktop_hint(self) -> &'static str {
        match self {
            Self::Breakout => "← → or move mouse · Space pause · Esc close",
            Self::Pong => "↑ ↓ or move mouse · Space pause · Esc close",
            Self::OxJump => "Space / ↑ jump · Esc close",
            Self::Snake => "Arrow keys / WASD · Space pause · Esc close",
            Self::Invaders => "← → move · Space fire · Esc close",
        }
    }

    /// Whether this game uses a 4-way D-pad on touch screens.
    pub const fn uses_dpad(self) -> bool {
        matches!(self, Self::Snake)
    }

    /// Whether this game is one-tap jump controlled on touch screens.
    pub const fn uses_single_tap(self) -> bool {
        matches!(self, Self::OxJump)
    }

    /// Whether this game uses vertical axis controls (Pong) vs horizontal.
    pub const fn uses_vertical_axis(self) -> bool {
        matches!(self, Self::Pong)
    }
}

/// Compact local best scores for all five games (10 bytes in memory, <= 29 bytes serialized).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BestScores {
    pub scores: [u16; GAME_COUNT],
}

impl BestScores {
    pub const fn get(self, game: CartridgeGame) -> u16 {
        self.scores[game.index()]
    }

    /// Update best score for `game`, returning `true` if a new record was set.
    pub fn record(&mut self, game: CartridgeGame, score: u16) -> bool {
        let slot = &mut self.scores[game.index()];
        if score > *slot {
            *slot = score;
            true
        } else {
            false
        }
    }

    /// The higher score of each game, for when another window saved in between.
    pub fn merge(self, other: Self) -> Self {
        let mut merged = self;
        for (slot, score) in merged.scores.iter_mut().zip(other.scores) {
            *slot = (*slot).max(score);
        }
        merged
    }

    /// Compact CSV encoding (e.g. `"42,5,180,14,95"`), guaranteed <= 29 bytes
    /// when scores are clamped to `0..=9999` so it fits in iOS's 32-byte preference buffer.
    pub fn encode(self) -> String {
        let clamped = self.scores.map(|s| s.min(9999));
        format!(
            "{},{},{},{},{}",
            clamped[0], clamped[1], clamped[2], clamped[3], clamped[4]
        )
    }

    pub fn parse(raw: &str) -> Self {
        let mut scores = [0u16; GAME_COUNT];
        for (slot, part) in scores.iter_mut().zip(raw.trim().split(',')) {
            if let Ok(val) = part.trim().parse::<u16>() {
                *slot = val.min(9999);
            }
        }
        Self { scores }
    }
}

/// Why a game is currently paused (board state and score remain intact).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PauseReason {
    /// Just opened: any move starts the game.
    Ready,
    Manual,
    NeedsApproval,
    TurnEnded,
    TurnDone,
    TurnFailed,
    Background,
}

impl PauseReason {
    pub const fn banner_label(self) -> &'static str {
        match self {
            Self::Ready => "READY · PRESS START",
            Self::Manual | Self::Background => "PAUSED",
            Self::NeedsApproval => "NEEDS YOU · GAME PAUSED",
            Self::TurnEnded => "TURN ENDED · GAME PAUSED",
            Self::TurnDone => "TURN DONE · GAME PAUSED",
            Self::TurnFailed => "TURN FAILED · GAME PAUSED",
        }
    }

    /// The agent paused the game, not the player.
    pub const fn is_interruption(self) -> bool {
        matches!(
            self,
            Self::NeedsApproval | Self::TurnEnded | Self::TurnDone | Self::TurnFailed
        )
    }
}

/// Discrete input actions from touch buttons, pointer drags, or keyboard.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GameInput {
    Left,
    Right,
    Up,
    Down,
    Action,
}

/// Tactile/UI feedback emitted by a single simulation tick.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TickFeedback {
    pub bounce: bool,
    pub scored: bool,
    pub milestone: bool,
    pub hurt: bool,
    pub game_over: bool,
    pub new_best: bool,
}

/// Simple deterministic xorshift32 PRNG (no `rand` crate needed).
fn next_rng(state: &mut u32) -> u32 {
    let mut x = if *state == 0 { 0x9e37_79b9 } else { *state };
    x ^= x << 13;
    x ^= x >> 17;
    x ^= x << 5;
    *state = x;
    x
}

// ------------------------------------------------------------------- Breakout

const BREAKOUT_COLS: i32 = 10;
const BREAKOUT_ROWS: i32 = 3;
const BREAKOUT_ALL_BRICKS: u32 = (1u32 << (BREAKOUT_COLS * BREAKOUT_ROWS)) - 1;
const BREAKOUT_PADDLE_W: i32 = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct BreakoutState {
    bricks: u32,
    stage: u8,
    /// Paddle left X in logical cells (0..=BOARD_W - PADDLE_W).
    paddle_x: i8,
    /// Fixed-point ×4 coordinates for crisp diagonal motion.
    ball_x4: i16,
    ball_y4: i16,
    vx4: i8,
    vy4: i8,
    lives: u8,
    combo: u8,
    launch_delay: u8,
}

impl BreakoutState {
    fn new(stage: u8) -> Self {
        let speed_y: i8 = if stage > 1 { -4 } else { -3 };
        Self {
            bricks: BREAKOUT_ALL_BRICKS,
            stage,
            paddle_x: ((BOARD_W - BREAKOUT_PADDLE_W) / 2) as i8,
            ball_x4: ((BOARD_W / 2) * 4) as i16,
            ball_y4: ((BOARD_H - 4) * 4) as i16,
            vx4: if stage.is_multiple_of(2) { -3 } else { 3 },
            vy4: speed_y,
            lives: 3,
            combo: 0,
            launch_delay: 8,
        }
    }

    fn reset_ball(&mut self) {
        self.ball_x4 = (i16::from(self.paddle_x) + (BREAKOUT_PADDLE_W as i16 / 2)) * 4;
        self.ball_y4 = ((BOARD_H - 4) * 4) as i16;
        self.vx4 = if self.vx4 >= 0 { -3 } else { 3 };
        self.vy4 = if self.stage > 1 { -4 } else { -3 };
        self.combo = 0;
        self.launch_delay = 10;
    }

    fn move_paddle_by(&mut self, delta: i8) {
        let max_x = (BOARD_W - BREAKOUT_PADDLE_W) as i8;
        self.paddle_x = (self.paddle_x + delta).clamp(0, max_x);
    }

    fn set_paddle_ratio(&mut self, ratio: f32) {
        let max_x = (BOARD_W - BREAKOUT_PADDLE_W) as f32;
        let target = (ratio.clamp(0.0, 1.0) * BOARD_W as f32 - BREAKOUT_PADDLE_W as f32 / 2.0)
            .round()
            .clamp(0.0, max_x);
        self.paddle_x = target as i8;
    }

    fn tick(&mut self, score: &mut u16, over: &mut bool, fb: &mut TickFeedback) {
        if self.launch_delay > 0 {
            self.launch_delay -= 1;
            self.ball_x4 = (i16::from(self.paddle_x) + (BREAKOUT_PADDLE_W as i16 / 2)) * 4;
            return;
        }
        let next_x4 = self.ball_x4 + i16::from(self.vx4);
        let next_y4 = self.ball_y4 + i16::from(self.vy4);
        let max_x4 = ((BOARD_W - 1) * 4) as i16;

        // Left / right walls.
        if next_x4 <= 0 {
            self.ball_x4 = 0;
            self.vx4 = self.vx4.abs().max(2);
            fb.bounce = true;
        } else if next_x4 >= max_x4 {
            self.ball_x4 = max_x4;
            self.vx4 = -self.vx4.abs().max(2);
            fb.bounce = true;
        } else {
            self.ball_x4 = next_x4;
        }

        // Top ceiling.
        if next_y4 <= 4 {
            self.ball_y4 = 4;
            self.vy4 = self.vy4.abs().max(2);
            fb.bounce = true;
        } else {
            self.ball_y4 = next_y4;
        }

        let bx = (self.ball_x4 / 4) as i32;
        let by = (self.ball_y4 / 4) as i32;

        // Brick collisions (rows at y = 3, 5, 7; 10 columns of width 3 with 1-cell gap, x = 1 + col*4).
        if (3..=8).contains(&by) {
            let row = (by - 3) / 2;
            let on_brick_row = (by - 3) % 2 == 0;
            if on_brick_row && (0..BREAKOUT_ROWS).contains(&row) && bx >= 1 {
                let col = (bx - 1) / 4;
                let in_brick = (bx - 1) % 4 < 3;
                if in_brick && (0..BREAKOUT_COLS).contains(&col) {
                    let bit = 1u32 << (row * BREAKOUT_COLS + col);
                    if self.bricks & bit != 0 {
                        self.bricks &= !bit;
                        self.vy4 = -self.vy4;
                        self.combo = self.combo.saturating_add(1).min(8);
                        let pts = (BREAKOUT_ROWS - row) as u16 + u16::from(self.combo / 3);
                        *score = score.saturating_add(pts);
                        fb.scored = true;
                        if self.bricks == 0 {
                            self.stage = self.stage.saturating_add(1);
                            *score = score.saturating_add(25);
                            self.bricks = BREAKOUT_ALL_BRICKS;
                            self.reset_ball();
                            fb.milestone = true;
                            return;
                        }
                    }
                }
            }
        }

        // Paddle collision at y = BOARD_H - 3.
        let paddle_y = BOARD_H - 3;
        if self.vy4 > 0 && by >= paddle_y && by <= paddle_y + 1 {
            let px = i32::from(self.paddle_x);
            if bx >= px - 1 && bx <= px + BREAKOUT_PADDLE_W {
                self.ball_y4 = ((paddle_y - 1) * 4) as i16;
                self.vy4 = -self.vy4.abs().max(3);
                let hit = bx - px;
                self.vx4 = match hit {
                    ..=1 => -4,
                    2..=3 => -2,
                    4..=5 => 2,
                    _ => 4,
                };
                self.combo = 0;
                fb.bounce = true;
                return;
            }
        }

        // Missed bottom edge.
        if by >= BOARD_H {
            if self.lives > 1 {
                self.lives -= 1;
                self.reset_ball();
                fb.hurt = true;
            } else {
                self.lives = 0;
                *over = true;
                fb.game_over = true;
            }
        }
    }

    fn draw(&self, emit: &mut impl FnMut(i32, i32, i32, i32, Ink)) {
        // Subtle top rail + life pips on row 0.
        for i in 0..i32::from(self.lives) {
            emit(1 + i * 2, 0, 1, 1, Ink::Error);
        }
        // Stage pips on top right.
        for i in 0..i32::from(self.stage).min(5) {
            emit(BOARD_W - 2 - i * 2, 0, 1, 1, Ink::Accent);
        }
        emit(0, 1, BOARD_W, 1, Ink::Line);

        // Bricks: 3 rows × 10 cols.
        for row in 0..BREAKOUT_ROWS {
            let ink = match row {
                0 => Ink::Error,
                1 => Ink::Warning,
                _ => Ink::Success,
            };
            for col in 0..BREAKOUT_COLS {
                let bit = 1u32 << (row * BREAKOUT_COLS + col);
                if self.bricks & bit != 0 {
                    emit(1 + col * 4, 3 + row * 2, 3, 1, ink);
                }
            }
        }

        // Paddle + highlight cap.
        emit(
            i32::from(self.paddle_x),
            BOARD_H - 3,
            BREAKOUT_PADDLE_W,
            1,
            Ink::Fg,
        );
        emit(
            i32::from(self.paddle_x) + 1,
            BOARD_H - 2,
            BREAKOUT_PADDLE_W - 2,
            1,
            Ink::Accent,
        );

        // Ball.
        let bx = i32::from(self.ball_x4 / 4).clamp(0, BOARD_W - 1);
        let by = i32::from(self.ball_y4 / 4).clamp(2, BOARD_H - 1);
        emit(bx, by, 1, 1, Ink::Warning);
    }
}

// ------------------------------------------------------------------- Pong

const PONG_PADDLE_H: i32 = 5;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PongState {
    player_y: i8,
    cpu_y: i8,
    ball_x4: i16,
    ball_y4: i16,
    vx4: i8,
    vy4: i8,
    player_pts: u8,
    cpu_pts: u8,
    serve_delay: u8,
    cpu_tick: u8,
}

impl PongState {
    fn new() -> Self {
        Self {
            player_y: ((BOARD_H - PONG_PADDLE_H) / 2) as i8,
            cpu_y: ((BOARD_H - PONG_PADDLE_H) / 2) as i8,
            ball_x4: ((BOARD_W / 2) * 4) as i16,
            ball_y4: ((BOARD_H / 2) * 4) as i16,
            vx4: 4,
            vy4: 2,
            player_pts: 0,
            cpu_pts: 0,
            serve_delay: 10,
            cpu_tick: 0,
        }
    }

    fn serve(&mut self, to_right: bool) {
        self.ball_x4 = ((BOARD_W / 2) * 4) as i16;
        self.ball_y4 = ((BOARD_H / 2) * 4) as i16;
        self.vx4 = if to_right { 4 } else { -4 };
        self.vy4 = if (self.player_pts + self.cpu_pts).is_multiple_of(2) {
            2
        } else {
            -2
        };
        self.serve_delay = 12;
    }

    fn move_player_by(&mut self, delta: i8) {
        let max_y = (BOARD_H - 1 - PONG_PADDLE_H) as i8;
        self.player_y = (self.player_y + delta).clamp(1, max_y);
    }

    fn set_player_ratio(&mut self, ratio: f32) {
        let max_y = (BOARD_H - 1 - PONG_PADDLE_H) as f32;
        let target = (ratio.clamp(0.0, 1.0) * BOARD_H as f32 - PONG_PADDLE_H as f32 / 2.0)
            .round()
            .clamp(1.0, max_y);
        self.player_y = target as i8;
    }

    fn tick(&mut self, score: &mut u16, over: &mut bool, fb: &mut TickFeedback) {
        if self.serve_delay > 0 {
            self.serve_delay -= 1;
            return;
        }

        // Fair CPU tracks the ball every other tick when ball approaches.
        self.cpu_tick = self.cpu_tick.wrapping_add(1);
        if self.cpu_tick.is_multiple_of(2) {
            let target_y = (self.ball_y4 / 4) as i32 - PONG_PADDLE_H / 2;
            let max_y = (BOARD_H - 1 - PONG_PADDLE_H) as i8;
            if self.vx4 > 0 {
                if i32::from(self.cpu_y) < target_y {
                    self.cpu_y = (self.cpu_y + 1).min(max_y);
                } else if i32::from(self.cpu_y) > target_y {
                    self.cpu_y = (self.cpu_y - 1).max(1);
                }
            }
        }

        self.ball_x4 += i16::from(self.vx4);
        self.ball_y4 += i16::from(self.vy4);

        // Top / bottom bounce.
        if self.ball_y4 <= 4 {
            self.ball_y4 = 4;
            self.vy4 = self.vy4.abs().max(2);
            fb.bounce = true;
        } else if self.ball_y4 >= ((BOARD_H - 2) * 4) as i16 {
            self.ball_y4 = ((BOARD_H - 2) * 4) as i16;
            self.vy4 = -self.vy4.abs().max(2);
            fb.bounce = true;
        }

        let bx = (self.ball_x4 / 4) as i32;
        let by = (self.ball_y4 / 4) as i32;

        // Player paddle at x = 2.
        if self.vx4 < 0 && (1..=3).contains(&bx) {
            let py = i32::from(self.player_y);
            if by >= py - 1 && by <= py + PONG_PADDLE_H {
                self.ball_x4 = 3 * 4;
                self.vx4 = (self.vx4.abs() + 1).min(5);
                let hit = by - py;
                self.vy4 = match hit {
                    ..=1 => -3,
                    2 => {
                        if self.vy4 >= 0 {
                            1
                        } else {
                            -1
                        }
                    }
                    _ => 3,
                };
                *score = score.saturating_add(1);
                fb.bounce = true;
                return;
            }
        }

        // CPU paddle at x = BOARD_W - 3.
        if self.vx4 > 0 && (BOARD_W - 4..=BOARD_W - 2).contains(&bx) {
            let cy = i32::from(self.cpu_y);
            if by >= cy - 1 && by <= cy + PONG_PADDLE_H {
                self.ball_x4 = ((BOARD_W - 4) * 4) as i16;
                self.vx4 = -self.vx4.abs().max(4);
                let hit = by - cy;
                self.vy4 = match hit {
                    ..=1 => -3,
                    2 => {
                        if self.vy4 >= 0 {
                            1
                        } else {
                            -1
                        }
                    }
                    _ => 3,
                };
                fb.bounce = true;
                return;
            }
        }

        // Point scored.
        if bx <= 0 {
            self.cpu_pts = self.cpu_pts.saturating_add(1);
            if self.cpu_pts >= 5 {
                *over = true;
                fb.game_over = true;
            } else {
                self.serve(true);
                fb.hurt = true;
            }
        } else if bx >= BOARD_W - 1 {
            self.player_pts = self.player_pts.saturating_add(1);
            *score = score.saturating_add(10);
            if self.player_pts >= 5 {
                // Match win bonus! Reset set and keep playing for high score.
                *score = score.saturating_add(25);
                self.player_pts = 0;
                self.cpu_pts = 0;
                self.serve(false);
                fb.milestone = true;
            } else {
                self.serve(false);
                fb.scored = true;
            }
        }
    }

    fn draw(&self, emit: &mut impl FnMut(i32, i32, i32, i32, Ink)) {
        // Top & bottom court walls.
        emit(0, 0, BOARD_W, 1, Ink::Line);
        emit(0, BOARD_H - 1, BOARD_W, 1, Ink::Line);

        // Center dashed net.
        for y in (2..BOARD_H - 1).step_by(2) {
            emit(BOARD_W / 2, y, 1, 1, Ink::Line);
        }

        // Score pips along top left (player) & right (CPU).
        for i in 0..i32::from(self.player_pts) {
            emit(BOARD_W / 2 - 3 - i * 2, 2, 1, 1, Ink::Success);
        }
        for i in 0..i32::from(self.cpu_pts) {
            emit(BOARD_W / 2 + 3 + i * 2, 2, 1, 1, Ink::Error);
        }

        // Paddles.
        emit(2, i32::from(self.player_y), 1, PONG_PADDLE_H, Ink::Accent);
        emit(
            BOARD_W - 3,
            i32::from(self.cpu_y),
            1,
            PONG_PADDLE_H,
            Ink::Fg,
        );

        // Ball.
        let bx = i32::from(self.ball_x4 / 4).clamp(1, BOARD_W - 2);
        let by = i32::from(self.ball_y4 / 4).clamp(1, BOARD_H - 2);
        emit(bx, by, 1, 1, Ink::Warning);
    }
}

// ------------------------------------------------------------------- Ox-Jump

const OX_GROUND_Y: i32 = BOARD_H - 3;
const OX_X: i32 = 5;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Obstacle {
    x: i16,
    /// 0 = none, 1 = small bug (2x2), 2 = tall stack (2x4), 3 = floating glitch (3x2 at mid air)
    kind: u8,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct OxJumpState {
    /// Height above ground in fixed-point ×8 cells.
    y8: i16,
    vy8: i16,
    jump_buffer: u8,
    run_tick: u8,
    obstacles: [Obstacle; 3],
    spawn_cd: u8,
    dist_ticks: u16,
    rng: u32,
}

impl OxJumpState {
    fn new(seed: u32) -> Self {
        Self {
            y8: 0,
            vy8: 0,
            jump_buffer: 0,
            run_tick: 0,
            obstacles: [
                Obstacle { x: 34, kind: 1 },
                Obstacle { x: 0, kind: 0 },
                Obstacle { x: 0, kind: 0 },
            ],
            spawn_cd: 18,
            dist_ticks: 0,
            rng: seed ^ 0x51a7_3c11,
        }
    }

    fn request_jump(&mut self) {
        self.jump_buffer = 5;
    }

    fn tick(&mut self, score: &mut u16, over: &mut bool, fb: &mut TickFeedback) {
        self.run_tick = self.run_tick.wrapping_add(1);
        self.dist_ticks = self.dist_ticks.saturating_add(1);

        // Execute buffered jump when grounded.
        if self.jump_buffer > 0 {
            if self.y8 == 0 {
                self.vy8 = 26;
                self.jump_buffer = 0;
                fb.bounce = true;
            } else {
                self.jump_buffer -= 1;
            }
        }

        // Gravity integration.
        if self.y8 > 0 || self.vy8 > 0 {
            self.y8 += self.vy8;
            self.vy8 -= 4;
            if self.y8 <= 0 {
                self.y8 = 0;
                self.vy8 = 0;
            }
        }

        // Smooth speed ramp.
        let speed: i16 = if *score >= 120 { 2 } else { 1 };
        let prev_score = *score;
        if self.dist_ticks.is_multiple_of(4) {
            *score = score.saturating_add(1);
            if *score / 100 > prev_score / 100 {
                fb.milestone = true;
            }
        }

        // Move & spawn obstacles.
        for obs in &mut self.obstacles {
            if obs.kind != 0 {
                obs.x -= speed;
                if obs.x < -3 {
                    obs.kind = 0;
                }
            }
        }
        if self.spawn_cd > 0 {
            self.spawn_cd -= 1;
        } else if let Some(slot) = self.obstacles.iter_mut().find(|o| o.kind == 0) {
            let r = next_rng(&mut self.rng);
            slot.x = BOARD_W as i16 + 1;
            slot.kind = match r % 5 {
                0 | 1 => 1,
                2 | 3 => 2,
                _ => {
                    if *score >= 30 {
                        3
                    } else {
                        1
                    }
                }
            };
            let min_gap = if speed > 1 { 15 } else { 19 };
            self.spawn_cd = min_gap + (r % 12) as u8;
        }

        // Collision check against compact Ox hitbox (x: OX_X..OX_X+5, y: ox_top..ox_bottom).
        let lift = (self.y8 / 8) as i32;
        let ox_bottom = OX_GROUND_Y - lift;
        let ox_top = ox_bottom - 4;
        for obs in &self.obstacles {
            if obs.kind == 0 {
                continue;
            }
            let (ox0, oy0, ow, oh) = match obs.kind {
                1 => (i32::from(obs.x), OX_GROUND_Y - 2, 2, 2),
                2 => (i32::from(obs.x), OX_GROUND_Y - 4, 2, 4),
                _ => (i32::from(obs.x), OX_GROUND_Y - 6, 3, 2),
            };
            let hit_x = OX_X + 5 > ox0 && OX_X + 1 < ox0 + ow;
            let hit_y = ox_bottom > oy0 && ox_top < oy0 + oh;
            if hit_x && hit_y {
                *over = true;
                fb.game_over = true;
                return;
            }
        }
    }

    fn draw(&self, score: u16, emit: &mut impl FnMut(i32, i32, i32, i32, Ink)) {
        // Easter egg: mini dusk/night cycle every 100 points!
        let night = (score / 100) % 2 == 1;
        if night {
            for (sx, sy) in [(7, 3), (16, 5), (27, 2), (35, 6)] {
                emit(sx, sy, 1, 1, Ink::Fg);
            }
            // Crescent moon.
            emit(31, 3, 2, 2, Ink::Warning);
            emit(32, 3, 1, 1, Ink::Bg);
        } else {
            // Drifting pixel clouds.
            let c1 = BOARD_W - ((i32::from(self.run_tick) / 3) % (BOARD_W + 6));
            if c1 >= 0 && c1 + 4 <= BOARD_W {
                emit(c1, 4, 4, 1, Ink::Line);
                emit(c1 + 1, 3, 2, 1, Ink::Line);
            }
        }

        // Ground & scrolling pebbles.
        emit(0, OX_GROUND_Y, BOARD_W, 1, Ink::Line);
        let shift = (i32::from(self.run_tick)) % 8;
        for i in 0..5 {
            let px = (i * 8 + (8 - shift)) % BOARD_W;
            emit(px, OX_GROUND_Y + 1, 2.min(BOARD_W - px), 1, Ink::Panel);
        }

        // Running pixel Ox (compact 7×5 silhouette with horns & animated legs!).
        let lift = (self.y8 / 8) as i32;
        let base_y = OX_GROUND_Y - lift;
        let body_ink = if night { Ink::Warning } else { Ink::Accent };
        let leg_step = i32::from((self.run_tick / 2) % 2);
        // Horns.
        emit(OX_X + 4, base_y - 5, 1, 1, Ink::Fg);
        emit(OX_X + 6, base_y - 5, 1, 1, Ink::Fg);
        // Body + head + eye.
        emit(OX_X, base_y - 3, 1, 1, body_ink); // tail
        emit(OX_X + 1, base_y - 4, 5, 3, body_ink);
        emit(OX_X + 5, base_y - 4, 2, 2, body_ink);
        emit(OX_X + 5, base_y - 3, 1, 1, Ink::OnAccent);
        // Animated legs.
        if lift > 0 {
            emit(OX_X + 1, base_y - 1, 2, 1, body_ink);
            emit(OX_X + 4, base_y - 1, 2, 1, body_ink);
        } else {
            emit(OX_X + 1 + leg_step, base_y - 1, 1, 1, body_ink);
            emit(OX_X + 5 - leg_step, base_y - 1, 1, 1, body_ink);
        }

        // Obstacles.
        for obs in &self.obstacles {
            if obs.kind == 0 || obs.x < 0 || i32::from(obs.x) >= BOARD_W {
                continue;
            }
            let x = i32::from(obs.x);
            match obs.kind {
                1 => {
                    emit(x, OX_GROUND_Y - 2, 2.min(BOARD_W - x), 2, Ink::Error);
                }
                2 => {
                    emit(x, OX_GROUND_Y - 4, 2.min(BOARD_W - x), 4, Ink::Error);
                    if x + 1 < BOARD_W {
                        emit(x, OX_GROUND_Y - 3, 1, 1, Ink::Warning);
                    }
                }
                _ => {
                    let w = 3.min(BOARD_W - x);
                    emit(x, OX_GROUND_Y - 6, w, 2, Ink::Warning);
                }
            }
        }
    }
}

// ------------------------------------------------------------------- Snake

const SNAKE_W: u8 = 19;
const SNAKE_H: u8 = 11;
const SNAKE_CAP: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Dir {
    Up,
    Down,
    Left,
    Right,
}

impl Dir {
    const fn opposite(self) -> Self {
        match self {
            Self::Up => Self::Down,
            Self::Down => Self::Up,
            Self::Left => Self::Right,
            Self::Right => Self::Left,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SnakeState {
    body: [(u8, u8); SNAKE_CAP],
    head: u8,
    len: u8,
    dir: Dir,
    next_dir: Dir,
    food: (u8, u8),
    apples: u8,
    bonus: Option<(u8, u8, u8)>,
    rng: u32,
}

impl SnakeState {
    fn new(seed: u32) -> Self {
        let mut body = [(0u8, 0u8); SNAKE_CAP];
        body[0] = (5, 5);
        body[1] = (6, 5);
        body[2] = (7, 5);
        let mut s = Self {
            body,
            head: 2,
            len: 3,
            dir: Dir::Right,
            next_dir: Dir::Right,
            food: (13, 5),
            apples: 0,
            bonus: None,
            rng: seed ^ 0x2f1d_8831,
        };
        s.spawn_food();
        s
    }

    fn occupies(&self, cell: (u8, u8)) -> bool {
        for i in 0..usize::from(self.len) {
            let idx = (usize::from(self.head) + SNAKE_CAP - i) % SNAKE_CAP;
            if self.body[idx] == cell {
                return true;
            }
        }
        false
    }

    fn spawn_food(&mut self) {
        for _ in 0..64 {
            let r = next_rng(&mut self.rng);
            let x = (r % u32::from(SNAKE_W)) as u8;
            let y = ((r >> 8) % u32::from(SNAKE_H)) as u8;
            if !self.occupies((x, y)) {
                self.food = (x, y);
                return;
            }
        }
        for y in 0..SNAKE_H {
            for x in 0..SNAKE_W {
                if !self.occupies((x, y)) {
                    self.food = (x, y);
                    return;
                }
            }
        }
    }

    fn steer(&mut self, dir: Dir) {
        if dir != self.dir.opposite() {
            self.next_dir = dir;
        }
    }

    fn tick(&mut self, score: &mut u16, over: &mut bool, fb: &mut TickFeedback) {
        self.dir = self.next_dir;
        let (hx, hy) = self.body[usize::from(self.head)];
        let (nx, ny) = match self.dir {
            Dir::Up => (hx as i8, hy as i8 - 1),
            Dir::Down => (hx as i8, hy as i8 + 1),
            Dir::Left => (hx as i8 - 1, hy as i8),
            Dir::Right => (hx as i8 + 1, hy as i8),
        };
        if nx < 0 || ny < 0 || nx >= SNAKE_W as i8 || ny >= SNAKE_H as i8 {
            *over = true;
            fb.game_over = true;
            return;
        }
        let next = (nx as u8, ny as u8);
        if self.occupies(next) {
            *over = true;
            fb.game_over = true;
            return;
        }

        let new_head = ((usize::from(self.head) + 1) % SNAKE_CAP) as u8;
        self.body[usize::from(new_head)] = next;
        self.head = new_head;

        if let Some((bx, by, ttl)) = self.bonus {
            if next == (bx, by) {
                *score = score.saturating_add(25);
                self.bonus = None;
                fb.milestone = true;
            } else if ttl <= 1 {
                self.bonus = None;
            } else {
                self.bonus = Some((bx, by, ttl - 1));
            }
        }

        if next == self.food {
            *score = score.saturating_add(10);
            self.apples = self.apples.saturating_add(1);
            if usize::from(self.len) < SNAKE_CAP {
                self.len += 1;
            }
            self.spawn_food();
            // Easter egg: golden pellet every 5 apples!
            if self.apples.is_multiple_of(5) && self.bonus.is_none() {
                let r = next_rng(&mut self.rng);
                let bx = (r % u32::from(SNAKE_W)) as u8;
                let by = ((r >> 8) % u32::from(SNAKE_H)) as u8;
                if !self.occupies((bx, by)) && (bx, by) != self.food {
                    self.bonus = Some((bx, by, 28));
                }
            }
            fb.scored = true;
        }
    }

    fn draw(&self, golden: bool, emit: &mut impl FnMut(i32, i32, i32, i32, Ink)) {
        // Crisp 1-cell border around the 38×22 arena.
        emit(0, 0, BOARD_W, 1, Ink::Line);
        emit(0, BOARD_H - 1, BOARD_W, 1, Ink::Line);
        emit(0, 0, 1, BOARD_H, Ink::Line);
        emit(BOARD_W - 1, 0, 1, BOARD_H, Ink::Line);

        // Food pellet.
        emit(
            1 + i32::from(self.food.0) * 2,
            1 + i32::from(self.food.1) * 2,
            2,
            2,
            Ink::Warning,
        );
        if let Some((bx, by, _)) = self.bonus {
            emit(
                1 + i32::from(bx) * 2,
                1 + i32::from(by) * 2,
                2,
                2,
                Ink::Error,
            );
        }

        // Snake body + bright head.
        for i in 0..usize::from(self.len) {
            let idx = (usize::from(self.head) + SNAKE_CAP - i) % SNAKE_CAP;
            let (x, y) = self.body[idx];
            let ink = if i == 0 {
                Ink::Fg
            } else if golden {
                Ink::Warning
            } else if i % 2 == 0 {
                Ink::Success
            } else {
                Ink::Accent
            };
            emit(1 + i32::from(x) * 2, 1 + i32::from(y) * 2, 2, 2, ink);
        }
        if golden {
            // The head grows a pair of horns, clear of the wall it may be running along.
            let (x, y) = self.body[usize::from(self.head)];
            let (x, y) = (1 + i32::from(x) * 2, i32::from(y) * 2);
            for horn in [x - 1, x + 2] {
                emit(horn, y.max(1), 1, 1, Ink::Warning);
            }
        }
    }
}

// ------------------------------------------------------------------- Invaders

const INV_COLS: i32 = 8;
const INV_ROWS: i32 = 3;
const INV_ALL: u32 = (1u32 << (INV_COLS * INV_ROWS)) - 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct InvadersState {
    ship_x: i8,
    invaders: u32,
    fleet_x: i8,
    fleet_y: i8,
    fleet_dir: i8,
    fleet_tick: u8,
    shot: Option<(i8, i8)>,
    enemy_shot: Option<(i8, i8)>,
    ufo: Option<(i8, i8)>,
    wave: u8,
    lives: u8,
    fire_cd: u8,
    rng: u32,
}

impl InvadersState {
    fn new(seed: u32, wave: u8) -> Self {
        Self {
            ship_x: (BOARD_W / 2 - 1) as i8,
            invaders: INV_ALL,
            fleet_x: 4,
            fleet_y: 3,
            fleet_dir: 1,
            fleet_tick: 0,
            shot: None,
            enemy_shot: None,
            ufo: None,
            wave,
            lives: 3,
            fire_cd: 0,
            rng: seed ^ 0x77b1_4091,
        }
    }

    fn move_ship_by(&mut self, delta: i8) {
        self.ship_x = (self.ship_x + delta).clamp(1, (BOARD_W - 4) as i8);
    }

    fn set_ship_ratio(&mut self, ratio: f32) {
        let target = (ratio.clamp(0.0, 1.0) * (BOARD_W - 4) as f32)
            .round()
            .clamp(1.0, (BOARD_W - 4) as f32);
        self.ship_x = target as i8;
    }

    fn fire(&mut self) {
        if self.shot.is_none() {
            self.shot = Some((self.ship_x + 1, (BOARD_H - 4) as i8));
            self.fire_cd = 7;
        }
    }

    fn tick(&mut self, score: &mut u16, over: &mut bool, fb: &mut TickFeedback) {
        // Gentle auto-fire so mobile one-handed play feels great!
        if self.fire_cd > 0 {
            self.fire_cd -= 1;
        } else if self.shot.is_none() {
            self.fire();
        }

        // Advance player laser.
        if let Some((sx, sy)) = self.shot {
            let ny = sy - 1;
            if ny <= 0 {
                self.shot = None;
            } else {
                // Check bonus UFO hit on row 1.
                if let Some((ux, _)) = self.ufo
                    && ny <= 2
                    && sx >= ux
                    && sx <= ux + 3
                {
                    self.ufo = None;
                    self.shot = None;
                    *score = score.saturating_add(30);
                    fb.milestone = true;
                } else {
                    // Check invader hit.
                    let mut hit = false;
                    for row in 0..INV_ROWS {
                        for col in 0..INV_COLS {
                            let bit = 1u32 << (row * INV_COLS + col);
                            if self.invaders & bit == 0 {
                                continue;
                            }
                            let ix = i32::from(self.fleet_x) + col * 4;
                            let iy = i32::from(self.fleet_y) + row * 3;
                            if i32::from(sx) >= ix
                                && i32::from(sx) <= ix + 2
                                && i32::from(ny) >= iy
                                && i32::from(ny) <= iy + 1
                            {
                                self.invaders &= !bit;
                                self.shot = None;
                                *score = score.saturating_add(10);
                                fb.scored = true;
                                hit = true;
                                break;
                            }
                        }
                        if hit {
                            break;
                        }
                    }
                    if !hit {
                        self.shot = Some((sx, ny));
                    }
                }
            }
        }

        // Wave cleared!
        if self.invaders == 0 {
            self.wave = self.wave.saturating_add(1);
            *score = score.saturating_add(40);
            self.invaders = INV_ALL;
            self.fleet_x = 4;
            self.fleet_y = 3;
            self.fleet_dir = 1;
            self.enemy_shot = None;
            fb.milestone = true;
            return;
        }

        // Bonus saucer UFO occasionally glides across row 1.
        if let Some((ux, dir)) = self.ufo {
            if self.fleet_tick.is_multiple_of(2) {
                let nx = ux + dir;
                if nx < -3 || i32::from(nx) >= BOARD_W {
                    self.ufo = None;
                } else {
                    self.ufo = Some((nx, dir));
                }
            }
        } else if next_rng(&mut self.rng).is_multiple_of(140) {
            self.ufo = Some((0, 1));
        }

        // Advance enemy shot.
        if let Some((ex, ey)) = self.enemy_shot {
            let ny = ey + 1;
            if i32::from(ny) >= BOARD_H - 1 {
                self.enemy_shot = None;
            } else if i32::from(ny) >= BOARD_H - 3 && ex >= self.ship_x && ex <= self.ship_x + 2 {
                self.enemy_shot = None;
                if self.lives > 1 {
                    self.lives -= 1;
                    fb.hurt = true;
                } else {
                    self.lives = 0;
                    *over = true;
                    fb.game_over = true;
                    return;
                }
            } else {
                self.enemy_shot = Some((ex, ny));
            }
        }

        // March fleet.
        self.fleet_tick = self.fleet_tick.wrapping_add(1);
        let cadence = 8u8.saturating_sub(self.wave.min(4));
        if self.fleet_tick.is_multiple_of(cadence) {
            let mut min_col = INV_COLS;
            let mut max_col = 0;
            let mut max_row = 0;
            for row in 0..INV_ROWS {
                for col in 0..INV_COLS {
                    if self.invaders & (1u32 << (row * INV_COLS + col)) != 0 {
                        min_col = min_col.min(col);
                        max_col = max_col.max(col);
                        max_row = max_row.max(row);
                    }
                }
            }
            let left_edge = i32::from(self.fleet_x) + min_col * 4;
            let right_edge = i32::from(self.fleet_x) + max_col * 4 + 2;
            if (self.fleet_dir > 0 && right_edge >= BOARD_W - 2)
                || (self.fleet_dir < 0 && left_edge <= 1)
            {
                self.fleet_dir = -self.fleet_dir;
                self.fleet_y += 1;
            } else {
                self.fleet_x += self.fleet_dir;
            }

            // Breach check.
            if i32::from(self.fleet_y) + max_row * 3 + 1 >= BOARD_H - 3 {
                *over = true;
                fb.game_over = true;
                return;
            }

            // Spawn enemy shot from a random living column.
            if self.enemy_shot.is_none() && next_rng(&mut self.rng).is_multiple_of(3) {
                let col = (next_rng(&mut self.rng) % INV_COLS as u32) as i32;
                for row in (0..INV_ROWS).rev() {
                    if self.invaders & (1u32 << (row * INV_COLS + col)) != 0 {
                        let ex = (i32::from(self.fleet_x) + col * 4 + 1) as i8;
                        let ey = (i32::from(self.fleet_y) + row * 3 + 2) as i8;
                        self.enemy_shot = Some((ex, ey));
                        break;
                    }
                }
            }
        }
    }

    fn draw(&self, emit: &mut impl FnMut(i32, i32, i32, i32, Ink)) {
        // Lives + wave indicator on row 0.
        for i in 0..i32::from(self.lives) {
            emit(1 + i * 2, 0, 1, 1, Ink::Success);
        }
        for i in 0..i32::from(self.wave).min(5) {
            emit(BOARD_W - 2 - i * 2, 0, 1, 1, Ink::Accent);
        }

        // Bonus UFO.
        if let Some((ux, _)) = self.ufo {
            let x = i32::from(ux).max(0);
            let w = (i32::from(ux) + 4).min(BOARD_W) - x;
            if w > 0 {
                emit(x, 1, w, 1, Ink::Warning);
            }
        }

        // Invader fleet.
        let legs = (self.fleet_tick / 4).is_multiple_of(2);
        for row in 0..INV_ROWS {
            let ink = match row {
                0 => Ink::Error,
                1 => Ink::Warning,
                _ => Ink::Accent,
            };
            for col in 0..INV_COLS {
                if self.invaders & (1u32 << (row * INV_COLS + col)) == 0 {
                    continue;
                }
                let ix = i32::from(self.fleet_x) + col * 4;
                let iy = i32::from(self.fleet_y) + row * 3;
                if iy + 1 < BOARD_H {
                    emit(ix, iy, 3, 1, ink);
                    if legs {
                        emit(ix, iy + 1, 1, 1, ink);
                        emit(ix + 2, iy + 1, 1, 1, ink);
                    } else {
                        emit(ix + 1, iy + 1, 1, 1, ink);
                    }
                }
            }
        }

        // Shots.
        if let Some((sx, sy)) = self.shot {
            emit(
                i32::from(sx),
                i32::from(sy),
                1,
                2.min(BOARD_H - i32::from(sy)),
                Ink::Fg,
            );
        }
        if let Some((ex, ey)) = self.enemy_shot {
            emit(i32::from(ex), i32::from(ey), 1, 1, Ink::Error);
        }

        // Player Ox ship.
        let sx = i32::from(self.ship_x);
        emit(sx + 1, BOARD_H - 3, 1, 1, Ink::Fg);
        emit(sx, BOARD_H - 2, 3, 1, Ink::Success);
        emit(0, BOARD_H - 1, BOARD_W, 1, Ink::Line);
    }
}

// ------------------------------------------------------------------- PocketGame

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Engine {
    Breakout(BreakoutState),
    Pong(PongState),
    OxJump(OxJumpState),
    Snake(SnakeState),
    Invaders(InvadersState),
}

/// Complete, self-contained state for one active Pocket Cabinet session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PocketGame {
    engine: Engine,
    score: u16,
    game_over: bool,
    paused: Option<PauseReason>,
    /// The best score when the first move was made. None until then.
    to_beat: Option<u16>,
    beaten: bool,
    new_best_flash: u8,
    /// How much of `CHEAT` has been entered on this pause.
    cheat: u8,
    golden: bool,
    seed: u32,
}

/// Entered in a paused Snake game, it turns the snake into a golden ox. Looks only.
const CHEAT: [GameInput; 8] = [
    GameInput::Up,
    GameInput::Up,
    GameInput::Down,
    GameInput::Down,
    GameInput::Left,
    GameInput::Right,
    GameInput::Left,
    GameInput::Right,
];

/// Ticks the NEW BEST badge plays for.
const NEW_BEST_TICKS: u8 = 20;

impl PocketGame {
    pub fn new(kind: CartridgeGame, seed: u32) -> Self {
        let engine = match kind {
            CartridgeGame::Breakout => Engine::Breakout(BreakoutState::new(1)),
            CartridgeGame::Pong => Engine::Pong(PongState::new()),
            CartridgeGame::OxJump => Engine::OxJump(OxJumpState::new(seed)),
            CartridgeGame::Snake => Engine::Snake(SnakeState::new(seed)),
            CartridgeGame::Invaders => Engine::Invaders(InvadersState::new(seed, 1)),
        };
        Self {
            engine,
            score: 0,
            game_over: false,
            paused: Some(PauseReason::Ready),
            to_beat: None,
            beaten: false,
            new_best_flash: 0,
            cheat: 0,
            golden: false,
            seed,
        }
    }

    pub const fn kind(&self) -> CartridgeGame {
        match self.engine {
            Engine::Breakout(_) => CartridgeGame::Breakout,
            Engine::Pong(_) => CartridgeGame::Pong,
            Engine::OxJump(_) => CartridgeGame::OxJump,
            Engine::Snake(_) => CartridgeGame::Snake,
            Engine::Invaders(_) => CartridgeGame::Invaders,
        }
    }

    pub const fn score(&self) -> u16 {
        self.score
    }

    pub const fn is_game_over(&self) -> bool {
        self.game_over
    }

    pub const fn pause_reason(&self) -> Option<PauseReason> {
        self.paused
    }

    pub const fn is_running(&self) -> bool {
        !self.game_over && self.paused.is_none()
    }

    /// The run beat an earlier best a moment ago, or beat it and is over.
    pub const fn new_best_active(&self) -> bool {
        self.new_best_flash > 0 || (self.beaten && self.game_over)
    }

    /// Frame of the badge for a new best: it plays while the game ticks and then holds still.
    pub const fn new_best_frame(&self) -> u8 {
        NEW_BEST_TICKS - self.new_best_flash
    }

    /// The cheat code was entered.
    pub const fn is_golden(&self) -> bool {
        self.golden
    }

    /// Whether a touch on the board plays, so a drag there should not scroll.
    pub fn takes_touch(&self) -> bool {
        self.is_running() || self.is_ready()
    }

    /// Opened and waiting for the first move.
    pub fn is_ready(&self) -> bool {
        !self.game_over && self.paused == Some(PauseReason::Ready)
    }

    /// The player made a first move in this run.
    pub const fn is_started(&self) -> bool {
        self.to_beat.is_some()
    }

    /// Paused in a way that lets the direction keys enter the cheat code.
    pub fn takes_cheat(&self) -> bool {
        !self.game_over
            && !self.golden
            && self.kind().uses_dpad()
            && matches!(
                self.paused,
                Some(PauseReason::Manual | PauseReason::Background)
            )
    }

    pub fn pause(&mut self, reason: PauseReason) {
        if !self.game_over {
            self.paused = Some(reason);
            self.cheat = 0;
        }
    }

    pub fn resume(&mut self) {
        self.paused = None;
    }

    pub fn toggle_pause(&mut self) {
        if self.game_over {
            self.restart();
        } else if self.paused.is_some() {
            self.paused = None;
        } else {
            self.pause(PauseReason::Manual);
        }
    }

    /// Play again at once: the player knows the game by now.
    pub fn restart(&mut self) {
        *self = Self {
            paused: None,
            golden: self.golden,
            ..Self::new(self.kind(), self.seed.wrapping_add(1))
        };
    }

    pub fn switch(&mut self, kind: CartridgeGame) {
        let next_seed = self.seed.wrapping_add(7);
        *self = Self::new(kind, next_seed);
    }

    /// Apply a discrete directional or action input.
    pub fn input(&mut self, input: GameInput) {
        if self.game_over {
            if matches!(input, GameInput::Action) {
                self.restart();
            }
            return;
        }
        if self.takes_cheat() && input != GameInput::Action {
            self.enter_cheat(input);
            return;
        }
        if self.paused == Some(PauseReason::Manual) && matches!(input, GameInput::Action) {
            self.paused = None;
            return;
        }
        if self.is_ready() {
            self.paused = None;
        }
        if self.paused.is_some() {
            return;
        }
        match (&mut self.engine, input) {
            (Engine::Breakout(s), GameInput::Left) => s.move_paddle_by(-3),
            (Engine::Breakout(s), GameInput::Right) => s.move_paddle_by(3),
            (Engine::Pong(s), GameInput::Up | GameInput::Left) => s.move_player_by(-2),
            (Engine::Pong(s), GameInput::Down | GameInput::Right) => s.move_player_by(2),
            (Engine::OxJump(s), GameInput::Action | GameInput::Up) => s.request_jump(),
            (Engine::Snake(s), GameInput::Up) => s.steer(Dir::Up),
            (Engine::Snake(s), GameInput::Down) => s.steer(Dir::Down),
            (Engine::Snake(s), GameInput::Left) => s.steer(Dir::Left),
            (Engine::Snake(s), GameInput::Right) => s.steer(Dir::Right),
            (Engine::Invaders(s), GameInput::Left) => s.move_ship_by(-2),
            (Engine::Invaders(s), GameInput::Right) => s.move_ship_by(2),
            (Engine::Invaders(s), GameInput::Action | GameInput::Up) => s.fire(),
            _ => {}
        }
    }

    fn enter_cheat(&mut self, input: GameInput) {
        if input == CHEAT[usize::from(self.cheat)] {
            self.cheat += 1;
        } else if !(input == GameInput::Up && self.cheat == 2) {
            // A third Up still leaves two Ups to go on from.
            self.cheat = u8::from(input == CHEAT[0]);
        }
        if usize::from(self.cheat) == CHEAT.len() {
            self.cheat = 0;
            self.golden = true;
        }
    }

    /// A touch drag across the board, in points. Returns true once it was long enough to
    /// steer, so the caller measures the next turn from there.
    pub fn swipe(&mut self, dx: f32, dy: f32) -> bool {
        const TURN: f32 = 18.;
        if dx.abs().max(dy.abs()) < TURN {
            return false;
        }
        self.input(match (dx.abs() >= dy.abs(), dx < 0., dy < 0.) {
            (true, true, _) => GameInput::Left,
            (true, false, _) => GameInput::Right,
            (false, _, true) => GameInput::Up,
            (false, _, false) => GameInput::Down,
        });
        true
    }

    /// Map a normalized pointer position (`0.0..=1.0` along X and Y inside the playfield).
    pub fn pointer(&mut self, x_ratio: f32, y_ratio: f32, tap: bool) {
        if tap && self.is_ready() {
            self.paused = None;
        }
        if self.game_over || self.paused.is_some() {
            return;
        }
        match &mut self.engine {
            Engine::Breakout(s) => s.set_paddle_ratio(x_ratio),
            Engine::Pong(s) => s.set_player_ratio(y_ratio),
            Engine::OxJump(s) => {
                if tap {
                    s.request_jump();
                }
            }
            Engine::Snake(s) => {
                if tap {
                    // Quadrant tap fallback if someone taps directly on the board.
                    let dx = x_ratio - 0.5;
                    let dy = y_ratio - 0.5;
                    if dx.abs() >= dy.abs() {
                        s.steer(if dx < 0.0 { Dir::Left } else { Dir::Right });
                    } else {
                        s.steer(if dy < 0.0 { Dir::Up } else { Dir::Down });
                    }
                }
            }
            Engine::Invaders(s) => {
                s.set_ship_ratio(x_ratio);
                if tap {
                    s.fire();
                }
            }
        }
    }

    /// Advance one retro frame, updating `best` scores and returning tactile events.
    pub fn tick(&mut self, best: &mut BestScores) -> TickFeedback {
        let mut fb = TickFeedback::default();
        self.new_best_flash = self.new_best_flash.saturating_sub(1);
        if !self.is_running() {
            return fb;
        }
        let kind = self.kind();
        let to_beat = *self.to_beat.get_or_insert(best.get(kind));
        match &mut self.engine {
            Engine::Breakout(s) => s.tick(&mut self.score, &mut self.game_over, &mut fb),
            Engine::Pong(s) => s.tick(&mut self.score, &mut self.game_over, &mut fb),
            Engine::OxJump(s) => s.tick(&mut self.score, &mut self.game_over, &mut fb),
            Engine::Snake(s) => s.tick(&mut self.score, &mut self.game_over, &mut fb),
            Engine::Invaders(s) => s.tick(&mut self.score, &mut self.game_over, &mut fb),
        }
        if best.record(kind, self.score) && to_beat > 0 && !self.beaten {
            self.beaten = true;
            self.new_best_flash = NEW_BEST_TICKS;
            fb.new_best = true;
            fb.milestone = true;
        }
        fb
    }

    /// Emit all visible pixel rectangles inside `(0..BOARD_W, 0..BOARD_H)`.
    pub fn draw(&self, emit: &mut impl FnMut(i32, i32, i32, i32, Ink)) {
        match &self.engine {
            Engine::Breakout(s) => s.draw(emit),
            Engine::Pong(s) => s.draw(emit),
            Engine::OxJump(s) => s.draw(self.score, emit),
            Engine::Snake(s) => s.draw(self.golden, emit),
            Engine::Invaders(s) => s.draw(emit),
        }
    }
}

/// Map a Thinking variant (`0..6`) to its matching playable cartridge.
pub const fn cartridge_for_thinking_variant(variant: u8) -> CartridgeGame {
    match variant % 6 {
        1 => CartridgeGame::Pong,
        4 => CartridgeGame::Breakout,
        5 => CartridgeGame::Snake,
        _ => CartridgeGame::OxJump,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A game past its first move.
    fn playing(kind: CartridgeGame, seed: u32) -> PocketGame {
        let mut game = PocketGame::new(kind, seed);
        game.resume();
        game
    }

    #[test]
    fn pocket_game_stays_under_256_bytes_on_the_stack() {
        let bytes = std::mem::size_of::<PocketGame>();
        assert!(
            bytes <= 256,
            "PocketGame grew to {bytes} bytes; keep it tiny (<= 256 B)"
        );
    }

    #[test]
    fn best_scores_encode_fits_ios_32_byte_preference_buffer() {
        let mut best = BestScores::default();
        for g in CartridgeGame::ALL {
            assert!(best.record(g, 12345));
        }
        let encoded = best.encode();
        assert!(
            encoded.len() < 32,
            "encoded best scores `{encoded}` ({} bytes) must fit < 32 bytes",
            encoded.len()
        );
        let parsed = BestScores::parse(&encoded);
        for g in CartridgeGame::ALL {
            assert_eq!(parsed.get(g), 9999);
        }
        assert_eq!(BestScores::parse("bad,data"), BestScores::default());
    }

    #[test]
    fn every_cartridge_draws_within_board_bounds_and_ticks_cleanly() {
        for kind in CartridgeGame::ALL {
            let mut game = playing(kind, 42);
            let mut best = BestScores::default();
            for step in 0..80 {
                if step % 7 == 0 {
                    game.input(GameInput::Right);
                } else if step % 11 == 0 {
                    game.input(GameInput::Action);
                }
                game.tick(&mut best);
                let mut rects = 0usize;
                game.draw(&mut |x, y, w, h, _| {
                    rects += 1;
                    assert!(
                        x >= 0 && y >= 0 && w > 0 && h > 0 && x + w <= BOARD_W && y + h <= BOARD_H,
                        "{kind:?} step {step}: rect ({x},{y},{w},{h}) outside {BOARD_W}x{BOARD_H}"
                    );
                });
                assert!(rects > 0 && rects <= 120, "{kind:?} emitted {rects} rects");
            }
        }
    }

    #[test]
    fn auto_pause_freezes_simulation_and_preserves_score() {
        let mut game = playing(CartridgeGame::OxJump, 7);
        let mut best = BestScores::default();
        for _ in 0..16 {
            game.tick(&mut best);
        }
        let score_before = game.score();
        assert!(score_before > 0);

        game.pause(PauseReason::NeedsApproval);
        assert_eq!(game.pause_reason(), Some(PauseReason::NeedsApproval));
        assert!(!game.is_running());

        for _ in 0..20 {
            let fb = game.tick(&mut best);
            assert_eq!(fb, TickFeedback::default());
        }
        assert_eq!(game.score(), score_before);

        game.resume();
        assert!(game.is_running());
        for _ in 0..8 {
            game.tick(&mut best);
        }
        assert!(game.score() > score_before);
    }

    #[test]
    fn snake_prevents_instant_180_degree_reversal() {
        let mut game = playing(CartridgeGame::Snake, 1);
        let mut best = BestScores::default();
        game.input(GameInput::Left); // moving Right initially
        game.tick(&mut best);
        assert!(!game.is_game_over());
    }

    #[test]
    fn thinking_variants_map_to_matching_playable_cartridges() {
        assert_eq!(cartridge_for_thinking_variant(1), CartridgeGame::Pong);
        assert_eq!(cartridge_for_thinking_variant(4), CartridgeGame::Breakout);
        assert_eq!(cartridge_for_thinking_variant(5), CartridgeGame::Snake);
        assert_eq!(cartridge_for_thinking_variant(0), CartridgeGame::OxJump);
    }

    #[test]
    fn a_new_game_waits_for_the_first_move_and_play_again_does_not() {
        let mut best = BestScores::default();
        for kind in CartridgeGame::ALL {
            let mut game = PocketGame::new(kind, 3);
            let opening = game;
            for _ in 0..200 {
                game.tick(&mut best);
            }
            // Moving the mouse across the board is not a start.
            game.pointer(0.9, 0.9, false);
            assert_eq!(game, opening, "{kind:?} started by itself");
            game.pointer(0.9, 0.5, true);
            assert!(game.is_running(), "{kind:?} ignored a tap");

            for input in [GameInput::Left, GameInput::Up, GameInput::Action] {
                let mut game = PocketGame::new(kind, 3);
                game.input(input);
                assert!(game.is_running(), "{kind:?} ignored {input:?}");
            }
            game.restart();
            assert!(game.is_running());
            game.switch(kind);
            assert_eq!(game.pause_reason(), Some(PauseReason::Ready));
        }
    }

    #[test]
    fn a_new_best_needs_an_earlier_one_and_is_announced_once() {
        let announced = |mut best: BestScores| {
            let mut game = playing(CartridgeGame::OxJump, 7);
            let mut count = 0;
            for _ in 0..4_000 {
                if game.tick(&mut best).new_best {
                    count += 1;
                }
                game.input(GameInput::Up);
                if game.is_game_over() {
                    break;
                }
            }
            assert!(game.is_game_over() && game.score() > 3);
            (count, game.new_best_active())
        };
        assert_eq!(announced(BestScores::default()), (0, false));
        let mut earlier = BestScores::default();
        earlier.record(CartridgeGame::OxJump, 2);
        assert_eq!(announced(earlier), (1, true));
    }

    #[test]
    fn swipes_steer_the_snake_and_a_short_one_does_nothing() {
        let mut game = PocketGame::new(CartridgeGame::Snake, 1);
        assert!(!game.swipe(4., -9.));
        assert!(!game.is_running());
        assert!(game.swipe(3., -30.));
        assert!(game.is_running());
        let Engine::Snake(snake) = game.engine else {
            unreachable!()
        };
        assert_eq!(snake.next_dir, Dir::Up);
    }

    #[test]
    fn the_cheat_code_works_only_in_a_paused_snake_game_and_changes_looks_only() {
        let enter = |game: &mut PocketGame| {
            for input in CHEAT {
                game.input(input);
            }
        };
        let mut snake = playing(CartridgeGame::Snake, 5);
        snake.pause(PauseReason::Manual);
        snake.input(GameInput::Up);
        assert!(
            snake.takes_cheat() && !snake.takes_touch(),
            "a drag scrolls"
        );
        let before = snake;
        enter(&mut snake);
        assert!(snake.is_golden() && !snake.is_running());
        assert_eq!((snake.engine, snake.score()), (before.engine, 0));
        snake.restart();
        assert!(snake.is_golden(), "Play again keeps the gold");
        snake.draw(&mut |x, y, w, h, _| {
            assert!(x >= 0 && y >= 0 && x + w <= BOARD_W && y + h <= BOARD_H);
        });

        let mut pong = playing(CartridgeGame::Pong, 5);
        pong.pause(PauseReason::Manual);
        enter(&mut pong);
        assert!(!pong.is_golden());
        let mut asked = playing(CartridgeGame::Snake, 5);
        asked.pause(PauseReason::NeedsApproval);
        enter(&mut asked);
        assert!(!asked.is_golden());
    }

    #[test]
    fn merged_best_scores_keep_the_higher_of_each_game() {
        let ours = BestScores::parse("9,0,30,4,1");
        let theirs = BestScores::parse("2,7,31,4,0");
        assert_eq!(ours.merge(theirs), BestScores::parse("9,7,31,4,1"));
    }
}
