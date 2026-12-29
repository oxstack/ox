//! Clock-only Living Horizon for the OX Mobile Home header.
//!
//! Pure `paint_quad` stepped sky matching OX Desktop's `sky.rs` (sun/moon arc,
//! lunar phase, twilight tint, stars, stepped pixel ridge) with zero network
//! requests and zero background timers.

#[cfg(any(target_os = "ios", target_os = "android"))]
mod gpui_sky {
    use crate::arcade::{Palette, mix};
    use gpui::{Bounds, IntoElement, Styled as _, Window, canvas, fill, point, px, rgb, size};
    use ox_desk_core::sky_clock::{ClockSky, SkyPhase};

    const STARS: [(f32, f32); 10] = [
        (20., 8.),
        (54., 4.),
        (92., 14.),
        (118., 7.),
        (36., 18.),
        (134., 11.),
        (76., 6.),
        (10., 13.),
        (104., 21.),
        (64., 20.),
    ];

    const HILLS: [f32; 18] = [
        0., 2., 4., 6., 8., 6., 4., 2., 4., 6., 8., 10., 8., 6., 4., 2., 4., 2.,
    ];

    /// The tint fills the header. The sun or moon, stars and ridge keep to the gap between
    /// `left` and `right`, the widths the title and the trailing buttons take.
    pub(crate) fn horizon(p: Palette, sky: ClockSky, left: f32, right: f32) -> impl IntoElement {
        canvas(
            |_, _, _| (),
            move |bounds, _, window, _| paint(p, sky, left, right, bounds, window),
        )
        .absolute()
        .inset_0()
        .size_full()
    }

    fn paint(
        p: Palette,
        sky: ClockSky,
        left: f32,
        right: f32,
        b: Bounds<gpui::Pixels>,
        window: &mut Window,
    ) {
        let w = f32::from(b.size.width);
        let h = f32::from(b.size.height);
        if w < 32. {
            return;
        }
        let mut rect = |x: f32, y: f32, width: f32, height: f32, color: u32| {
            let left = x.max(0.);
            let width = (x + width).min(w) - left;
            let top = y.max(0.);
            let height = (y + height).min(h) - top;
            if width > 0. && height > 0. {
                window.paint_quad(fill(
                    Bounds::new(
                        b.origin + point(px(left), px(top)),
                        size(px(width), px(height)),
                    ),
                    rgb(color),
                ));
            }
        };
        let dark_ink = |dark: u32, light: u32| if p.light { light } else { dark };

        // Subtle time-of-day atmospheric tint.
        let tint = match sky.phase {
            SkyPhase::Night => Some((p.accent, dark_ink(8, 11))),
            SkyPhase::Dawn => Some((p.warning, dark_ink(7, 9))),
            SkyPhase::Dusk => Some((p.error, dark_ink(7, 8))),
            SkyPhase::Day => None,
        };
        if let Some((color, amount)) = tint {
            rect(0., 0., w, h, mix(p.nav, color, amount));
        }

        // Everything below keeps clear of the title and the buttons.
        let (from, to) = (left, w - right);
        if to - from < 40. {
            return;
        }

        let star_count = match sky.phase {
            SkyPhase::Night => STARS.len(),
            SkyPhase::Dawn | SkyPhase::Dusk => 3,
            SkyPhase::Day => 0,
        };
        for (x, y) in STARS.iter().take(star_count) {
            if to - x >= from {
                rect(to - x, *y, 2., 2., mix(p.nav, p.fg, dark_ink(48, 42)));
            }
        }

        // Sun or phased moon crossing the gap.
        let r = if sky.moon { 6. } else { 9. };
        let x0 = (to - 136.).max(from) + r;
        let x1 = to - r;
        let cx = x0 + sky.x * (x1 - x0);
        let cy = (h - 10.) - sky.height * (h - 10. - r - 2.).max(6.);
        if sky.moon {
            let ink = mix(p.nav, p.fg, dark_ink(78, 54));
            let earthshine = mix(p.nav, p.fg, dark_ink(14, 12));
            let k = (std::f32::consts::TAU * sky.moon_phase).cos();
            let mut dy = -r;
            while dy < r {
                let mid = dy + 1.;
                let half = ((r * r - mid * mid).max(0.).sqrt() / 2.).round() * 2.;
                rect(cx - half, cy + dy, half * 2., 2., earthshine);
                let (lit_from, lit_to) = if sky.moon_phase <= 0.5 {
                    (half * k, half)
                } else {
                    (-half, -half * k)
                };
                let (a, c) = ((lit_from / 2.).round() * 2., (lit_to / 2.).round() * 2.);
                if c > a {
                    rect(cx + a, cy + dy, c - a, 2., ink);
                }
                dy += 2.;
            }
        } else {
            let base = match sky.phase {
                SkyPhase::Dawn | SkyPhase::Dusk => mix(p.warning, p.error, 38),
                _ => p.warning,
            };
            let ink = mix(p.nav, base, dark_ink(70, 52));
            let mut dy = -r;
            let mut row = 0;
            while dy < r {
                let mid = dy + 1.;
                let half = ((r * r - mid * mid).max(0.).sqrt() / 2.).round() * 2.;
                if !(dy > r * 0.15 && row % 2 == 1) {
                    rect(cx - half, cy + dy, half * 2., 2., ink);
                }
                dy += 2.;
                row += 1;
            }
        }

        // Stepped arcade ridge along the end of the gap.
        for (i, rise) in HILLS.iter().enumerate() {
            let x = to - (HILLS.len() as f32 * 6.) + i as f32 * 6.;
            if x < from {
                continue;
            }
            rect(
                x,
                h - 8. - rise,
                6.,
                rise + 8.,
                mix(p.nav, p.accent, if p.light { 10 } else { 16 }),
            );
            rect(x, h - 8. - rise, 6., 2., mix(p.nav, p.accent, 34));
        }
    }
}

#[cfg(any(target_os = "ios", target_os = "android"))]
pub(crate) use gpui_sky::horizon;
