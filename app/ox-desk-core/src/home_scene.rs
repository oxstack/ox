//! A postcard on Home. Paint only when the client is already drawing.
//! No clock subscription, image buffer, game task or per-frame collections.
use crate::sky_clock::SkyPhase;

pub const WIDTH: i32 = 120;
pub const HEIGHT: i32 = 48;
const STARS: [usize; 5] = [1, 2, 0, 2, 1];

/// A tap anywhere in the star's third of the scene catches it. One more
/// tap after the constellation lights up starts a new round.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct Hunt(u8);

impl Hunt {
    pub fn target(self) -> Option<usize> {
        STARS.get(usize::from(self.0)).copied()
    }

    pub fn tap(&mut self, zone: usize) -> bool {
        match self.target() {
            None => self.0 = 0,
            Some(target) if target == zone => self.0 += 1,
            _ => return false,
        }
        true
    }

    pub fn score(self) -> u8 {
        self.0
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
pub fn paint(phase: SkyPhase, hunt: Hunt, mut rect: impl FnMut(i32, i32, i32, i32, Ink)) {
    use Ink::*;
    rect(0, 0, WIDTH, HEIGHT, Sky);
    rect(0, 13, WIDTH, 9, Horizon);
    if phase == SkyPhase::Night {
        for (x, y) in [(9, 8), (36, 6), (50, 12), (73, 8), (86, 5), (111, 10)] {
            rect(x, y, 1, 1, Light);
        }
    }
    let (x, y) = match phase {
        SkyPhase::Night => (82, 8),
        SkyPhase::Dawn => (34, 12),
        SkyPhase::Day => (33, 7),
        SkyPhase::Dusk => (84, 12),
    };
    rect(x - 2, y - 3, 5, 7, Light);
    rect(x - 3, y - 2, 7, 5, Light);
    if phase == SkyPhase::Night {
        rect(x - 1, y - 3, 4, 5, Sky);
    }
    for (i, h) in [
        3, 5, 6, 4, 3, 5, 7, 8, 6, 5, 3, 2, 4, 6, 4, 3, 2, 4, 5, 6, 8, 7, 5, 3,
    ]
    .into_iter()
    .enumerate()
    {
        rect(i as i32 * 5, 22 - h, 5, h, Ridge);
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
    // Two reading lamps, planters, monitors and the little horned operators.
    for (c, fur) in [(28, Fur), (92, Reflection)] {
        let side = if c < 60 { 1 } else { -1 };
        let lamp = c + 16 * side;
        rect(lamp, 2, 1, 10, Shadow);
        rect(lamp - 2, 11, 5, 2, Shadow);
        rect(lamp - 4, 13, 9, 2, Shadow);
        rect(lamp - 2, 15, 5, 1, Light);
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
        rect(c - 8, 20, 17, 10, Screen);
        rect(c - 6, 22, 7, 1, Reflection);
        rect(c - 6, 24, 12, 1, Light);
        rect(c - 6, 26, 5, 1, Reflection);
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
            if i < i32::from(hunt.0) { Star } else { Shadow },
        );
    }
    if let Some(zone) = hunt.target() {
        let x = 20 + 40 * zone as i32;
        rect(x - 1, 5, 3, 9, Shadow);
        rect(x - 4, 8, 9, 3, Shadow);
        rect(x, 5, 1, 9, Star);
        rect(x - 4, 9, 9, 1, Star);
        rect(x - 1, 8, 3, 3, Star);
    } else {
        // Hidden visitor: a flying saucer carrying a very small ox.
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
        for (x, y) in [(14, 8), (27, 13), (75, 6), (101, 10)] {
            rect(x - 2, y, 5, 1, Star);
            rect(x, y - 2, 1, 5, Star);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hunt_advances_only_on_correct_taps_then_can_replay() {
        assert_eq!(std::mem::size_of::<Hunt>(), 1);
        let mut hunt = Hunt::default();
        for (score, zone) in STARS.into_iter().enumerate() {
            assert!(!hunt.tap((zone + 1) % 3));
            assert_eq!(usize::from(hunt.score()), score);
            assert!(hunt.tap(zone));
        }
        assert_eq!(hunt.target(), None);
        assert!(hunt.tap(0));
        assert_eq!(hunt, Hunt::default());
    }

    #[test]
    fn every_scene_fits_a_fixed_quad_budget_and_the_star_follows_its_hit_zone() {
        for phase in [
            SkyPhase::Day,
            SkyPhase::Dawn,
            SkyPhase::Dusk,
            SkyPhase::Night,
        ] {
            let mut hunt = Hunt::default();
            for _ in 0..=5 {
                let mut count = 0;
                let mut star = None;
                paint(phase, hunt, |x, y, w, h, ink| {
                    assert!(
                        x >= 0 && y >= 0 && w > 0 && h > 0 && x + w <= WIDTH && y + h <= HEIGHT
                    );
                    count += 1;
                    if ink == Ink::Star && h == 9 {
                        star = Some((3 * x / WIDTH) as usize);
                    }
                });
                assert_eq!(star, hunt.target());
                assert!(count <= 144, "{count} quads");
                hunt.tap(hunt.target().unwrap_or_default());
            }
        }
    }
}
