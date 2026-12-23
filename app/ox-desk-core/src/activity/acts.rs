//! Acts drawn from the tick alone. Each one either moves on for ever (a scroll keeps
//! unrolling, stars keep streaming) or loops through an event that reads as natural on its own
//! (a page turns, a bulb flickers), so none of them jumps back to a start.

use super::{Act, GRID, Ink, Pen, hash};

/// The front-facing mini ox: seven wide, from two above `y` to four below.
pub(super) fn face(r: &mut Pen<'_>, x: i32, y: i32) {
    r(x, y, 7, 4, Ink::Accent);
    for dx in [1, 5] {
        r(x + dx, y - 2, 1, 2, Ink::Fg);
        r(x + dx, y + 1, 1, 1, Ink::OnAccent);
        r(x + dx, y + 4, 1, 1, Ink::Accent);
    }
}

/// A small worker ox, three wide, with its horns one row above `y`.
fn worker(r: &mut Pen<'_>, x: i32, y: i32, ink: Ink) {
    r(x, y, 3, 2, ink);
    r(x, y - 1, 1, 1, Ink::Fg);
    r(x + 2, y - 1, 1, 1, Ink::Fg);
}

/// `0, 1, …, n, n-1, …, 1, 0, 1, …`
fn bounce(t: u32, n: u32) -> i32 {
    let period = 2 * n.max(1);
    let p = t % period;
    (if p <= n { p } else { period - p }) as i32
}

/// Lines written one after another down a page that scrolls once it is full. Calls `line`
/// with the line number, its row (0 = top), how many cells are written and the full length.
fn writing(t: u32, ticks_per_line: u32, rows: u32, mut line: impl FnMut(u32, i32, i32, i32)) {
    let current = t / ticks_per_line;
    let first = (current + 1).saturating_sub(rows);
    for n in first..=current {
        let full = 3 + (hash(n) % 7) as i32;
        let written = if n < current {
            full
        } else {
            let into = (t % ticks_per_line) as i32;
            (into * full / (ticks_per_line as i32 - 2).max(1)).min(full)
        };
        line(n, (n - first) as i32, written, full);
    }
}

