//! The acts that are little games or processes with state: each one is a deterministic
//! simulation stepped once per tick. They run for as long as the scene lasts and reset only
//! through an event of their own (the snake crashes, a wave is cleared, a wall is rebuilt).
//! Every state is a few dozen bytes of plain integers.

use super::{Act, GRID, Ink, Pen, roll};

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Sim {
    /// The act is drawn from its tick alone.
    None,
    Snake(Snake),
    Invaders(Invaders),
    Breakout(Breakout),
    Pong(Pong),
    Tower(Tower),
    Lines(Lines),
    Progress(Progress),
    Race(Race),
    Checklist(Checklist),
}

impl Sim {
    pub(super) fn new(act: Act, rng: &mut u32) -> Self {
        match act {
            Act::Snake => Self::Snake(Snake::new(rng)),
            Act::Invaders => Self::Invaders(Invaders::new()),
            Act::Breakout => Self::Breakout(Breakout::new()),
            Act::Pong => Self::Pong(Pong::new(rng)),
            Act::Tower => Self::Tower(Tower::new()),
            Act::Notepad => Self::Lines(Lines::new(Style::Prose, rng)),
            Act::Coder => Self::Lines(Lines::new(Style::Code, rng)),
            Act::Prompt => Self::Lines(Lines::new(Style::Shell, rng)),
            Act::Progress => Self::Progress(Progress::default()),
            Act::Race => Self::Race(Race::new(rng)),
            Act::Checklist => Self::Checklist(Checklist::new(rng)),
            _ => Self::None,
        }
    }

    pub(super) fn step(&mut self, rng: &mut u32) {
        match self {
            Self::None => {}
            Self::Snake(s) => s.step(rng),
            Self::Invaders(s) => s.step(rng),
            Self::Breakout(s) => s.step(rng),
            Self::Pong(s) => s.step(rng),
            Self::Tower(s) => s.step(),
            Self::Lines(s) => s.step(rng),
            Self::Progress(s) => s.step(rng),
            Self::Race(s) => s.step(rng),
            Self::Checklist(s) => s.step(rng),
        }
    }

    /// Draw the state. False when the act has no simulation and is drawn from its tick.
    pub(super) fn draw(&self, r: &mut Pen<'_>) -> bool {
        match self {
            Self::None => return false,
            Self::Snake(s) => s.draw(r),
            Self::Invaders(s) => s.draw(r),
            Self::Breakout(s) => s.draw(r),
            Self::Pong(s) => s.draw(r),
            Self::Tower(s) => s.draw(r),
            Self::Lines(s) => s.draw(r),
            Self::Progress(s) => s.draw(r),
            Self::Race(s) => s.draw(r),
            Self::Checklist(s) => s.draw(r),
        }
        true
    }

