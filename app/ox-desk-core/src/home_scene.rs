//! A postcard on Home. Paint only when the client is already drawing.
//! No clock subscription, image buffer, game task or per-frame collections.
//!
//! The picture tells the truth: the monitors list the live threads, the reading lamps burn
//! while a request waits, and the moon is tonight's.
use crate::sky_clock::{ClockSky, LocalDay, SkyPhase};

pub const WIDTH: i32 = 120;
pub const HEIGHT: i32 = 48;
const STARS: [usize; 5] = [1, 2, 0, 2, 1];

/// A tap anywhere in the star's third of the scene catches it. One more
/// tap after the constellation lights up starts a new round, which ends with
/// another visitor. The low three bits count stars, the rest count rounds.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct Hunt(u8);

impl Hunt {
    const ROUND: u8 = 8;

    pub fn target(self) -> Option<usize> {
        STARS.get(usize::from(self.score())).copied()
    }

    pub fn tap(&mut self, zone: usize) -> bool {
        match self.target() {
            None => self.0 = (self.0 - self.score()).wrapping_add(Self::ROUND),
            Some(target) if target == zone => self.0 += 1,
            _ => return false,
        }
        true
    }

    pub fn score(self) -> u8 {
        self.0 % Self::ROUND
    }

    /// Who comes by once all the stars are caught.
    fn visitor(self) -> Option<Visitor> {
        use Visitor::*;
        self.target()
            .is_none()
            .then(|| [Saucer, Rocket, Whale, Cloud][usize::from(self.0 / Self::ROUND) % 4])
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Visitor {
    Saucer,
    Rocket,
    Whale,
    /// An ox asleep on a cloud.
    Cloud,
}

/// What the threads listed under the scene are doing.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Fleet {
    pub live: usize,
    pub waiting: usize,
}

/// Something on the window sill for a few days of the year.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Prop {
    Pumpkin,
    Tree,
    /// Day 256 of the year, the last one a byte can count.
    Byte,
}

impl Prop {
    fn on(day: LocalDay) -> Option<Self> {
        match (day.month, day.day) {
            _ if day.of_year == 256 => Some(Self::Byte),
            (10, 25..) => Some(Self::Pumpkin),
            (12, 10..) => Some(Self::Tree),
            _ => None,
        }
    }
}

/// Everything the scene is drawn from.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct View {
    pub sky: ClockSky,
    pub day: LocalDay,
    pub hunt: Hunt,
    pub fleet: Fleet,
}