pub(super) fn draw(act: Act, t: u32, r: &mut Pen<'_>) {
    use Ink::*;
    let b = (t % 8) as i32;
    match act {
        Act::Bubble => {
            r(3, 2, 13, 5, Accent);
            r(2, 3, 1, 3, Accent);
            r(16, 3, 1, 3, Accent);
            r(5, 7, 3, 1, Accent);
            r(4, 8, 1, 1, Accent);
            for i in 0..3 {
                let ink = if b / 2 % 3 == i { Fg } else { OnAccent };
                r(5 + i * 4, 4, 2, 1, ink);
            }
        }
        Act::Bulb => {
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
        Act::Ponder => {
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
        Act::Quill => {
            r(3, 0, 12, 11, Fg);
            let mut tip = (4, 1);
            writing(t, 12, 5, |_, row, written, _| {
                let y = 1 + row * 2;
                if written > 0 {
                    r(4, y, written, 1, Line);
                }
                tip = (4 + written, y);
            });
            let (x, y) = tip;
            let dip = i32::from(t.is_multiple_of(2));
            r(x, y - dip, 1, 1, Warning);
            r(x + 1, y - 1 - dip, 1, 1, Accent);
            r(x + 2, y - 2 - dip, 1, 1, Accent);
            r(x + 3, y - 3 - dip, 2, 1, Accent);
        }
        Act::Book => {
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
        Act::Scroll => {
            face(r, 1, 5);
            r(9, 1, 10, 1, Accent);
            r(9, 9, 10, 1, Accent);
            r(10, 2, 8, 7, Fg);
            // The text creeps up a row every three ticks and never repeats.
            let offset = t / 3;
            for j in offset / 2..offset / 2 + 5 {
                let y = 2 + (j * 2) as i32 - offset as i32;
                if (2..9).contains(&y) {
                    let ink = if (5..7).contains(&y) { Accent } else { Line };
                    r(11, y, 2 + (hash(j) % 5) as i32, 1, ink);
                }
            }
        }
        Act::Magnifier => {
            r(1, 1, 13, 9, Fg);
            let page = t / 48;
            let row = (t / 12 % 4) as i32;
            let lens = 3 + (t % 12) as i32 * 9 / 12;
            let mut found = 0;
            for i in 0..4 {
                let n = hash(page * 4 + i as u32);
                let y = 2 + i * 2;
                r(2, y, 4 + (n % 7) as i32, 1, Line);
                let hit = 3 + (n >> 8) as i32 % 8;
                if i < row || (i == row && lens > hit) {
                    r(hit, y, 2, 1, Warning);
                    found += 1;
                }
            }
            for k in 0..found {
                r(16, 8 - k * 2, 2, 1, Success);
            }
            let y = 2 + row * 2;
            r(lens - 1, y - 1, 3, 1, Accent);
            r(lens - 1, y + 1, 3, 1, Accent);
            r(lens - 1, y, 1, 1, Accent);
            r(lens + 1, y, 1, 1, Accent);
            r(lens + 2, y + 2, 1, 1, Accent);
            r(lens + 3, y + 3, 1, 1, Accent);
            if t % 48 >= 46 {
                r(13, 1, 1, 3, Line);
            }
        }
        Act::Blueprint => {
            r(1, 1, 13, 9, Line);
            r(2, 2, 11, 7, Panel);
            let mut tip = (3, 3);
            writing(t, 10, 3, |n, row, written, _| {
                let y = 3 + row * 2;
                if written > 0 {
                    r(3, y, written, 1, if n % 3 == 0 { Success } else { Accent });
                }
                tip = (3 + written, y);
            });
            let up = t % 4 < 2;
            let (x, y) = tip;
            if !up {
                r(x, y, 1, 1, Warning);
            }
            let hy = if up { 1 } else { 3 };
            r(15, hy, 4, 2, Fg);
            r(17, hy + 2, 1, 10 - hy - 2, Warning);
        }
        Act::Flag => {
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
        Act::Globe => {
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
        Act::Dish => {
            // The dish, its mast, and a satellite overhead.
            r(1, 5, 1, 2, Fg);
            r(2, 7, 1, 1, Fg);
            r(3, 8, 3, 1, Fg);
            r(6, 7, 1, 1, Fg);
            r(7, 5, 1, 2, Fg);
            r(4, 9, 1, 2, Line);
            r(14, 1, 2, 1, Accent);
            r(16, 0, 2, 3, Fg);
            r(18, 1, 2, 1, Accent);
            for k in 0..3 {
                let d = ((t + k * 4) % 12) as i32;
                r(5 + d, 5 - d / 3, 1, 2, Warning);
            }
            let back = (t % 14) as i32;
            r(15 - back, 3 + back * 2 / 5, 1, 1, Success);
        }
        Act::Screen => {
            r(2, 1, 15, 8, Accent);
            r(3, 2, 13, 6, Panel);
            r(4, 3, 1, 1, Fg);
            r(5, 4, 1, 1, Fg);
            r(4, 5, 1, 1, Fg);
            r(7 + bounce(t / 2, 6), 6, 3, 1, Warning);
            r(6, 9, 7, 1, Line);
        }
        Act::Gears => {
            for (cx, cy, turn) in [(6, 5, 0), (13, 5, 1)] {
                r(cx - 1, cy - 2, 3, 5, Accent);
                r(cx - 2, cy - 1, 5, 3, Accent);
                r(cx, cy, 1, 1, Panel);
                let teeth: [(i32, i32); 4] = if (t / 2 + turn).is_multiple_of(2) {
                    [(0, -3), (3, 0), (0, 3), (-3, 0)]
                } else {
                    [(2, -3), (3, 2), (-2, 3), (-3, -2)]
                };
                for (dx, dy) in teeth {
                    r(cx + dx, cy + dy, 1, 1, Fg);
                }
            }
        }
        Act::Herd => {
            face(r, 1, 3);
            if t % 10 < 2 {
                r(8, 4, 1, 1, Warning);
            }
            // A new worker sets off every ten ticks and walks off the right edge.
            let newest = t / 10;
            for n in newest.saturating_sub(3)..=newest {
                let x = 8 + ((t - n * 10) / 2) as i32;
                if x < GRID.0 {
                    worker(r, x, 7 + ((t + n) % 2) as i32, Accent);
                }
            }
        }
        Act::Crew => {
            for i in 0..3u32 {
                let x = 2 + i as i32 * 6;
                let task = 12 + hash(i) % 10;
                let at = (t + hash(i + 7) % task) % (task + 3);
                let done = at >= task;
                r(x - 1, 2, 5, 1, Line);
                let fill = if done { 5 } else { (at * 5 / task) as i32 };
                if fill > 0 {
                    r(x - 1, 2, fill, 1, if done { Success } else { Accent });
                }
                let hop = i32::from(done && at.is_multiple_of(2));
                worker(r, x, 7 - hop, if done { Success } else { Accent });
                if !done && (t + i).is_multiple_of(2) {
                    r(x + 1, 9, 1, 1, Warning);
                }
            }
            r(0, 10, GRID.0, 1, Line);
        }
        Act::Cassette => {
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
        Act::Prism => {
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
        Act::Rocket => {
            // Stars stream past at two speeds; each pass of a star picks a new column.
            for s in 0..7u32 {
                let speed = 1 + s % 2;
                let travelled = hash(s) % 11 + t * speed / 2;
                let lap = travelled / 11;
                let x = (hash(s * 31 + lap) % 20) as i32;
                let ink = if s % 3 == 0 { Fg } else { Line };
                r(x, (travelled % 11) as i32, 1, 1, ink);
            }
            // Lift-off from the pad, then a gentle bob in flight.
            let top = (8 - t as i32).max(2 + ((t / 4) % 2) as i32);
            r(9, top, 2, 1, Fg);
            r(8, top + 1, 4, 4, Fg);
            r(9, top + 2, 2, 1, Accent);
            r(7, top + 3, 1, 2, Accent);
            r(12, top + 3, 1, 2, Accent);
            r(9, top + 5, 2, 1 + (t % 2) as i32, Warning);
            r(
                9 + (t % 3) as i32 / 2,
                top + 6 + (t % 2) as i32,
                1,
                1,
                Error,
            );
        }
        Act::Coin => {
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
        Act::RaisedHand => {
            face(r, 2, 5);
            let wave = (t % 2) as i32;
            r(10, 4, 1, 4, Accent);
            r(10 + wave, 2, 2, 2, Accent);
            r(14, 1, 5, 7, Panel);
            r(14, 1, 5, 1, Line);
            r(14, 7, 5, 1, Line);
            if t.is_multiple_of(2) {
                r(16, 2, 1, 3, Warning);
                r(16, 6, 1, 1, Warning);
            }
        }
        Act::Trophy => {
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
        Act::Fireworks => {
            r(0, 10, GRID.0, 1, Line);
            r(2, 8, 3, 2, Line);
            r(13, 7, 2, 3, Line);
            for (k, (cx, cy, ink)) in [(5, 3, Warning), (14, 2, Success), (10, 5, Accent)]
                .into_iter()
                .enumerate()
            {
                let age = t as i32 - k as i32 * 4;
                if age < 0 {
                    continue;
                }
                if age < 3 {
                    r(cx, 10 - (10 - cy) * age / 3, 1, 1, Fg);
                    continue;
                }
                let d = age - 2;
                let ink = if d > 4 { Line } else { ink };
                for (dx, dy) in [(1, 0), (-1, 0), (0, 1), (0, -1)] {
                    r(cx + dx * d, cy + dy * d, 1, 1, ink);
                }
                for (dx, dy) in [(1, 1), (-1, 1), (1, -1), (-1, -1)] {
                    r(cx + dx * d * 2 / 3, cy + dy * d * 2 / 3, 1, 1, ink);
                }
            }
        }
        Act::Chomp => {
            r(0, 9, GRID.0, 1, Line);
            let x = 1 + t as i32 * 5 / 4;
            r(x, 4, 5, 4, Accent);
            for horn in [0, 2] {
                r(x + horn, 3, 1, 1, Fg);
            }
            if t.is_multiple_of(2) {
                r(x + 3, 5, 2, 2, Panel);
            }
            r(x + 1, 5, 1, 1, OnAccent);
            for pellet in [5, 9, 13, 17] {
                if pellet > x + 3 {
                    r(pellet, 5, 2, 2, Warning);
                }
            }
        }
        Act::Saucer => {
            // In from the left, then it hovers over its own beam.
            let x = (t as i32 * 2 - 14).min(3);
            let y = if t > 8 { bounce(t / 3, 1) } else { 0 };
            r(x + 5, y, 4, 1, Fg);
            r(x + 3, 1 + y, 8, 2, Accent);
            r(x, 3 + y, 14, 2, Fg);
            r(x + 2, 5 + y, 10, 1, Accent);
            for i in 0..3 {
                let ink = if (t / 2 % 3) as i32 == i {
                    Warning
                } else {
                    Line
                };
                r(x + 3 + i * 3, 4 + y, 1, 1, ink);
            }
            if t > 9 {
                r(x + 6, 6 + y, 2, 4 - y, Warning);
            }
            r(0, 10, GRID.0, 1, Line);
        }
        Act::Checkered => {
            r(2, 0, 1, 11, Fg);
            for col in 0..5 {
                for row in 0..3 {
                    let ink = if (col + row) % 2 == 0 { Fg } else { Line };
                    r(3 + col * 2, 1 + row * 2 + (col + b / 2) % 2, 2, 2, ink);
                }
            }
            for i in 0..3 {
                let passed = t as i32 / 3 > i;
                r(15, 1 + i * 3, 3, 2, if passed { Success } else { Line });
            }
        }
        Act::Liftoff => {
            r(5, 10, 10, 1, Line);
            // The engine burns for a moment, then the rocket is off.
            let burn = t as i32 - 4;
            let top = 2 - burn.max(0) * burn.max(0) / 5;
            if top > -9 {
                r(9, top, 2, 1, Fg);
                r(8, top + 1, 4, 4, Fg);
                r(9, top + 2, 2, 1, Accent);
                for fin in [7, 12] {
                    r(fin, top + 3, 1, 2, Accent);
                }
                r(9, top + 5, 2, 1 + (t % 2) as i32, Warning);
            }
            // Smoke rolls away over the pad and thins out.
            let puff = (t as i32 / 2).min(5);
            let ink = if t < 12 { Fg } else { Line };
            for x in [8 - puff, 10 + puff] {
                r(x, 9, 2, 1, ink);
            }
        }
        Act::Homecoming => {
            face(r, 1, 3);
            for n in 0..3 {
                let place = 9 + n * 4;
                let x = (place + 12 - t as i32).max(place);
                let step = if x > place { (t as i32 + n) % 2 } else { 0 };
                worker(r, x, 7 + step, [Accent, Success, Warning][n as usize]);
            }
            if t >= 12 {
                r(9, 3, 1, 1, Error);
                r(11, 3, 1, 1, Error);
                r(9, 4, 3, 1, Error);
                r(10, 5, 1, 1, Error);
            }
        }
        Act::KnockedOut => {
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
        Act::ShipDown => {
            r(0, 10, GRID.0, 1, Line);
            let age = t as i32;
            if age < 4 {
                let ink = if age % 2 == 0 { Error } else { Fg };
                r(8, 8, 5, 1, ink);
                r(10, 7, 1, 1, ink);
                r(10 + age % 2, 6 - age, 1, 1, Warning);
            } else {
                let d = age - 4;
                for (vx, vy, ink) in [
                    (-2, -2, Fg),
                    (2, -2, Error),
                    (-3, -1, Warning),
                    (3, -1, Fg),
                    (-1, -3, Error),
                    (1, -3, Warning),
                ] {
                    // Debris flies out and falls back to the ground.
                    let x = 10 + vx * d / 2;
                    let y = (8 + vy * d / 2 + d * d / 8).min(9);
                    r(x, y, 1, 1, ink);
                }
                if d < 6 {
                    r(
                        9 - d / 2,
                        7 - d / 3,
                        3 + d,
                        2,
                        if d < 3 { Warning } else { Line },
                    );
                }
            }
        }
        Act::StopSign => {
            r(7, 3, 6, 6, Line);
            r(8, 4, 4, 4, Panel);
            r(9, 5, 2, 2, Fg);
        }
        // Games are simulations in `sims`, and Loading and Fire are painted by the platform.
        _ => {}
    }
}

/// The letters `1UP` rise into place with a few sparks around them.
pub(super) fn one_up(frame: u8, r: &mut Pen<'_>) {
    use Ink::*;
    let y = (5 - i32::from(frame) / 2).max(2);
    r(3, y, 1, 5, Success);
    r(2, y + 1, 1, 1, Success);
    r(6, y, 1, 5, Success);
    r(9, y, 1, 5, Success);
    r(7, y + 4, 2, 1, Success);
    r(12, y, 1, 5, Success);
    r(13, y, 2, 1, Success);
    r(15, y + 1, 1, 1, Success);
    r(13, y + 2, 2, 1, Success);
    let spark = if frame.is_multiple_of(2) {
        Warning
    } else {
        Accent
    };
    r(1, y + 3, 1, 1, spark);
    r(17, y - 1, 1, 1, spark);
    r(18, y + 2, 1, 1, Fg);
    r(10, y - 2, 1, 1, Warning);
}