    /// Whether the act may hand over now: not in the middle of a crash, a wave or a scroll.
    pub(super) fn at_rest(&self) -> bool {
        match self {
            Self::Snake(s) => s.dying == 0,
            Self::Invaders(s) => s.over == 0 && s.boom.2 == 0 && s.y0 >= 1,
            Self::Breakout(s) => s.refill == 0,
            Self::Pong(s) => s.serve == 0,
            Self::Tower(s) => s.shift == 0,
            Self::Progress(s) => s.shift == 0 && s.flash == 0,
            Self::Checklist(s) => s.shift == 0,
            Self::None | Self::Lines(_) | Self::Race(_) => true,
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Snake: a 10 by 4 board of two-by-two cells between two rails, wrapping at every edge.

const SNAKE_W: i32 = 10;
const SNAKE_H: i32 = 4;
const SNAKE_CELLS: u32 = (SNAKE_W * SNAKE_H) as u32;
const SNAKE_RING: usize = 16;
/// At this length the snake sheds its tail back down while it keeps moving.
const SNAKE_SHED_AT: u8 = 12;
const DIRS: [(i32, i32); 4] = [(1, 0), (0, 1), (-1, 0), (0, -1)];

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Snake {
    /// Board cells, a ring whose newest entry is the head.
    body: [u8; SNAKE_RING],
    head: u8,
    len: u8,
    food: u8,
    dir: u8,
    /// Ticks left of the crash flash before a new snake starts.
    dying: u8,
    /// Segments still to shed after a high score.
    shed: u8,
}

fn snake_xy(cell: u8) -> (i32, i32) {
    (i32::from(cell) % SNAKE_W, i32::from(cell) / SNAKE_W)
}

fn snake_next(cell: u8, dir: u8) -> u8 {
    let (x, y) = snake_xy(cell);
    let (dx, dy) = DIRS[usize::from(dir % 4)];
    ((y + dy).rem_euclid(SNAKE_H) * SNAKE_W + (x + dx).rem_euclid(SNAKE_W)) as u8
}

/// Steps between two cells on the wrapping board.
fn snake_distance(a: u8, b: u8) -> i32 {
    let ((ax, ay), (bx, by)) = (snake_xy(a), snake_xy(b));
    let dx = (ax - bx).abs();
    let dy = (ay - by).abs();
    dx.min(SNAKE_W - dx) + dy.min(SNAKE_H - dy)
}

impl Snake {
    fn new(rng: &mut u32) -> Self {
        let row = roll(rng, SNAKE_H as u32) as i32;
        let col = roll(rng, SNAKE_W as u32) as i32;
        let mut body = [0; SNAKE_RING];
        for (i, cell) in body.iter_mut().take(3).enumerate() {
            *cell = (row * SNAKE_W + (col + i as i32) % SNAKE_W) as u8;
        }
        let mut snake = Self {
            body,
            head: 2,
            len: 3,
            food: 0,
            dir: 0,
            dying: 0,
            shed: 0,
        };
        snake.place_food(rng);
        snake
    }

    /// Segment `i` counted from the head.
    fn segment(&self, i: u8) -> u8 {
        self.body[(usize::from(self.head) + SNAKE_RING - usize::from(i)) % SNAKE_RING]
    }

    fn covers(&self, cell: u8, segments: u8) -> bool {
        (0..segments).any(|i| self.segment(i) == cell)
    }

    fn place_food(&mut self, rng: &mut u32) {
        let start = roll(rng, SNAKE_CELLS);
        for k in 0..SNAKE_CELLS {
            let cell = ((start + k) % SNAKE_CELLS) as u8;
            if !self.covers(cell, self.len) {
                self.food = cell;
                return;
            }
        }
    }

    pub(super) fn step(&mut self, rng: &mut u32) {
        if self.dying > 0 {
            self.dying -= 1;
            if self.dying == 0 {
                *self = Self::new(rng);
            }
            return;
        }
        let head = self.segment(0);
        // Head for the food like a player would, with the odd detour, never into itself.
        // The tail moves out of the way this tick, so its cell is free.
        let wander = roll(rng, 10) == 0;
        let first = roll(rng, 4) as u8;
        let mut best: Option<(u8, u8, i32)> = None;
        for k in 0..4 {
            let dir = (first + k) % 4;
            if dir == (self.dir + 2) % 4 {
                continue;
            }
            let next = snake_next(head, dir);
            if self.covers(next, self.len - 1) {
                continue;
            }
            let score = if wander {
                0
            } else {
                snake_distance(next, self.food)
            };
            if best.is_none_or(|(_, _, s)| score < s) {
                best = Some((dir, next, score));
            }
        }
        let Some((dir, next, _)) = best else {
            self.dying = 10;
            return;
        };
        self.dir = dir;
        self.head = ((usize::from(self.head) + 1) % SNAKE_RING) as u8;
        self.body[usize::from(self.head)] = next;
        if next == self.food {
            self.len = (self.len + 1).min(SNAKE_RING as u8);
            if self.len >= SNAKE_SHED_AT {
                self.shed = self.len - 4;
            }
            self.place_food(rng);
        } else if self.shed > 0 {
            self.shed -= 1;
            self.len -= 1;
        }
    }

    fn draw(&self, r: &mut Pen<'_>) {
        r(0, 1, GRID.0, 1, Ink::Line);
        r(0, 10, GRID.0, 1, Ink::Line);
        let at = |cell: u8| {
            let (x, y) = snake_xy(cell);
            (x * 2, 2 + y * 2)
        };
        let (fx, fy) = at(self.food);
        r(
            fx,
            fy,
            2,
            2,
            if self.shed > 0 {
                Ink::Success
            } else {
                Ink::Warning
            },
        );
        for i in (0..self.len).rev() {
            let (x, y) = at(self.segment(i));
            let ink = if self.dying > 0 {
                if self.dying.is_multiple_of(2) {
                    Ink::Error
                } else {
                    Ink::Line
                }
            } else if i == 0 {
                Ink::Fg
            } else if i % 2 == 1 {
                Ink::Success
            } else {
                Ink::Accent
            };
            r(x, y, 2, 2, ink);
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Invaders: two rows of four march and step down; the ship lines up under them and fires.

const WAVE_TOP: i8 = 1;
const WAVE_ENTRY: i8 = -5;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Invaders {
    /// One bit per invader, row-major, four per row.
    alive: u8,
    x0: i8,
    y0: i8,
    dir: i8,
    march: u8,
    ship: i8,
    /// The ship's shot and the invaders' bomb; a negative y means none.
    shot: (i8, i8),
    bomb: (i8, i8),
    /// Where an invader exploded, and for how many more ticks.
    boom: (i8, i8, u8),
    /// Ticks left of the ship's hit flash.
    hit: u8,
    /// Ticks left of the flash after the invaders reached the ground.
    over: u8,
}

impl Invaders {
    fn new() -> Self {
        Self {
            alive: 0xff,
            x0: 3,
            y0: WAVE_ENTRY,
            dir: 1,
            march: 0,
            ship: 8,
            shot: (0, -1),
            bomb: (0, -1),
            boom: (0, 0, 0),
            hit: 0,
            over: 0,
        }
    }

    fn invader(&self, i: u8) -> (i8, i8) {
        (self.x0 + (i % 4) as i8 * 4, self.y0 + (i / 4) as i8 * 3)
    }

    fn living(&self) -> impl Iterator<Item = u8> + '_ {
        (0..8).filter(|i| self.alive & (1 << i) != 0)
    }

    fn new_wave(&mut self) {
        self.alive = 0xff;
        self.x0 = 3;
        self.y0 = WAVE_ENTRY;
        self.dir = 1;
        self.shot.1 = -1;
        self.bomb.1 = -1;
    }

    pub(super) fn step(&mut self, rng: &mut u32) {
        self.march = self.march.wrapping_add(1);
        self.boom.2 = self.boom.2.saturating_sub(1);
        self.hit = self.hit.saturating_sub(1);
        if self.over > 0 {
            self.over -= 1;
            if self.over == 0 {
                self.new_wave();
            }
            return;
        }
        if self.alive == 0 {
            if self.boom.2 == 0 {
                self.new_wave();
            }
            return;
        }
        let entering = self.y0 < WAVE_TOP;
        if entering {
            if self.march.is_multiple_of(2) {
                self.y0 += 1;
            }
        } else if self.march.is_multiple_of(3) {
            let cols = self.living().map(|i| i % 4);
            let (left, right) = cols.fold((3, 0), |(l, r), c| (l.min(c), r.max(c)));
            let left = self.x0 + left as i8 * 4;
            let right = self.x0 + right as i8 * 4 + 3;
            if (self.dir > 0 && right >= GRID.0 as i8) || (self.dir < 0 && left <= 0) {
                self.y0 += 1;
                self.dir = -self.dir;
            } else {
                self.x0 += self.dir;
            }
        }
        let bottom = self.living().map(|i| self.invader(i).1 + 1).max();
        if bottom.is_some_and(|y| y >= 8) {
            // They landed: the formation flashes, then a new wave flies in.
            self.over = 12;
            self.hit = 12;
            return;
        }
        // The ship lines up under the lowest invader nearest to it and fires when aligned.
        let center = self.ship + 1;
        let target = self
            .living()
            .map(|i| self.invader(i))
            .max_by_key(|&(x, y)| (y, -(x + 1 - center).abs()))
            .map(|(x, _)| x + 1);
        if let Some(target) = target.filter(|_| self.hit == 0) {
            self.ship = (self.ship + (target - center).signum()).clamp(0, GRID.0 as i8 - 3);
            // Mostly a clean shot when lined up; sometimes a hasty one a column early.
            let off = (target - (self.ship + 1)).abs();
            if !entering && self.shot.1 < 0 && (off == 0 || (off == 1 && roll(rng, 5) == 0)) {
                self.shot = (self.ship + 1, 8);
            }
        }
        for _ in 0..2 {
            if self.shot.1 < 0 {
                break;
            }
            self.shot.1 -= 1;
            let (sx, sy) = self.shot;
            let struck = self.living().find(|&i| {
                let (x, y) = self.invader(i);
                (x..x + 3).contains(&sx) && (y..y + 2).contains(&sy)
            });
            if let Some(i) = struck {
                let (x, y) = self.invader(i);
                self.alive &= !(1 << i);
                self.boom = (x, y, 3);
                self.shot.1 = -1;
            }
        }
        if self.bomb.1 >= 0 {
            self.bomb.1 += 1;
            let (bx, by) = self.bomb;
            if by >= 9 && (self.ship..self.ship + 3).contains(&bx) && self.hit == 0 {
                self.hit = 6;
                self.bomb.1 = -1;
            } else if by > 10 {
                self.bomb.1 = -1;
            }
        } else if !entering && roll(rng, 16) == 0 {
            let count = self.alive.count_ones();
            let pick = roll(rng, count) as usize;
            let from = self.living().nth(pick).map(|i| self.invader(i));
            if let Some((x, y)) = from {
                self.bomb = (x + 1, y + 2);
            }
        }
    }

    fn draw(&self, r: &mut Pen<'_>) {
        let step = (self.march / 3).is_multiple_of(2);
        for i in self.living() {
            let (x, y) = self.invader(i);
            let (x, y) = (i32::from(x), i32::from(y));
            let ink = if self.over % 2 == 1 {
                Ink::Error
            } else if i < 4 {
                Ink::Success
            } else {
                Ink::Accent
            };
            r(x, y, 3, 1, ink);
            if step {
                r(x, y + 1, 1, 1, ink);
                r(x + 2, y + 1, 1, 1, ink);
            } else {
                r(x + 1, y + 1, 1, 1, ink);
            }
        }
        if self.boom.2 > 0 {
            let (x, y) = (i32::from(self.boom.0), i32::from(self.boom.1));
            let spread = 3 - i32::from(self.boom.2);
            r(x, y, 3, 1, Ink::Warning);
            r(x - spread, y + 1, 1, 1, Ink::Warning);
            r(x + 2 + spread, y + 1, 1, 1, Ink::Warning);
        }
        if self.shot.1 >= 0 {
            r(
                i32::from(self.shot.0),
                i32::from(self.shot.1),
                1,
                2,
                Ink::Warning,
            );
        }
        if self.bomb.1 >= 0 {
            r(
                i32::from(self.bomb.0),
                i32::from(self.bomb.1),
                1,
                1,
                Ink::Error,
            );
        }
        let ink = if self.hit % 2 == 1 {
            Ink::Error
        } else {
            Ink::Fg
        };
        let ship = i32::from(self.ship);
        r(ship, 10, 3, 1, ink);
        r(ship + 1, 9, 1, 1, ink);
    }
}

// ---------------------------------------------------------------------------------------------
// Breakout: two rows of five bricks, a paddle that follows the ball, a wall rebuilt when clear.

const BRICKS: u16 = 0x3ff;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Breakout {
    bricks: u16,
    bx: i8,
    by: i8,
    vx: i8,
    vy: i8,
    paddle: i8,
    /// Ticks the ball rests on the paddle before the next serve.
    serve: u8,
    /// Bricks still to lay in a new wall, one per tick.
    refill: u8,
}

fn brick_at(bricks: u16, x: i8, y: i8) -> Option<u8> {
    if !(1..=2).contains(&y) || x < 1 || (x - 1) % 4 == 3 {
        return None;
    }
    let i = (y - 1) as u8 * 5 + ((x - 1) / 4) as u8;
    (i < 10 && bricks & (1 << i) != 0).then_some(i)
}

impl Breakout {
    fn new() -> Self {
        Self {
            bricks: BRICKS,
            bx: 10,
            by: 8,
            vx: 1,
            vy: -1,
            paddle: 8,
            serve: 4,
            refill: 0,
        }
    }

    /// The direction that sends a ball leaving the paddle at column `x` toward the nearest
    /// standing brick: straight up, or diagonally. Now and then a wild shot instead.
    fn aim(&self, x: i8, rng: &mut u32) -> i8 {
        if roll(rng, 5) == 0 {
            return roll(rng, 3) as i8 - 1;
        }
        let target = (0..10u8)
            .filter(|i| self.bricks & (1 << i) != 0)
            .map(|i| (2 + (i % 5) as i8 * 4, 1 + (i / 5) as i8))
            .min_by_key(|&(bx, by)| ((bx - x).abs(), -by));
        let Some((bx, by)) = target else {
            return roll(rng, 3) as i8 - 1;
        };
        let rise = 8 - by;
        [-1, 0, 1]
            .into_iter()
            .min_by_key(|vx| (x + vx * rise - bx).abs())
            .unwrap_or(0)
    }

    pub(super) fn step(&mut self, rng: &mut u32) {
        if self.refill > 0 {
            self.refill -= 1;
            self.bricks |= 1 << (9 - self.refill);
        }
        if self.serve > 0 {
            self.serve -= 1;
            self.paddle += (8 - self.paddle).signum();
            self.bx = self.paddle + 2;
            self.by = 8;
            if self.serve == 0 {
                self.vy = -1;
                self.vx = self.aim(self.bx, rng);
            }
            return;
        }
        // The paddle chases the ball on its way down, and now and then is a step late.
        if self.vy > 0 && roll(rng, 14) != 0 {
            let aim = self.bx + self.vx - 2;
            self.paddle = (self.paddle + (aim - self.paddle).signum()).clamp(0, 16);
        }
        let mut nx = self.bx + self.vx;
        if !(0..GRID.0 as i8).contains(&nx) {
            self.vx = -self.vx;
            nx = self.bx + self.vx;
        }
        let mut ny = self.by + self.vy;
        if ny < 0 {
            self.vy = 1;
            ny = self.by + 1;
        }
        if let Some(i) = brick_at(self.bricks, nx, ny) {
            self.bricks &= !(1 << i);
            self.vy = -self.vy;
            ny = self.by;
        } else if ny == 9 && self.vy > 0 && (self.paddle..self.paddle + 4).contains(&nx) {
            // Like a player, angle the return at the nearest brick still standing.
            self.vy = -1;
            self.vx = self.aim(nx, rng);
            ny = self.by;
        }
        self.bx = nx;
        self.by = ny;
        if self.by > 10 {
            self.serve = 6;
        }
        if self.bricks == 0 && self.refill == 0 {
            self.refill = 10;
            self.serve = 14;
        }
    }

    fn draw(&self, r: &mut Pen<'_>) {
        for i in 0..10 {
            if self.bricks & (1 << i) != 0 {
                let (row, col) = ((i / 5), (i % 5));
                let ink = if (row + col) % 2 == 0 {
                    Ink::Accent
                } else {
                    Ink::Success
                };
                r(1 + col * 4, 1 + row, 3, 1, ink);
            }
        }
        r(i32::from(self.paddle), 9, 4, 1, Ink::Fg);
        if self.by <= 10 {
            r(i32::from(self.bx), i32::from(self.by), 1, 1, Ink::Warning);
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Pong: paddles that track the ball, a miss now and then, and a serve from the middle.

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Pong {
    bx: i8,
    by: i8,
    vx: i8,
    vy: i8,
    left: i8,
    right: i8,
    serve: u8,
    score: [u8; 2],
    /// The receiving paddle dawdles this rally.
    lazy: bool,
}

impl Pong {
    fn new(rng: &mut u32) -> Self {
        Self {
            bx: 10,
            by: roll(rng, 9) as i8 + 1,
            vx: if roll(rng, 2) == 0 { -1 } else { 1 },
            vy: 1,
            left: 4,
            right: 4,
            serve: 3,
            score: [0; 2],
            lazy: false,
        }
    }

    pub(super) fn step(&mut self, rng: &mut u32) {
        if self.serve > 0 {
            self.serve -= 1;
            self.left += (4 - self.left).signum();
            self.right += (4 - self.right).signum();
            return;
        }
        let toward = self.by + self.vy - 1;
        let (chaser, idle) = if self.vx < 0 {
            (&mut self.left, &mut self.right)
        } else {
            (&mut self.right, &mut self.left)
        };
        if !self.lazy || self.bx % 2 == 0 {
            *chaser = (*chaser + (toward - *chaser).signum()).clamp(0, 8);
        }
        *idle += (4 - *idle).signum();
        let mut ny = self.by + self.vy;
        if !(0..=10).contains(&ny) {
            self.vy = -self.vy;
            ny = self.by + self.vy;
        }
        let nx = self.bx + self.vx;
        let paddle = match nx {
            1 => Some(self.left),
            18 => Some(self.right),
            _ => None,
        };
        if paddle.is_some_and(|p| (p..p + 3).contains(&ny)) {
            self.vx = -self.vx;
            if roll(rng, 3) == 0 {
                self.vy = -self.vy;
            }
            self.lazy = roll(rng, 5) == 0;
            self.by = ny;
            return;
        }
        self.bx = nx;
        self.by = ny;
        if !(0..GRID.0 as i8).contains(&self.bx) {
            let winner = usize::from(self.bx < 0);
            self.score[winner] = (self.score[winner] + 1) % 4;
            self.bx = 10;
            self.by = roll(rng, 9) as i8 + 1;
            self.vx = if winner == 0 { 1 } else { -1 };
            self.lazy = false;
            self.serve = 5;
        }
    }

    fn draw(&self, r: &mut Pen<'_>) {
        for i in 0..5 {
            r(10, 1 + i * 2, 1, 1, Ink::Line);
        }
        for k in 0..i32::from(self.score[0]) {
            r(7 - k * 2, 0, 1, 1, Ink::Accent);
        }
        for k in 0..i32::from(self.score[1]) {
            r(13 + k * 2, 0, 1, 1, Ink::Accent);
        }
        r(1, i32::from(self.left), 1, 3, Ink::Fg);
        r(18, i32::from(self.right), 1, 3, Ink::Fg);
        if self.serve == 0 || self.serve % 2 == 1 {
            r(i32::from(self.bx), i32::from(self.by), 1, 1, Ink::Warning);
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Tower: bricks fall into staggered rows; once the tower fills the view it scrolls with it.

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Tower {
    /// Rows completed.
    built: u32,
    /// Bricks laid in the row being built.
    filled: u8,
    /// Top of the falling brick.
    fall: i8,
    /// Rows still sliding down after a row was completed, in cells.
    shift: i8,
}

impl Tower {
    fn new() -> Self {
        Self {
            built: 0,
            filled: 0,
            fall: -2,
            shift: 0,
        }
    }

    /// Top of the row being built.
    fn top(&self) -> i32 {
        8 - 3 * self.built.min(2) as i32 + i32::from(self.shift)
    }

    fn slot(row: u32, i: u8) -> i32 {
        1 + i32::from(i) * 6 + (row % 2) as i32 * 3
    }

    pub(super) fn step(&mut self) {
        if self.shift < 0 {
            self.shift += 1;
            return;
        }
        if i32::from(self.fall) >= self.top() {
            self.filled += 1;
            self.fall = -3;
            if self.filled == 3 {
                self.filled = 0;
                self.built = self.built.saturating_add(1);
                if self.built > 2 {
                    self.shift = -3;
                }
            }
            return;
        }
        self.fall += 1;
    }

    fn draw(&self, r: &mut Pen<'_>) {
        let top = self.top();
        let ground = top + 3 * self.built.min(4) as i32 + 2;
        r(0, ground, GRID.0, 1, Ink::Line);
        for j in 1..=self.built.min(3) {
            let row = self.built - j;
            let ink = if j == 1 { Ink::Accent } else { Ink::Line };
            for i in 0..3 {
                r(Self::slot(row, i), top + 3 * j as i32, 4, 2, ink);
            }
        }
        for i in 0..self.filled {
            r(Self::slot(self.built, i), top, 4, 2, Ink::Accent);
        }
        if self.shift == 0 {
            let x = Self::slot(self.built, self.filled);
            r(x, i32::from(self.fall), 4, 2, Ink::Warning);
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Lines: a notepad, a code editor or a shell, typed a cell per tick and scrolled a line at a time.

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Style {
    Prose,
    Code,
    Shell,
}

/// What a shell line is.
const PROMPT: u8 = 0;
const OUTPUT: u8 = 1;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Lines {
    style: Style,
    /// The four visible lines, oldest first: length, indent and kind.
    len: [u8; 4],
    indent: [u8; 4],
    kind: [u8; 4],
    /// Cells typed on the last line.
    typed: u8,
    wait: u8,
    /// Output lines still to print after a command.
    output: u8,
    blink: bool,
}

impl Lines {
    fn new(style: Style, rng: &mut u32) -> Self {
        let mut lines = Self {
            style,
            len: [0; 4],
            indent: [0; 4],
            kind: [OUTPUT; 4],
            typed: 0,
            wait: 0,
            output: 0,
            blink: false,
        };
        for _ in 0..4 {
            lines.push(rng);
            lines.typed = lines.len[3];
        }
        lines.push(rng);
        lines
    }

    fn widest(&self) -> u8 {
        match self.style {
            Style::Prose => 12,
            Style::Code => 12,
            Style::Shell => 10,
        }
    }

    /// Scroll up a line and start the next one.
    fn push(&mut self, rng: &mut u32) {
        self.len.copy_within(1.., 0);
        self.indent.copy_within(1.., 0);
        self.kind.copy_within(1.., 0);
        self.typed = 0;
        let (len, indent, kind) = match self.style {
            Style::Prose => {
                let short = roll(rng, 5) == 0;
                let len = if short {
                    3 + roll(rng, 4)
                } else {
                    9 + roll(rng, 4)
                };
                (len as u8, 0, 0)
            }
            Style::Code => {
                let before = self.indent[2];
                let indent = match roll(rng, 4) {
                    0 => before.saturating_sub(2),
                    1 if before < 4 => before + 2,
                    _ => before,
                };
                let len = 2 + roll(rng, u32::from(self.widest() - indent - 2));
                (len as u8, indent, roll(rng, 3) as u8)
            }
            Style::Shell if self.output > 0 => {
                self.output -= 1;
                self.typed = u8::MAX;
                (4 + roll(rng, 9) as u8, 0, OUTPUT)
            }
            Style::Shell => {
                self.output = 1 + roll(rng, 3) as u8;
                (3 + roll(rng, 6) as u8, 0, PROMPT)
            }
        };
        self.len[3] = len;
        self.indent[3] = indent;
        self.kind[3] = kind;
        self.typed = self.typed.min(len);
    }

    pub(super) fn step(&mut self, rng: &mut u32) {
        self.blink = !self.blink;
        if self.wait > 0 {
            self.wait -= 1;
            return;
        }
        if self.typed < self.len[3] {
            self.typed += 1;
            if self.typed == self.len[3] {
                self.wait = if self.style == Style::Shell { 3 } else { 1 };
            }
            return;
        }
        self.push(rng);
        if self.typed == self.len[3] {
            self.wait = 1;
        }
    }

    fn draw(&self, r: &mut Pen<'_>) {
        match self.style {
            Style::Prose => {
                r(2, 0, 16, 11, Ink::Fg);
                r(4, 0, 1, 11, Ink::Error);
            }
            Style::Code => {
                r(1, 0, 18, 11, Ink::Accent);
                r(2, 1, 16, 9, Ink::Panel);
            }
            Style::Shell => {
                r(1, 0, 18, 10, Ink::Accent);
                r(2, 1, 16, 8, Ink::Panel);
                r(7, 10, 6, 1, Ink::Line);
            }
        }
        let mut cursor = (0, 0);
        for row in 0..4 {
            let y = 2 + row as i32 * 2;
            let shown = if row == 3 { self.typed } else { self.len[row] };
            let (x, ink) = match self.style {
                Style::Prose => (6, Ink::Line),
                Style::Code => {
                    r(3, y, 1, 1, Ink::Line);
                    let ink = [Ink::Fg, Ink::Accent, Ink::Success][usize::from(self.kind[row])];
                    (5 + i32::from(self.indent[row]), ink)
                }
                Style::Shell if self.kind[row] == PROMPT => {
                    r(3, y, 1, 1, Ink::Success);
                    (5, Ink::Fg)
                }
                Style::Shell => (3, Ink::Line),
            };
            if shown > 0 {
                r(x, y, i32::from(shown), 1, ink);
            }
            cursor = (x + i32::from(shown), y);
        }
        if self.blink || self.typed < self.len[3] {
            r(cursor.0, cursor.1, 1, 1, Ink::Warning);
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Progress: a bar that fills unevenly; a full bar flashes and scrolls up for the next one.

const BAR: u8 = 14;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct Progress {
    fill: u8,
    flash: u8,
    /// Cells left to scroll up after a bar finished.
    shift: u8,
    finished: u32,
    spin: u8,
}

impl Progress {
    pub(super) fn step(&mut self, rng: &mut u32) {
        self.spin = (self.spin + 1) % 4;
        if self.flash > 0 {
            self.flash -= 1;
            if self.flash == 0 {
                self.shift = 5;
            }
            return;
        }
        if self.shift > 0 {
            self.shift -= 1;
            if self.shift == 0 {
                self.fill = 0;
                self.finished = self.finished.saturating_add(1);
            }
            return;
        }
        self.fill = (self.fill + [0, 1, 1, 2][roll(rng, 4) as usize]).min(BAR);
        if self.fill == BAR {
            self.flash = 4;
        }
    }

    fn bar(r: &mut Pen<'_>, y: i32, fill: u8, ink: Ink) {
        r(2, y, 16, 3, Ink::Line);
        r(3, y + 1, 14, 1, Ink::Panel);
        if fill > 0 {
            r(3, y + 1, i32::from(fill), 1, ink);
        }
    }

    fn draw(&self, r: &mut Pen<'_>) {
        let up = if self.shift > 0 {
            5 - i32::from(self.shift)
        } else {
            0
        };
        if self.finished > 0 {
            Self::bar(r, 1 - up, BAR, Ink::Success);
        }
        let ink = match self.flash {
            0 if self.shift > 0 => Ink::Success,
            0 => Ink::Accent,
            f if f % 2 == 0 => Ink::Fg,
            _ => Ink::Success,
        };
        Self::bar(r, 6 - up, self.fill, ink);
        if self.shift > 0 {
            Self::bar(r, 11 - up, 0, Ink::Accent);
        } else if self.flash == 0 {
            let (dx, dy) = [(0, 0), (1, 0), (1, 1), (0, 1)][usize::from(self.spin)];
            r(18 + dx, 6 + dy, 1, 1, Ink::Warning);
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Race: three cars jostle for the lead while the road scrolls; a finish line comes by now and
// then and the leader flashes.

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Race {
    cars: [i8; 3],
    road: u8,
    /// The finish line's column, or below -2 when it is not on screen.
    flag: i8,
    /// Ticks until the next finish line.
    gap: u8,
    /// The lane that crossed first, and for how many more ticks it flashes.
    winner: (u8, u8),
}

impl Race {
    fn new(rng: &mut u32) -> Self {
        Self {
            cars: [
                4 + roll(rng, 4) as i8,
                4 + roll(rng, 4) as i8,
                4 + roll(rng, 4) as i8,
            ],
            road: 0,
            flag: -3,
            gap: 24,
            winner: (0, 0),
        }
    }

    pub(super) fn step(&mut self, rng: &mut u32) {
        self.road = self.road.wrapping_add(1);
        for car in &mut self.cars {
            *car = (*car
                + match roll(rng, 6) {
                    0 => -1,
                    5 => 1,
                    _ => 0,
                })
            .clamp(2, 13);
        }
        self.winner.1 = self.winner.1.saturating_sub(1);
        if self.flag >= -2 {
            self.flag -= 1;
            let (lane, lead) = self
                .cars
                .iter()
                .enumerate()
                .max_by_key(|(_, x)| **x)
                .map(|(i, x)| (i as u8, *x))
                .unwrap_or_default();
            if self.flag == lead + 4 {
                self.winner = (lane, 10);
            }
        } else if self.gap == 0 {
            self.flag = GRID.0 as i8;
            self.gap = 40 + roll(rng, 40) as u8;
        } else {
            self.gap -= 1;
        }
    }

    fn draw(&self, r: &mut Pen<'_>) {
        let offset = i32::from(self.road % 5);
        for y in [4, 7] {
            for k in 0..5 {
                r(k * 5 - offset, y, 2, 1, Ink::Line);
            }
        }
        if self.flag >= -2 {
            let x = i32::from(self.flag);
            for row in 0..6 {
                for col in 0..2 {
                    let ink = if (row + col) % 2 == 0 {
                        Ink::Fg
                    } else {
                        Ink::Line
                    };
                    r(x + col, row * 2, 1, 2, ink);
                }
            }
        }
        for (lane, x) in self.cars.iter().enumerate() {
            let y = 2 + lane as i32 * 3;
            let flashing = self.winner.1 > 0 && usize::from(self.winner.0) == lane;
            let ink = if flashing && self.winner.1 % 2 == 1 {
                Ink::Fg
            } else {
                [Ink::Accent, Ink::Success, Ink::Warning][lane]
            };
            let x = i32::from(*x);
            r(x, y, 4, 1, ink);
            r(x + 1, y - 1, 2, 1, ink);
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Checklist: tests run one at a time, a lamp blinks while each runs, and the list scrolls up.

const PASS: u8 = 1;
const FAIL: u8 = 2;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Checklist {
    /// Visible rows, oldest first: status (running, pass, fail) and name length.
    status: [u8; 4],
    name: [u8; 4],
    /// Ticks the newest test still runs, then ticks it is shown before the list moves on.
    running: u8,
    hold: u8,
    /// Cells the list still has to scroll up.
    shift: u8,
    blink: bool,
}

impl Checklist {
    fn new(rng: &mut u32) -> Self {
        let mut list = Self {
            status: [PASS; 4],
            name: [0; 4],
            running: 0,
            hold: 0,
            shift: 0,
            blink: false,
        };
        for name in &mut list.name {
            *name = 4 + roll(rng, 9) as u8;
        }
        list.running = 3 + roll(rng, 6) as u8;
        list.status[3] = 0;
        list
    }

    pub(super) fn step(&mut self, rng: &mut u32) {
        self.blink = !self.blink;
        if self.shift > 0 {
            self.shift -= 1;
            return;
        }
        if self.running > 0 {
            self.running -= 1;
            if self.running == 0 {
                self.status[3] = if roll(rng, 12) == 0 { FAIL } else { PASS };
                self.hold = 2;
            }
            return;
        }
        if self.hold > 0 {
            self.hold -= 1;
            return;
        }
        self.status.copy_within(1.., 0);
        self.name.copy_within(1.., 0);
        self.status[3] = 0;
        self.name[3] = 4 + roll(rng, 9) as u8;
        self.running = 3 + roll(rng, 6) as u8;
        self.shift = 3;
    }

    fn draw(&self, r: &mut Pen<'_>) {
        for row in 0..4 {
            let y = row as i32 * 3 + i32::from(self.shift) - 1;
            let lamp = match self.status[row] {
                PASS => Ink::Success,
                FAIL => Ink::Error,
                _ if self.blink => Ink::Warning,
                _ => Ink::Line,
            };
            r(2, y, 2, 2, lamp);
            r(6, y, i32::from(self.name[row]), 1, Ink::Line);
            r(6, y + 1, i32::from(self.name[row]) / 2, 1, Ink::Line);
        }
    }
}

/// Read-only views for the tests in `activity::tests`.
#[cfg(test)]
impl Snake {
    /// Board cells from head to tail, and whether the crash flash is playing.
    pub(super) fn cells(&self) -> impl Iterator<Item = (i32, i32)> + '_ {
        (0..self.len).map(|i| snake_xy(self.segment(i)))
    }

    pub(super) fn crashed(&self) -> bool {
        self.dying > 0
    }

    pub(super) const fn board() -> (i32, i32) {
        (SNAKE_W, SNAKE_H)
    }
}

#[cfg(test)]
impl Invaders {
    /// Formation origin, living invaders, and the ship's column.
    pub(super) fn formation(&self) -> (i8, i8, u8, i8) {
        (self.x0, self.y0, self.alive, self.ship)
    }

    pub(super) fn landed(&self) -> bool {
        self.over > 0
    }
}

#[cfg(test)]
impl Breakout {
    /// Ball position, whether it is waiting to be served, and the standing bricks.
    pub(super) fn ball(&self) -> (i8, i8, bool, u16) {
        (self.bx, self.by, self.serve > 0, self.bricks)
    }
}
