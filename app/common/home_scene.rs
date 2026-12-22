//! Shared native canvas. The three equal-width tap targets correspond to
//! the thirds in the postcard. No frames are scheduled by this element.
use super::{Palette, mix};
use gpui::{
    App, Bounds, ClickEvent, Div, IntoElement, ParentElement, Styled, Window, canvas, div, fill,
    point, px, rgb, size,
};
use gpui_component::button::{Button, ButtonVariants as _};
use ox_desk_core::{
    home_scene::{self, Fleet, HEIGHT, Hunt, Ink, View, WIDTH},
    sky_clock::SkyPhase,
};

// Keep highlights and shadows in the right order in both appearances.
fn tones(p: Palette) -> (u32, u32, u32) {
    if p.light {
        (p.fg, p.nav, mix(p.warning, p.nav, 36))
    } else {
        (p.nav, p.fg, p.warning)
    }
}

/// The tiny ox on the game button winks until the next round.
pub(crate) fn mascot(p: Palette, hunt: Hunt) -> impl IntoElement {
    let wink = hunt.target().is_none();
    canvas(
        |_, _, _| (),
        move |b, _, window, _| {
            let (ink, light, fur) = tones(p);
            let muzzle = mix(fur, light, 55);
            let mut rect = |x, y, w, h, color| {
                window.paint_quad(fill(
                    Bounds::new(
                        b.origin + point(px((2 * x) as f32), px((2 * y) as f32)),
                        size(px((2 * w) as f32), px((2 * h) as f32)),
                    ),
                    rgb(color),
                ));
            };
            for x in [0, 14] {
                rect(x, 0, 2, 3, p.fg);
                rect(x, 5, 2, 2, fur);
            }
            rect(1, 2, 14, 2, p.fg);
            rect(2, 4, 12, 4, ink);
            rect(3, 3, 10, 7, fur);
            rect(4, 2, 8, 1, fur);
            rect(6, 1, 3, 2, fur);
            rect(5, 5, 1, 2, ink);
            if wink {
                rect(9, 6, 2, 1, ink);
                rect(12, 0, 2, 1, fur);
            } else {
                rect(10, 5, 1, 2, ink);
            }
            rect(4, 8, 8, 3, muzzle);
            rect(5, 11, 6, 1, fur);
            for x in [6, 9] {
                rect(x, 9, 1, 1, ink);
            }
        },
    )
    .w(px(32.))
    .h(px(24.))
    .flex_shrink_0()
}

pub(crate) fn postcard(
    p: Palette,
    hunt: Hunt,
    fleet: Fleet,
    on_tap: impl Fn(usize, &mut Window, &mut App) + 'static + Clone,
) -> Div {
    let scene = canvas(
        |_, _, _| (),
        move |b, _, window, _| {
            let view = View::now(hunt, fleet);
            let (shadow, light, gold) = tones(p);
            let blue = if p.light {
                mix(p.accent, light, 42)
            } else {
                p.accent
            };
            let (sky, horizon) = match view.sky.phase {
                SkyPhase::Night => (shadow, mix(shadow, blue, 42)),
                SkyPhase::Day => (mix(shadow, blue, 78), blue),
                SkyPhase::Dawn | SkyPhase::Dusk => (mix(shadow, blue, 60), gold),
            };
            let ridge = mix(shadow, blue, 34);
            let water = mix(shadow, blue, 55);
            let trim = mix(shadow, blue, 20);
            let screen = mix(shadow, light, 10);
            let dx = f32::from(b.size.width) / WIDTH as f32;
            let dy = f32::from(b.size.height) / HEIGHT as f32;
            home_scene::paint(view, |x, y, w, h, ink| {
                let color = match ink {
                    Ink::Sky => sky,
                    Ink::Horizon => horizon,
                    Ink::Ridge => ridge,
                    Ink::Water => water,
                    Ink::Reflection => blue,
                    Ink::Light => light,
                    Ink::Shadow => shadow,
                    Ink::Trim => trim,
                    Ink::Wood => p.muted,
                    Ink::Leaf => p.success,
                    Ink::Screen => screen,
                    Ink::Star | Ink::Fur => gold,
                };
                let left = (x as f32 * dx).round();
                let top = (y as f32 * dy).round();
                let width = ((x + w) as f32 * dx).round() - left;
                let height = ((y + h) as f32 * dy).round() - top;
                window.paint_quad(fill(
                    Bounds::new(
                        b.origin + point(px(left), px(top)),
                        size(px(width), px(height)),
                    ),
                    rgb(color),
                ));
            });
        },
    )
    .absolute()
    .inset_0()
    .size_full();
    div()
        .relative()
        .w_full()
        .flex_shrink_0()
        .flex()
        .child(scene)
        .children((0..3).map(|zone| {
            let tap = on_tap.clone();
            let label = match hunt.target() {
                Some(target) if target == zone => [
                    "Catch star 1 of 5",
                    "Catch star 2 of 5",
                    "Catch star 3 of 5",
                    "Catch star 4 of 5",
                    "Catch star 5 of 5",
                ][usize::from(hunt.score())],
                Some(_) => "Sky",
                None => "Five stars! Play again",
            };
            Button::new(("star-hunt", zone))
                .text()
                .accessibility_label(label)
                .flex_1()
                .h_full()
                .on_click(move |_: &ClickEvent, w, cx| tap(zone, w, cx))
        }))
}