impl View {
    pub fn now(hunt: Hunt, fleet: Fleet) -> Self {
        Self {
            sky: ClockSky::now(),
            day: LocalDay::now(),
            hunt,
            fleet,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ink {
    Sky,
    Horizon,
    Ridge,
    Water,
    Reflection,
    Light,
    Shadow,
    Trim,
    Wood,
    Leaf,
    Screen,
    Star,
    Fur,
}

/// Logical pixels. Paint all runs straight into the client's quad stream.
pub fn paint(view: View, mut rect: impl FnMut(i32, i32, i32, i32, Ink)) {
    use Ink::*;
    let View {
        sky,
        day,
        hunt,
        fleet,
    } = view;
    let phase = sky.phase;
    rect(0, 0, WIDTH, HEIGHT, Sky);
    rect(0, 13, WIDTH, 9, Horizon);
    let visitor = hunt.visitor();
    // The constellation of a finished round takes the place of the stars.
    if phase == SkyPhase::Night && visitor.is_none() {
        for (x, y) in [(9, 8), (36, 6), (50, 12), (73, 8), (92, 5), (111, 10)] {
            rect(x, y, 1, 1, Light);
        }
    }
    let (x, y) = match phase {
        SkyPhase::Night => (82, 8),
        SkyPhase::Dawn => (34, 12),
        SkyPhase::Day => (33, 7),
        SkyPhase::Dusk => (84, 12),
    };
    if phase == SkyPhase::Night {
        moon(x, y, sky.moon_phase, &mut rect);
    } else {
        disc(x, y, Light, &mut rect);
    }
    for (i, h) in [
        3, 5, 6, 4, 3, 5, 7, 8, 6, 5, 3, 2, 4, 6, 4, 3, 2, 4, 5, 6, 8, 7, 5, 3,
    ]
    .into_iter()
    .enumerate()
    {
        rect(i as i32 * 5, 22 - h, 5, h, Ridge);
    }
    if phase == SkyPhase::Night && full_moon(sky.moon_phase) {
        // A tiny ox has climbed the ridge to look at it.
        rect(34, 11, 5, 2, Shadow);
        for (x, y) in [(34, 13), (37, 13), (36, 10), (38, 10)] {
            rect(x, y, 1, 1, Shadow);
        }
    }
    rect(0, 22, WIDTH, 7, Water);
    for i in 0..3 {
        rect(x - 4 + i, 23 + i * 2, 9 - i * 2, 1, Reflection);
    }
    for x in [0, 118] {
        rect(x, 0, 2, 29, Shadow);
    }
    rect(0, 0, WIDTH, 2, Shadow);
    rect(59, 17, 2, 12, Shadow);
    rect(0, 29, WIDTH, 19, Trim);
    rect(0, 29, WIDTH, 2, Shadow);
    rect(0, 44, WIDTH, 4, Shadow);
    if let Some(prop) = Prop::on(day) {
        draw_prop(prop, &mut rect);
    }
    // Two reading lamps, planters, monitors and the little horned operators.
    for (desk, (c, fur)) in [(28, Fur), (92, Reflection)].into_iter().enumerate() {
        let side = if c < 60 { 1 } else { -1 };
        let lamp = c + 16 * side;
        rect(lamp, 2, 1, 10, Shadow);
        rect(lamp - 2, 11, 5, 2, Shadow);
        rect(lamp - 4, 13, 9, 2, Shadow);
        if fleet.waiting > 0 {
            rect(lamp - 3, 15, 7, 1, Star);
            rect(lamp - 2, 16, 5, 1, Star);
        }
        let plant = c - 17 * side;
        rect(plant - 2, 28, 5, 5, Wood);
        rect(plant - 3, 28, 7, 1, Light);
        rect(plant, 23, 1, 5, Leaf);
        rect(plant - 3, 23, 2, 3, Leaf);
        rect(plant - 2, 25, 3, 2, Leaf);
        rect(plant + 1, 21, 3, 4, Leaf);
        rect(c - 21, 33, 43, 3, Shadow);
        rect(c - 21, 33, 43, 1, Wood);
        for leg in [c - 19, c + 17] {
            rect(leg, 36, 2, 8, Shadow);
        }
        rect(c - 10, 18, 21, 14, Shadow);
        // One line of work for each live thread, shared between the desks.
        for (line, width, ink) in [(0, 7, Reflection), (1, 12, Light), (2, 5, Reflection)] {
            if fleet.live > 2 * line + desk {
                if line == 0 {
                    rect(c - 8, 20, 17, 10, Screen);
                }
                rect(c - 6, 22 + 2 * line as i32, width, 1, ink);
            }
        }
        rect(c - 5, 30, 11, 8, fur);
        rect(c - 7, 32, 15, 2, fur);
        for horn in [c - 6, c + 5] {
            rect(horn, 28, 2, 3, Light);
        }
        rect(c - 6, 37, 13, 6, Shadow);
        rect(c - 5, 38, 11, 3, Trim);
        rect(c - 1, 43, 3, 3, Shadow);
        rect(c - 4, 46, 9, 1, Trim);
    }
    for i in 0..5 {
        rect(
            51 + i * 4,
            39,
            2,
            2,
            if i < i32::from(hunt.score()) {
                Star
            } else {
                Shadow
            },
        );
    }
    if let Some(zone) = hunt.target() {
        let x = 20 + 40 * zone as i32;
        rect(x - 1, 5, 3, 9, Shadow);
        rect(x - 4, 8, 9, 3, Shadow);
        rect(x, 5, 1, 9, Star);
        rect(x - 4, 9, 9, 1, Star);
        rect(x - 1, 8, 3, 3, Star);
    }
    if let Some(visitor) = visitor {
        draw_visitor(visitor, &mut rect);
        for (x, y) in [(14, 8), (27, 13), (75, 6), (101, 10)] {
            rect(x - 2, y, 5, 1, Star);
            rect(x, y - 2, 1, 5, Star);
        }
    }
}

type Pen<'a> = dyn FnMut(i32, i32, i32, i32, Ink) + 'a;

/// The round seven-pixel shape of the sun and the moon.
fn disc(x: i32, y: i32, ink: Ink, rect: &mut Pen<'_>) {
    rect(x - 2, y - 3, 5, 7, ink);
    rect(x - 3, y - 2, 7, 5, ink);
}

/// Tonight's moon, lit from the right while it grows and from the left while it wanes.
fn moon(x: i32, y: i32, phase: f32, rect: &mut Pen<'_>) {
    disc(x, y, Ink::Ridge, rect);
    let terminator = (std::f32::consts::TAU * phase).cos();
    // The bright columns of a row: the first one and how many.
    let row = |dy: i32| {
        let edge = if dy.abs() == 3 { 2 } else { 3 };
        let from = ((edge as f32 + 0.5) * terminator).round() as i32;
        let lit = (edge - from.max(-edge) + 1).max(0);
        let left = if phase <= 0.5 { edge + 1 - lit } else { -edge };
        (left, lit)
    };
    let mut top = -3;
    while top <= 3 {
        let (left, lit) = row(top);
        let rows = (top..=3).take_while(|dy| row(*dy) == (left, lit)).count() as i32;
        if lit > 0 {
            rect(x + left, y + top, lit, rows, Ink::Light);
        }
        top += rows;
    }
}

/// Within a day of the full moon.
fn full_moon(phase: f32) -> bool {
    (phase - 0.5).abs() < 0.034
}

fn draw_prop(prop: Prop, rect: &mut Pen<'_>) {
    use Ink::*;
    match prop {
        Prop::Pumpkin => {
            rect(66, 22, 1, 2, Leaf);
            rect(63, 24, 7, 4, Star);
            rect(64, 28, 5, 1, Star);
            for eye in [64, 68] {
                rect(eye, 25, 1, 1, Shadow);
            }
            rect(65, 27, 3, 1, Shadow);
        }
        Prop::Tree => {
            rect(66, 18, 1, 1, Star);
            for (x, y, w) in [(65, 19, 3), (64, 21, 5), (63, 24, 7)] {
                rect(x, y, w, 3, Leaf);
            }
            rect(66, 27, 1, 2, Wood);
            for (x, y) in [(66, 20), (65, 23), (68, 25)] {
                rect(x, y, 1, 1, Star);
            }
        }
        Prop::Byte => {
            let bar = |rect: &mut Pen<'_>, x, rows: [(i32, i32); 5]| {
                for (y, (from, width)) in rows.into_iter().enumerate() {
                    rect(x + from, 24 + y as i32, width, 1, Star);
                }
            };
            bar(rect, 63, [(0, 3), (2, 1), (0, 3), (0, 1), (0, 3)]);
            bar(rect, 67, [(0, 3), (0, 1), (0, 3), (2, 1), (0, 3)]);
            rect(71, 24, 1, 5, Star);
            rect(73, 27, 1, 1, Star);
            for y in [24, 26, 28] {
                rect(72, y, 2, 1, Star);
            }
        }
    }
}

fn draw_visitor(visitor: Visitor, rect: &mut Pen<'_>) {
    use Ink::*;
    match visitor {
        // A flying saucer carrying a very small ox.
        Visitor::Saucer => {
            rect(51, 11, 18, 2, Shadow);
            rect(54, 9, 12, 5, Reflection);
            rect(56, 7, 8, 4, Fur);
            for x in [55, 63] {
                rect(x, 5, 2, 3, Light);
            }
            for x in [57, 61] {
                rect(x, 8, 1, 1, Shadow);
            }
            for x in [54, 59, 64] {
                rect(x, 12, 2, 1, Star);
            }
        }
        Visitor::Rocket => {
            rect(58, 3, 4, 1, Light);
            rect(57, 4, 6, 8, Light);
            rect(58, 6, 4, 3, Shadow);
            rect(59, 7, 2, 2, Fur);
            for fin in [55, 63] {
                rect(fin, 9, 2, 4, Reflection);
            }
            rect(58, 12, 4, 2, Star);
            rect(59, 14, 2, 2, Star);
        }
        Visitor::Whale => {
            rect(50, 7, 14, 6, Reflection);
            rect(48, 8, 2, 4, Reflection);
            rect(64, 8, 3, 2, Reflection);
            for fluke in [65, 68] {
                rect(fluke, 5, 2, 3, Reflection);
            }
            rect(50, 12, 11, 1, Light);
            rect(52, 9, 1, 1, Shadow);
            rect(55, 4, 1, 3, Light);
            for drop in [53, 56] {
                rect(drop, 3, 2, 1, Light);
            }
        }
        Visitor::Cloud => {
            rect(50, 11, 20, 3, Light);
            rect(53, 10, 14, 1, Light);
            rect(54, 6, 9, 4, Fur);
            rect(61, 5, 5, 4, Fur);
            for horn in [61, 65] {
                rect(horn, 3, 1, 2, Light);
            }
            rect(63, 7, 2, 1, Shadow);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NIGHT: f64 = 23. * 60.;

    fn view(phase: SkyPhase, moon_phase: f32, day: LocalDay, hunt: Hunt, fleet: Fleet) -> View {
        let minutes = match phase {
            SkyPhase::Night => NIGHT,
            SkyPhase::Dawn => 5. * 60. + 50.,
            SkyPhase::Day => 12. * 60.,
            SkyPhase::Dusk => 18. * 60. + 10.,
        };
        let sky = ClockSky {
            moon_phase,
            ..ClockSky::at(0, minutes)
        };
        assert_eq!(sky.phase, phase);
        View {
            sky,
            day,
            hunt,
            fleet,
        }
    }

    fn day(month: u8, day: u8, of_year: u16) -> LocalDay {
        LocalDay {
            month,
            day,
            of_year,
        }
    }

    /// The colour of every pixel, and how many quads it took.
    fn picture(view: View) -> (Vec<Ink>, usize) {
        let mut pixels = vec![Ink::Sky; (WIDTH * HEIGHT) as usize];
        let mut quads = 0;
        paint(view, |x, y, w, h, ink| {
            assert!(x >= 0 && y >= 0 && w > 0 && h > 0 && x + w <= WIDTH && y + h <= HEIGHT);
            quads += 1;
            for row in y..y + h {
                for column in x..x + w {
                    pixels[(row * WIDTH + column) as usize] = ink;
                }
            }
        });
        (pixels, quads)
    }

    fn at(pixels: &[Ink], x: i32, y: i32) -> Ink {
        pixels[(y * WIDTH + x) as usize]
    }

    #[test]
    fn hunt_advances_only_on_correct_taps_then_can_replay() {
        assert_eq!(std::mem::size_of::<Hunt>(), 1);
        let mut hunt = Hunt::default();
        let mut visitors = Vec::new();
        for _ in 0..40 {
            for (score, zone) in STARS.into_iter().enumerate() {
                assert_eq!(hunt.visitor(), None);
                assert!(!hunt.tap((zone + 1) % 3));
                assert_eq!(usize::from(hunt.score()), score);
                assert!(hunt.tap(zone));
            }
            assert_eq!(hunt.target(), None);
            visitors.push(hunt.visitor().expect("a finished round has a visitor"));
            assert!(hunt.tap(0));
            assert_eq!((hunt.score(), hunt.target()), (0, Some(STARS[0])));
        }
        assert_eq!(
            visitors[..5],
            [
                Visitor::Saucer,
                Visitor::Rocket,
                Visitor::Whale,
                Visitor::Cloud,
                Visitor::Saucer
            ]
        );
    }

    #[test]
    fn every_scene_fits_a_fixed_quad_budget_and_the_star_follows_its_hit_zone() {
        let fleet = Fleet {
            live: 9,
            waiting: 2,
        };
        for phase in [
            SkyPhase::Day,
            SkyPhase::Dawn,
            SkyPhase::Dusk,
            SkyPhase::Night,
        ] {
            for day in [
                day(3, 1, 60),
                day(9, 13, 256),
                day(10, 31, 304),
                day(12, 24, 358),
            ] {
                let mut hunt = Hunt::default();
                for _ in 0..24 {
                    let mut star = None;
                    let view = view(phase, 0.5, day, hunt, fleet);
                    paint(view, |x, _, _, h, ink| {
                        if ink == Ink::Star && h == 9 {
                            star = Some((3 * x / WIDTH) as usize);
                        }
                    });
                    assert_eq!(star, hunt.target());
                    let (_, count) = picture(view);
                    assert!(count <= 144, "{count} quads");
                    hunt.tap(hunt.target().unwrap_or_default());
                }
            }
        }
    }

    #[test]
    fn the_moon_is_tonights_and_a_full_one_brings_the_ox_out() {
        let lit = |phase| {
            let (pixels, _) = picture(view(
                SkyPhase::Night,
                phase,
                day(3, 1, 60),
                Hunt::default(),
                Fleet::default(),
            ));
            let count = |columns: std::ops::RangeInclusive<i32>| {
                columns
                    .flat_map(|x| (5..=11).map(move |y| (x, y)))
                    .filter(|&(x, y)| at(&pixels, x, y) == Ink::Light)
                    .count()
            };
            let ox = at(&pixels, 35, 12) == Ink::Shadow;
            (count(79..=81), count(83..=85), ox)
        };
        assert_eq!(lit(0.), (0, 0, false));
        let (left, right, _) = lit(0.12);
        assert!(left == 0 && right > 0, "a young moon is lit on the right");
        let (left, right, _) = lit(0.88);
        assert!(left > 0 && right == 0, "an old moon is lit on the left");
        let (left, right, ox) = lit(0.5);
        assert!(left == right && left > 15 && ox);
        assert!(!lit(0.4).2);
        // Never the ring open at the top that read as a letter U.
        for step in 0..=20 {
            let (pixels, _) = picture(view(
                SkyPhase::Night,
                step as f32 / 20.,
                day(3, 1, 60),
                Hunt::default(),
                Fleet::default(),
            ));
            for y in 5..=11 {
                let row: Vec<_> = (79..=85).map(|x| at(&pixels, x, y) == Ink::Light).collect();
                let runs = row.windows(2).filter(|pair| pair[0] != pair[1]).count();
                assert!(runs <= 2, "a row of the moon is lit in two places");
            }
        }
    }

    #[test]
    fn monitors_list_the_live_threads_and_lamps_burn_while_one_waits() {
        let scene = |live, waiting| {
            picture(view(
                SkyPhase::Day,
                0.,
                day(3, 1, 60),
                Hunt::default(),
                Fleet { live, waiting },
            ))
            .0
        };
        let lines = |pixels: &[Ink]| {
            [22, 86].map(|x| {
                [22, 24, 26]
                    .into_iter()
                    .filter(|&y| matches!(at(pixels, x, y), Ink::Light | Ink::Reflection))
                    .count()
            })
        };
        assert_eq!(lines(&scene(0, 0)), [0, 0]);
        assert_eq!(lines(&scene(1, 0)), [1, 0]);
        assert_eq!(lines(&scene(3, 0)), [2, 1]);
        assert_eq!(lines(&scene(50, 0)), [3, 3]);
        let lamp = |pixels: &[Ink]| [44, 76].map(|x| at(pixels, x, 15) == Ink::Star);
        assert_eq!(lamp(&scene(1, 0)), [false; 2]);
        assert_eq!(lamp(&scene(0, 1)), [true; 2]);
    }

    #[test]
    fn a_prop_stands_on_the_sill_on_its_days_only() {
        assert_eq!(Prop::on(day(9, 13, 256)), Some(Prop::Byte));
        assert_eq!(Prop::on(day(9, 12, 256)), Some(Prop::Byte));
        assert_eq!(Prop::on(day(9, 13, 257)), None);
        assert_eq!(Prop::on(day(10, 24, 297)), None);
        assert_eq!(Prop::on(day(10, 31, 304)), Some(Prop::Pumpkin));
        assert_eq!(Prop::on(day(11, 1, 305)), None);
        assert_eq!(Prop::on(day(12, 9, 343)), None);
        assert_eq!(Prop::on(day(12, 31, 365)), Some(Prop::Tree));
        assert_eq!(Prop::on(day(1, 1, 1)), None);
    }
}
