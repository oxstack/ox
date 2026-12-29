//! OX Arcade design system for OX Mobile.
//!
//! Principle: **the cabinet is pixel, the screen is clean.**
//! Chrome, status, and identity carry the 80s arcade palette and pixel sprites
//! shared with OX Desktop (`ox-desktop/src/appearance.rs`, `docs/design/polish-plan.md`),
//! while transcripts, code, diffs, and forms stay calm and legible on phones.

pub(crate) mod cabinet;
pub(crate) mod gallery;
pub(crate) mod haptics;
#[cfg(any(target_os = "ios", target_os = "android"))]
#[path = "../../common/home_scene.rs"]
pub(crate) mod home_scene;
#[cfg(any(target_os = "ios", target_os = "android"))]
pub(crate) mod runner;
pub(crate) mod scene;
pub(crate) mod sky;

#[cfg(any(test, target_os = "ios", target_os = "android"))]
pub(crate) use ox_desk_core::cartridge::cartridge_for_route;
#[cfg(test)]
use ox_desk_core::{cartridge::Cartridge, runtime::Runtime};

/// Touch-first sizing and crisp arcade radii on the 4pt grid (Apple HIG 44pt minimum).
#[allow(dead_code)]
pub(crate) const TOUCH_TARGET: f32 = 44.;
#[allow(dead_code)]
pub(crate) const PRIMARY_HEIGHT: f32 = 48.;
#[allow(dead_code)]
pub(crate) const CONTROL_RADIUS: f32 = 6.;
#[allow(dead_code)]
pub(crate) const CARD_RADIUS: f32 = 8.;
#[allow(dead_code)]
pub(crate) const KEYCAP_BEVEL: f32 = 3.;

/// The OX Arcade house palette, matching `ox-desktop` and `ox-host-web`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Palette {
    pub(crate) bg: u32,
    pub(crate) nav: u32,
    pub(crate) panel: u32,
    pub(crate) raised: u32,
    pub(crate) line: u32,
    pub(crate) line_strong: u32,
    pub(crate) fg: u32,
    pub(crate) muted: u32,
    pub(crate) accent: u32,
    pub(crate) accent_dim: u32,
    pub(crate) on_accent: u32,
    pub(crate) warning: u32,
    pub(crate) success: u32,
    pub(crate) error: u32,
    pub(crate) light: bool,
    pub(crate) motion: bool,
}

impl Palette {
    /// Returns the OX Arcade house palette for dark or light mode.
    pub(crate) const fn house(light: bool) -> Self {
        if light {
            Self {
                bg: 0xf5f5fa,
                nav: 0xffffff,
                panel: 0xeceef8,
                raised: 0xe3e6f4,
                line: 0xa9b0c7,
                line_strong: 0x6875a6,
                fg: 0x191d32,
                muted: 0x47516d,
                accent: 0x465d9c,
                accent_dim: 0x2f4274,
                on_accent: 0xffffff,
                warning: 0x935119,
                success: 0x216747,
                error: 0xa82f35,
                light: true,
                motion: true,
            }
        } else {
            Self {
                bg: 0x191a29,
                nav: 0x12131f,
                panel: 0x222538,
                raised: 0x2d3149,
                line: 0x3d415a,
                line_strong: 0x494c6c,
                fg: 0xf0eff8,
                muted: 0xb4b7ce,
                accent: 0xa6b9ff,
                accent_dim: 0x6b81c8,
                on_accent: 0x12131f,
                warning: 0xf3bc80,
                success: 0x92d9bc,
                error: 0xf3a598,
                light: false,
                motion: true,
            }
        }
    }

    /// Quiet tertiary ink for eyebrows, hairlines, and metadata labels.
    #[allow(dead_code)]
    pub(crate) const fn quiet(self) -> u32 {
        mix(self.muted, self.nav, 30)
    }

    /// The track of a switch that is off, and the thumb of every switch. The
    /// thumb sits on the accent when the switch is on, so one colour has to
    /// stand out from both tracks.
    #[cfg_attr(not(any(target_os = "ios", target_os = "android")), allow(dead_code))]
    pub(crate) const fn switch(self) -> (u32, u32) {
        if self.light {
            (0x8490b5, 0xffffff)
        } else {
            (0x686c8c, 0x12131f)
        }
    }

    /// Best high-contrast ink (`#12131f` or `#ffffff`) on top of `surface`.
    pub(crate) fn on_color(surface: u32) -> u32 {
        let dark = 0x12131f;
        let light = 0xffffff;
        if contrast(dark, surface) >= contrast(light, surface) {
            dark
        } else {
            light
        }
    }
}

const fn mix_channel(a: u32, b: u32, shift: u32, percent: u32) -> u32 {
    (((a >> shift) & 255) * (100 - percent) + ((b >> shift) & 255) * percent + 50) / 100
}

/// Linear channel mix: `percent` of `b` blended into `a`.
pub(crate) const fn mix(a: u32, b: u32, percent: u32) -> u32 {
    (mix_channel(a, b, 16, percent) << 16)
        | (mix_channel(a, b, 8, percent) << 8)
        | mix_channel(a, b, 0, percent)
}

/// Relative luminance per WCAG 2.1.
pub(crate) fn lightness(color: u32) -> f32 {
    let linear = |shift: u32| {
        let v = ((color >> shift) & 255u32) as f32 / 255.;
        if v <= 0.04045 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * linear(16) + 0.7152 * linear(8) + 0.0722 * linear(0)
}

/// WCAG contrast ratio between two sRGB colors.
pub(crate) fn contrast(a: u32, b: u32) -> f32 {
    let (x, y) = (lightness(a), lightness(b));
    (x.max(y) + 0.05) / (x.min(y) + 0.05)
}

/// 7x7 pixel tab icons for the bottom navigation bar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)]
pub(crate) enum TabIcon {
    Home,
    Hosts,
    Settings,
    /// A gear for the conversation's Tools key, distinct from the Settings tab's sliders.
    Tools,
}

impl TabIcon {
    #[allow(dead_code)]
    pub(crate) const fn pixels(self) -> [u8; 7] {
        match self {
            // Crisp 7x7 arcade house silhouette.
            Self::Home => [
                0b0001000, // ...#...
                0b0011100, // ..###..
                0b0111110, // .#####.
                0b1111111, // #######
                0b0100010, // .#...#.
                0b0101010, // .#.#.#.
                0b0111110, // .#####.
            ],
            Self::Hosts => [
                0b1111111, 0b1011111, 0b1111111, 0b0000000, 0b1111111, 0b1011111, 0b1111111,
            ],
            // Crisp 7x7 arcade control sliders.
            Self::Settings => [
                0b0011000, // ..##...
                0b1111111, // #######
                0b0011000, // ..##...
                0b0000000, // .......
                0b0000110, // ....##.
                0b1111111, // #######
                0b0000110, // ....##.
            ],
            // Crisp 7x7 arcade gear: four teeth around a hollow hub.
            Self::Tools => [
                0b0010100, // ..#.#..
                0b0111110, // .#####.
                0b1100011, // ##...##
                0b0100010, // .#...#.
                0b1100011, // ##...##
                0b0111110, // .#####.
                0b0010100, // ..#.#..
            ],
        }
    }
}

/// 5x5 pixel arrow for rows that expand: right when closed, down when open.
#[cfg_attr(not(any(target_os = "ios", target_os = "android")), allow(dead_code))]
pub(crate) const fn disclosure_pixels(open: bool) -> [u8; 5] {
    if open {
        [0b00000, 0b11111, 0b01110, 0b00100, 0b00000]
    } else {
        [0b01000, 0b01100, 0b01110, 0b01100, 0b01000]
    }
}

/// 11x10 pixel keyboard glyph for show/hide keyboard key caps. The hide
/// variant adds a down chevron under the keys, as the system symbol does.
#[cfg_attr(not(any(target_os = "ios", target_os = "android")), allow(dead_code))]
pub(crate) const fn keyboard_pixels(hide: bool) -> [u16; 10] {
    [
        0b11111111111, // ###########
        0b10000000001, // #.........#
        0b10101010101, // #.#.#.#.#.#
        0b10000000001, // #.........#
        0b10111111101, // #.#######.#
        0b10000000001, // #.........#
        0b11111111111, // ###########
        0,
        if hide { 0b00011111000 } else { 0 }, // ...#####...
        if hide { 0b00000100000 } else { 0 }, // .....#.....
    ]
}

/// How much of its own ink a status pill mixes into the card, in percent. A
/// light card needs less before the label drops under 4.5:1.
#[allow(dead_code)]
pub(crate) const fn pill_tint(p: Palette) -> u32 {
    if p.light { 10 } else { 16 }
}

/// Pressed touch-down surface for tappable arcade cards.
#[allow(dead_code)]
pub(crate) const fn pressed_card_bg(p: Palette) -> u32 {
    mix(p.panel, p.accent, 18)
}

/// Pressed touch-down surface for bottom tab bar items.
#[allow(dead_code)]
pub(crate) const fn pressed_tab_bg(p: Palette) -> u32 {
    mix(p.nav, p.accent, 14)
}

/// Semantic tone for arcade banners, badges, and status chips.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)]
pub(crate) enum Tone {
    Accent,
    Success,
    Warning,
    Error,
    Muted,
}

impl Tone {
    #[allow(dead_code)]
    pub(crate) const fn color(self, p: Palette) -> u32 {
        match self {
            Self::Accent => p.accent,
            Self::Success => p.success,
            Self::Warning => p.warning,
            Self::Error => p.error,
            Self::Muted => p.muted,
        }
    }
}

/// Query whether the device requests reduced motion.
#[cfg(target_os = "ios")]
pub(crate) fn reduce_motion_enabled() -> bool {
    unsafe extern "C" {
        fn ox_ios_reduce_motion_enabled() -> bool;
    }
    unsafe { ox_ios_reduce_motion_enabled() }
}

#[cfg(target_os = "android")]
fn android_animators_enabled() -> Option<bool> {
    use gpui_mobile::android::jni::with_env;
    use jni::{jni_sig, jni_str};

    // Remove animations also sets the system's animator duration scale to zero.
    with_env(|env| {
        env.call_static_method(
            jni_str!("android/animation/ValueAnimator"),
            jni_str!("areAnimatorsEnabled"),
            jni_sig!("()Z"),
            &[],
        )
        .and_then(|value| value.z())
        .map_err(|error| {
            env.exception_clear();
            error.to_string()
        })
    })
    .ok()
}

#[cfg(target_os = "ios")]
pub(crate) fn phone_motion_allowed() -> Option<bool> {
    Some(!reduce_motion_enabled())
}

#[cfg(target_os = "android")]
pub(crate) fn phone_motion_allowed() -> Option<bool> {
    android_animators_enabled()
}

#[cfg(any(target_os = "ios", target_os = "android"))]
mod gpui_impl {
    use super::*;
    use gpui::{
        App, Bounds, Div, ElementId, FontWeight, Global, InteractiveElement as _, IntoElement,
        ParentElement as _, SharedString, Stateful, StatefulInteractiveElement as _, Styled as _,
        canvas, div, fill, point, prelude::FluentBuilder as _, px, rgb, size,
    };
    use gpui_component::{
        ActiveTheme as _, Theme, ThemeMode,
        button::{Button, ButtonVariants as _},
    };
    use ox_desk_core::cartridge::Cartridge;

    impl Global for Palette {}

    impl Palette {
        pub(crate) fn get(cx: &App) -> Self {
            cx.try_global::<Self>()
                .copied()
                .unwrap_or_else(|| Self::house(!cx.theme().is_dark()))
        }
    }

    pub(crate) fn refresh_motion(cx: &mut App, motion: bool) -> bool {
        let mut palette = Palette::get(cx);
        cx.set_reduce_motion(!motion);
        if palette.motion == motion {
            return false;
        }
        palette.motion = motion;
        cx.set_global(palette);
        true
    }

    /// Apply the OX Arcade house palette across every `gpui_component` token so
    /// every screen, button, input, card, list, and switch shares one cohesive
    /// dark or light arcade visual language.
    pub(crate) fn apply_theme(cx: &mut App, dark: bool, font_size: f32, motion: bool) {
        let mut palette = Palette::house(!dark);
        palette.motion = motion;
        cx.set_reduce_motion(!motion);
        Theme::change(
            if dark {
                ThemeMode::Dark
            } else {
                ThemeMode::Light
            },
            None,
            cx,
        );
        let on_error = Palette::on_color(palette.error);
        let on_warning = Palette::on_color(palette.warning);
        let on_success = Palette::on_color(palette.success);
        let raised_hover = mix(palette.raised, palette.fg, 8);
        let raised_active = mix(palette.raised, palette.accent, 22);
        let panel_hover = mix(palette.panel, palette.fg, 6);
        let panel_active = mix(palette.panel, palette.accent, 18);
        let primary_hover = mix(palette.accent, palette.fg, 14);
        let primary_active = palette.accent_dim;
        let selection = mix(palette.bg, palette.accent, 38);
        // The component library's own default names a desktop font, which both
        // phones replace with their proportional system face.
        let mono = crate::terminal_grid_view::mono_family(cx);

        Theme::update(cx, |theme| {
            theme.mono_font_family = mono.into();
            theme.font_size = px(font_size);
            theme.mono_font_size = px((font_size - 1.).max(12.));
            theme.radius = px(CONTROL_RADIUS);
            theme.radius_lg = px(CARD_RADIUS);
            theme.shadow = false;

            let c = &mut theme.colors;
            c.background = rgb(palette.bg).into();
            c.foreground = rgb(palette.fg).into();
            c.border = rgb(palette.line).into();
            c.window_border = rgb(palette.line_strong).into();
            c.input = rgb(palette.line_strong).into();

            c.title_bar = rgb(palette.nav).into();
            c.title_bar_border = rgb(palette.line).into();
            c.status_bar = rgb(palette.nav).into();
            c.status_bar_border = rgb(palette.line).into();

            c.sidebar = rgb(palette.nav).into();
            c.sidebar_foreground = rgb(palette.fg).into();
            c.sidebar_border = rgb(palette.line).into();
            c.sidebar_accent = rgb(palette.raised).into();
            c.sidebar_accent_foreground = rgb(palette.fg).into();
            c.sidebar_primary = rgb(palette.accent).into();
            c.sidebar_primary_foreground = rgb(palette.on_accent).into();

            c.list = rgb(palette.bg).into();
            c.list_even = rgb(mix(palette.bg, palette.panel, 50)).into();
            c.list_head = rgb(palette.nav).into();
            c.list_hover = rgb(palette.raised).into();
            c.list_active = rgb(selection).into();
            c.list_active_border = rgb(palette.accent).into();
            c.list_highlight_foreground = rgb(palette.accent).into();

            c.muted = rgb(palette.panel).into();
            c.muted_foreground = rgb(palette.muted).into();
            c.popover = rgb(palette.panel).into();
            c.popover_foreground = rgb(palette.fg).into();
            c.group_box = rgb(palette.panel).into();
            c.group_box_foreground = rgb(palette.fg).into();
            c.accordion = rgb(palette.panel).into();
            c.skeleton = rgb(palette.raised).into();

            c.primary = rgb(palette.accent).into();
            c.primary_foreground = rgb(palette.on_accent).into();
            c.primary_hover = rgb(primary_hover).into();
            c.primary_active = rgb(primary_active).into();

            c.secondary = rgb(palette.panel).into();
            c.secondary_foreground = rgb(palette.fg).into();
            c.secondary_hover = rgb(panel_hover).into();
            c.secondary_active = rgb(panel_active).into();

            c.accent = rgb(palette.raised).into();
            c.accent_foreground = rgb(palette.fg).into();
            c.selection = rgb(selection).into();
            c.link = rgb(palette.accent).into();
            c.link_hover = rgb(primary_hover).into();
            c.link_active = rgb(palette.accent_dim).into();
            c.caret = rgb(palette.accent).into();
            c.ring = rgb(palette.accent).into();
            c.progress_bar = rgb(palette.accent).into();
            c.slider_bar = rgb(palette.accent).into();
            c.slider_thumb = rgb(palette.fg).into();
            let (switch_off, switch_thumb) = palette.switch();
            c.switch = rgb(switch_off).into();
            c.switch_thumb = rgb(switch_thumb).into();
            c.scrollbar = rgb(palette.nav).into();
            c.scrollbar_thumb = rgb(palette.line_strong).into();
            c.scrollbar_thumb_hover = rgb(palette.accent).into();

            // Default buttons read `button*`, giving every touch button crisp
            // raised-indigo arcade surfaces instead of flat stock grays.
            c.button = rgb(palette.raised).into();
            c.button_foreground = rgb(palette.fg).into();
            c.button_hover = rgb(raised_hover).into();
            c.button_active = rgb(raised_active).into();

            c.button_primary = rgb(palette.accent).into();
            c.button_primary_foreground = rgb(palette.on_accent).into();
            c.button_primary_hover = rgb(primary_hover).into();
            c.button_primary_active = rgb(primary_active).into();

            c.button_secondary = rgb(palette.panel).into();
            c.button_secondary_foreground = rgb(palette.fg).into();
            c.button_secondary_hover = rgb(panel_hover).into();
            c.button_secondary_active = rgb(panel_active).into();

            c.danger = rgb(palette.error).into();
            c.danger_foreground = rgb(on_error).into();
            c.danger_hover = rgb(mix(palette.error, palette.fg, 14)).into();
            c.danger_active = rgb(mix(palette.error, palette.bg, 16)).into();
            c.button_danger = c.danger;
            c.button_danger_foreground = c.danger_foreground;
            c.button_danger_hover = c.danger_hover;
            c.button_danger_active = c.danger_active;

            c.warning = rgb(palette.warning).into();
            c.warning_foreground = rgb(on_warning).into();
            c.warning_hover = rgb(mix(palette.warning, palette.fg, 14)).into();
            c.warning_active = rgb(mix(palette.warning, palette.bg, 16)).into();
            c.button_warning = c.warning;
            c.button_warning_foreground = c.warning_foreground;
            c.button_warning_hover = c.warning_hover;
            c.button_warning_active = c.warning_active;

            c.success = rgb(palette.success).into();
            c.success_foreground = rgb(on_success).into();
            c.success_hover = rgb(mix(palette.success, palette.fg, 14)).into();
            c.success_active = rgb(mix(palette.success, palette.bg, 16)).into();
            c.button_success = c.success;
            c.button_success_foreground = c.success_foreground;
            c.button_success_hover = c.success_hover;
            c.button_success_active = c.success_active;

            c.info = rgb(palette.accent).into();
            c.info_foreground = rgb(palette.on_accent).into();
            c.info_hover = rgb(primary_hover).into();
            c.info_active = rgb(primary_active).into();
            c.button_info = c.info;
            c.button_info_foreground = c.info_foreground;
            c.button_info_hover = c.info_hover;
            c.button_info_active = c.info_active;

            c.tab = rgb(palette.nav).into();
            c.tab_foreground = rgb(palette.muted).into();
            c.tab_bar = rgb(palette.nav).into();
            c.tab_bar_segmented = rgb(palette.panel).into();
            c.tab_active = rgb(palette.raised).into();
            c.tab_active_foreground = rgb(palette.fg).into();

            c.table = rgb(palette.bg).into();
            c.table_even = c.list_even;
            c.table_head = rgb(palette.nav).into();
            c.table_head_foreground = rgb(palette.muted).into();
            c.table_foot = rgb(palette.nav).into();
            c.table_foot_foreground = rgb(palette.muted).into();
            c.table_hover = rgb(palette.raised).into();
            c.table_active = rgb(selection).into();
            c.table_active_border = rgb(palette.accent).into();
            c.table_row_border = rgb(palette.line).into();

            c.red = rgb(palette.error).into();
            c.green = rgb(palette.success).into();
            c.yellow = rgb(palette.warning).into();
            c.blue = rgb(palette.accent).into();
        });
        cx.set_global(palette);
    }

    /// Android 12 and later ship Roboto as one variable file, which the text
    /// system can only draw at its regular weight. Static faces of the same
    /// family give headings and labels their real weight.
    #[cfg(target_os = "android")]
    pub(crate) fn install_bold_faces(cx: &App) {
        use std::borrow::Cow;
        let faces = vec![
            Cow::Borrowed(include_bytes!("../../common/assets/Roboto-Medium.ttf").as_slice()),
            Cow::Borrowed(include_bytes!("../../common/assets/Roboto-Bold.ttf").as_slice()),
        ];
        if let Err(error) = cx.text_system().add_fonts(faces) {
            log::warn!("Could not load the bold Roboto faces: {error:#}");
        }
    }

    /// Update only the base font size while preserving the OX Arcade palette
    /// and matching `mono_font_size = base - 1`.
    pub(crate) fn apply_font_size(cx: &mut App, font_size: f32) {
        let target = px(font_size);
        let mono = px((font_size - 1.).max(12.));
        if cx.theme().font_size != target || cx.theme().mono_font_size != mono {
            Theme::update(cx, |theme| {
                theme.font_size = target;
                theme.mono_font_size = mono;
            });
        }
    }

    /// Hand-lettered pixel OX cabinet marquee matching OX Desktop.
    /// Uses exact integer pixel grids for both full (3px cells) and compact (2px cells)
    /// sizes so strokes stay razor-sharp on retina displays.
    pub(crate) fn marquee(p: Palette, hot: bool, compact: bool) -> impl IntoElement {
        const LETTERS: [&[u8]; 7] = [
            b".####..##...##",
            b"##..##.##...##",
            b"##..##..##.##.",
            b"##..##...###..",
            b"##..##..##.##.",
            b"##..##.##...##",
            b".####..##...##",
        ];
        let (width, height) = if compact { (44., 28.) } else { (64., 40.) };
        canvas(
            |_, _, _| (),
            move |bounds, _, window, _| {
                let mut block = |x: f32, y: f32, w: f32, h: f32, color: u32| {
                    let origin = bounds.origin + point(px(x), px(y));
                    window.paint_quad(fill(Bounds::new(origin, size(px(w), px(h))), rgb(color)));
                };
                let ink = if hot { p.warning } else { p.accent };
                let edge = if hot {
                    p.error
                } else {
                    mix(p.accent, p.fg, 50)
                };
                let (outer, inner, top_bar, bottom_bar, ox, oy, cell, shadow_offset) = if compact {
                    (
                        [(3., 1., 38., 26.), (1., 3., 42., 22.)],
                        [(4., 2., 36., 24.), (2., 4., 40., 20.)],
                        (5., 4., 9., 1.),
                        (30., 23., 8., 1.),
                        8.,
                        6.,
                        2.,
                        1.,
                    )
                } else {
                    (
                        [(4., 1., 55., 37.), (1., 4., 61., 31.)],
                        [(5., 3., 53., 33.), (3., 6., 57., 27.)],
                        (7., 5., 13., 1.),
                        (45., 33., 10., 1.),
                        10.,
                        8.,
                        3.,
                        2.,
                    )
                };
                // Clipped corners follow an arcade cabinet marquee silhouette.
                for (x, y, w, h) in outer {
                    block(x, y, w, h, p.line_strong);
                }
                for (x, y, w, h) in inner {
                    block(x, y, w, h, p.bg);
                }
                block(top_bar.0, top_bar.1, top_bar.2, top_bar.3, edge);
                block(bottom_bar.0, bottom_bar.1, bottom_bar.2, bottom_bar.3, ink);
                for (dx, dy, shadow) in [(shadow_offset, shadow_offset, true), (0., 0., false)] {
                    for (y, row) in LETTERS.iter().enumerate() {
                        for (x, &bit) in row.iter().enumerate() {
                            if bit == b'#' {
                                let color = if shadow {
                                    mix(p.bg, ink, 32)
                                } else if y < 2 {
                                    edge
                                } else {
                                    ink
                                };
                                block(
                                    ox + x as f32 * cell + dx,
                                    oy + y as f32 * cell + dy,
                                    cell,
                                    cell,
                                    color,
                                );
                            }
                        }
                    }
                }
            },
        )
        .w(px(width))
        .h(px(height))
        .flex_shrink_0()
    }

    /// The running 8-frame pixel ox sprite matching OX Desktop.
    pub(crate) fn ox(p: Palette, frame: u8, unit: f32) -> impl IntoElement {
        canvas(
            |_, _, _| (),
            move |bounds, _, window, _| {
                let mut rect = |x: i32, y: i32, w: i32, h: i32, color: u32| {
                    let origin = bounds.origin + point(px(x as f32 * unit), px(y as f32 * unit));
                    window.paint_quad(fill(
                        Bounds::new(origin, size(px(w as f32 * unit), px(h as f32 * unit))),
                        rgb(color),
                    ));
                };
                let f = frame % 8;
                let bounce = i32::from(matches!(f, 2 | 3 | 6 | 7));
                let step = [0, 1, 1, 0, 0, -1, -1, 0][usize::from(f)];
                rect(3, 4 + bounce, 2, 1, p.accent);
                rect(2, 3 + bounce, 1, 2, p.accent);
                rect(5, 3 + bounce, 9, 4, p.accent);
                rect(13, 2 + bounce, 4, 4, p.accent);
                rect(16, 4 + bounce, 3, 2, p.accent);
                rect(12, bounce, 1, 2, p.fg);
                rect(13, 1 + bounce, 1, 1, p.fg);
                rect(16, 1 + bounce, 2, 1, p.fg);
                rect(17, bounce, 1, 1, p.fg);
                rect(15, 3 + bounce, 1, 1, p.on_accent);
                rect(6, 7 + bounce, 1, 1, p.accent);
                rect(6 + step, 8 + bounce, 2, 1, p.accent);
                rect(12, 7 + bounce, 1, 1, p.accent);
                rect(12 - step, 8 + bounce, 2, 1, p.accent);
                rect(2 + (7 - i32::from(f)) % 4, 10, 2, 1, p.line_strong);
                rect(13 + (7 - i32::from(f)) % 5, 10, 3, 1, p.line_strong);
            },
        )
        .w(px(unit * 20.))
        .h(px(unit * 11.))
        .flex_shrink_0()
    }

    /// Two-tone campfire with rising embers behind the running amber ox (YOLO).
    pub(crate) fn flame(p: Palette, frame: u8) -> impl IntoElement {
        let f = usize::from(frame % 8);
        let hot = Palette {
            accent: p.warning,
            ..p
        };
        div()
            .relative()
            .w(px(40.))
            .h(px(31.))
            .flex_shrink_0()
            .child(
                canvas(
                    |_, _, _| (),
                    move |bounds, _, window, _| {
                        let mut pixel = |x: usize, y: usize, w: usize, h: usize, color: u32| {
                            let origin =
                                bounds.origin + point(px((x * 2) as f32), px((y * 2) as f32));
                            window.paint_quad(fill(
                                Bounds::new(origin, size(px((w * 2) as f32), px((h * 2) as f32))),
                                rgb(color),
                            ));
                        };
                        let tips = [2, 3, 4, 3, 4, 6, 5, 3, 2, 4, 5, 3];
                        for i in 0..12 {
                            let h = tips[(i + f) % tips.len()];
                            pixel(4 + i, 10 - h, 1, h, p.error);
                            pixel(4 + i, 10 - h / 2, 1, h / 2, p.warning);
                        }
                        pixel(7 + (f / 3), 3 - (f % 4), 1, 1, p.error);
                        pixel(14 - (f / 4), 3 - (f + 2) % 4, 1, 1, p.warning);
                    },
                )
                .absolute()
                .size_full(),
            )
            .child(div().absolute().bottom_0().child(ox(hot, frame, 2.)))
    }

    /// 7x7 provider cartridge glyph shared with OX Desktop via `ox-desk-core`.
    #[allow(dead_code)]
    pub(crate) fn cartridge(p: Palette, kind: Cartridge, vivid: bool) -> impl IntoElement {
        let pattern = kind.pixels();
        let color = match kind {
            Cartridge::Codex => p.accent,
            Cartridge::Claude => p.warning,
            Cartridge::Antigravity => mix(p.accent, p.fg, 32),
            Cartridge::Api => mix(p.fg, p.accent, 48),
            Cartridge::Worker => p.muted,
        };
        let ink = if vivid {
            color
        } else {
            mix(mix(color, p.muted, 60), p.nav, 30)
        };
        canvas(
            |_, _, _| (),
            move |bounds, _, window, _| {
                for (y, line) in pattern.iter().enumerate() {
                    for x in 0..7 {
                        if line & (1 << (6 - x)) != 0 {
                            window.paint_quad(fill(
                                Bounds::new(
                                    bounds.origin + point(px((x * 2) as f32), px((y * 2) as f32)),
                                    size(px(2.), px(2.)),
                                ),
                                rgb(ink),
                            ));
                        }
                    }
                }
            },
        )
        .w(px(14.))
        .h(px(14.))
        .flex_shrink_0()
    }

    /// Crisp 7x7 pixel navigation icon for bottom tabs (14x14pt on 2px grid).
    #[allow(dead_code)]
    pub(crate) fn tab_icon(p: Palette, kind: TabIcon, active: bool) -> impl IntoElement {
        let pattern = kind.pixels();
        let ink = if active { p.accent } else { p.muted };
        canvas(
            |_, _, _| (),
            move |bounds, _, window, _| {
                for (y, line) in pattern.iter().enumerate() {
                    for x in 0..7 {
                        if line & (1 << (6 - x)) != 0 {
                            window.paint_quad(fill(
                                Bounds::new(
                                    bounds.origin + point(px((x * 2) as f32), px((y * 2) as f32)),
                                    size(px(2.), px(2.)),
                                ),
                                rgb(ink),
                            ));
                        }
                    }
                }
            },
        )
        .w(px(14.))
        .h(px(14.))
        .flex_shrink_0()
    }

    /// Pixel keyboard glyph (22x20pt on a 2pt grid) for keyboard key caps.
    pub(crate) fn keyboard_glyph(ink: u32, hide: bool) -> impl IntoElement {
        let pattern = keyboard_pixels(hide);
        canvas(
            |_, _, _| (),
            move |bounds, _, window, _| {
                for (y, line) in pattern.iter().enumerate() {
                    for x in 0..11 {
                        if line & (1 << (10 - x)) != 0 {
                            window.paint_quad(fill(
                                Bounds::new(
                                    bounds.origin + point(px((x * 2) as f32), px((y * 2) as f32)),
                                    size(px(2.), px(2.)),
                                ),
                                rgb(ink),
                            ));
                        }
                    }
                }
            },
        )
        .w(px(22.))
        .h(px(20.))
        .flex_shrink_0()
    }

    /// Pixel key face (22x18pt on a 2pt grid) from 11-column rows, leftmost
    /// column in the high bit. Draws symbols the phone's fonts may lack.
    pub(crate) fn key_glyph(ink: u32, rows: [u16; 9]) -> impl IntoElement {
        canvas(
            |_, _, _| (),
            move |bounds, _, window, _| {
                for (y, line) in rows.iter().enumerate() {
                    for x in 0..11 {
                        if line & (1 << (10 - x)) != 0 {
                            window.paint_quad(fill(
                                Bounds::new(
                                    bounds.origin + point(px((x * 2) as f32), px((y * 2) as f32)),
                                    size(px(2.), px(2.)),
                                ),
                                rgb(ink),
                            ));
                        }
                    }
                }
            },
        )
        .w(px(22.))
        .h(px(18.))
        .flex_shrink_0()
    }

    /// Pixel disclosure arrow (10x10pt on a 2pt grid) for rows that expand.
    /// Android's fonts lack the small triangles, and iOS draws them tiny.
    pub(crate) fn disclosure(ink: u32, open: bool) -> impl IntoElement {
        let rows = disclosure_pixels(open);
        canvas(
            |_, _, _| (),
            move |bounds, _, window, _| {
                for (y, line) in rows.iter().enumerate() {
                    for x in 0..5 {
                        if line & (1 << (4 - x)) != 0 {
                            window.paint_quad(fill(
                                Bounds::new(
                                    bounds.origin + point(px((x * 2) as f32), px((y * 2) as f32)),
                                    size(px(2.), px(2.)),
                                ),
                                rgb(ink),
                            ));
                        }
                    }
                }
            },
        )
        .w(px(10.))
        .h(px(10.))
        .flex_shrink_0()
    }

    /// The mark beside a choice: a round mark picks one, a square mark toggles.
    pub(crate) fn choice_mark(p: Palette, selected: bool, multi: bool) -> Div {
        let radius = if multi { 3. } else { 9. };
        div()
            .size(px(18.))
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(radius))
            .border_2()
            .border_color(rgb(if selected { p.accent } else { p.muted }))
            .when(selected, |mark| {
                mark.child(
                    div()
                        .size(px(8.))
                        .rounded(px(if multi { 1. } else { 4. }))
                        .bg(rgb(p.accent)),
                )
            })
    }

    /// The 3pt semantic bar on a card's left edge. It stops short of the
    /// rounded corners, because GPUI clips children to a rectangle.
    pub(crate) fn stripe(color: u32) -> Div {
        div()
            .w(px(3.))
            .my(px(CARD_RADIUS))
            .flex_shrink_0()
            .rounded(px(1.5))
            .bg(rgb(color))
    }

    /// Arcade section header: short accent dash, uppercase monospaced label, and hairline rule.
    #[allow(dead_code)]
    pub(crate) fn section_rule(p: Palette, title: impl Into<SharedString>, cx: &App) -> Div {
        div()
            .flex()
            .w_full()
            .flex_shrink_0()
            .items_center()
            .gap(px(8.))
            .pt(px(6.))
            .pb(px(2.))
            .child(div().w(px(12.)).h(px(2.)).flex_shrink_0().bg(rgb(p.accent)))
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .font_family(cx.theme().mono_font_family.clone())
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(p.muted))
                    .child(title.into()),
            )
            .child(div().flex_1().min_w(px(12.)).h(px(1.)).bg(rgb(p.line)))
    }

    /// Crisp semantic status chip for live states (`RUNNING`, `NEEDS YOU`, `READY`).
    #[allow(dead_code)]
    pub(crate) fn status_pill(
        p: Palette,
        tone: Tone,
        label: impl Into<SharedString>,
        cx: &App,
    ) -> Div {
        let color = tone.color(p);
        let fill_color = mix(p.panel, color, pill_tint(p));
        div()
            .flex()
            .items_center()
            .gap(px(6.))
            .flex_shrink_0()
            .max_w_full()
            .px(px(8.))
            .py(px(3.))
            .rounded(px(4.))
            .bg(rgb(fill_color))
            .border_1()
            .border_color(rgb(mix(p.line, color, 45)))
            .child(
                div()
                    .w(px(6.))
                    .h(px(6.))
                    .flex_shrink_0()
                    .rounded(px(1.))
                    .bg(rgb(color)),
            )
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .font_family(cx.theme().mono_font_family.clone())
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(color))
                    .child(label.into()),
            )
    }

    /// Semantic arcade banner with a 3px colored left stripe on a calm `panel` card.
    pub(crate) fn banner(
        p: Palette,
        tone: Tone,
        label: &'static str,
        message: impl Into<SharedString>,
        cx: &App,
    ) -> Div {
        let stripe = tone.color(p);
        div()
            .flex()
            .flex_row()
            .flex_shrink_0()
            .overflow_hidden()
            .rounded(px(CARD_RADIUS))
            .bg(rgb(p.panel))
            .border_1()
            .border_color(rgb(p.line))
            .child(self::stripe(stripe))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .gap(px(4.))
                    .pl(px(9.))
                    .pr(px(12.))
                    .py(px(10.))
                    .child(
                        div()
                            .font_family(cx.theme().mono_font_family.clone())
                            .text_xs()
                            .font_weight(FontWeight::BOLD)
                            .text_color(rgb(stripe))
                            .child(label),
                    )
                    .child(div().text_sm().text_color(rgb(p.fg)).child(message.into())),
            )
    }

    /// Semantic arcade banner with a trailing `Dismiss` control, light haptic feedback,
    /// and consistent touch spacing.
    pub(crate) fn banner_dismiss(
        p: Palette,
        tone: Tone,
        label: &'static str,
        message: impl Into<SharedString>,
        dismiss_id: impl Into<gpui::ElementId>,
        on_dismiss: impl Fn(&gpui::ClickEvent, &mut gpui::Window, &mut App) + 'static,
        cx: &App,
    ) -> Div {
        use gpui_component::button::ButtonVariants as _;
        banner(p, tone, label, message, cx).child(
            div().flex().items_center().pr(px(8.)).child(
                crate::mobile::button(dismiss_id, "Dismiss")
                    .ghost()
                    .on_click(move |event, window, cx| {
                        haptics::trigger(haptics::Haptic::Light);
                        on_dismiss(event, window, cx);
                    }),
            ),
        )
    }

    struct ErrorCopy {
        key: u64,
        until: std::time::Instant,
    }
    impl Global for ErrorCopy {}

    /// What a Dismiss control does to the app that shows the banner.
    pub(crate) type Dismiss = Box<
        dyn Fn(
            &mut crate::mobile::Mobile,
            &mut gpui::Window,
            &mut gpui::Context<crate::mobile::Mobile>,
        ),
    >;

    /// A diagnostic banner with equally weighted, wrapping touch actions: Copy, Send to
    /// agent and Dismiss. The caller clears the error on Dismiss; the next one shows.
    pub(crate) fn error_banner_dismiss(
        p: Palette,
        ids: (&'static str, &'static str),
        message: &str,
        source: (&str, Option<std::path::PathBuf>),
        can_send: bool,
        dismiss: (&'static str, Dismiss),
        cx: &mut gpui::Context<crate::mobile::Mobile>,
    ) -> Stateful<Div> {
        error_card(p, ids, message, source, can_send, dismiss, cx)
    }

    fn error_card(
        p: Palette,
        (id, label): (&'static str, &'static str),
        message: &str,
        (location, project): (&str, Option<std::path::PathBuf>),
        can_send: bool,
        (dismiss_id, dismiss): (&'static str, Dismiss),
        cx: &mut gpui::Context<crate::mobile::Mobile>,
    ) -> Stateful<Div> {
        use gpui_component::Disableable as _;
        use std::{
            hash::{Hash, Hasher},
            time::{Duration, Instant},
        };

        let mut digest = std::hash::DefaultHasher::new();
        (id, message, location, &project).hash(&mut digest);
        let key = digest.finish();
        let copy_label = if cx
            .try_global::<ErrorCopy>()
            .is_some_and(|copy| copy.key == key && copy.until > Instant::now())
        {
            "Copied ✓"
        } else {
            "Copy"
        };
        let text = message.to_owned();
        let copy = text.clone();
        let location = location.to_owned();
        div()
            .id(id)
            .flex()
            .flex_col()
            .gap(px(4.))
            .child(banner(p, Tone::Error, label, message.to_owned(), cx))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap(px(4.))
                    .child(
                        crate::mobile::button("copy", copy_label)
                            .ghost()
                            .on_click(cx.listener(move |app, _, _, cx| {
                                if !crate::turn_review::write_clipboard(&copy) {
                                    app.failure(
                                        std::io::Error::other("Could not copy the error message."),
                                        cx,
                                    );
                                    return;
                                }
                                haptics::trigger(haptics::Haptic::Light);
                                let duration = Duration::from_millis(1_500);
                                cx.set_global(ErrorCopy {
                                    key,
                                    until: Instant::now() + duration,
                                });
                                cx.notify();
                                cx.spawn(async move |_, cx| {
                                    cx.background_executor().timer(duration).await;
                                    let _ = cx.update(|cx| cx.refresh_windows());
                                })
                                .detach();
                            })),
                    )
                    .child(
                        crate::mobile::button("send-to-agent", "Send to agent")
                            .ghost()
                            .disabled(!can_send)
                            .on_click(cx.listener(move |app, _, window, cx| {
                                haptics::trigger(haptics::Haptic::Light);
                                app.send_error_report(
                                    ox_desk_core::error_report::ErrorReport::new(
                                        &text,
                                        &location,
                                        project.clone(),
                                    ),
                                    window,
                                    cx,
                                );
                            })),
                    )
                    .child(
                        crate::mobile::button(dismiss_id, "Dismiss")
                            .ghost()
                            .on_click(cx.listener(move |app, _, window, cx| {
                                haptics::trigger(haptics::Haptic::Light);
                                dismiss(app, window, cx);
                                cx.notify();
                            })),
                    ),
            )
    }

    /// Crisp arcade card surface with `1px` border and 8pt radius.
    #[allow(dead_code)]
    pub(crate) fn card(p: Palette) -> Div {
        div()
            .flex()
            .flex_col()
            .flex_shrink_0()
            .gap(px(8.))
            .p(px(12.))
            .rounded(px(CARD_RADIUS))
            .bg(rgb(p.panel))
            .border_1()
            .border_color(rgb(p.line))
    }

    /// Tappable list-row card on the 12pt horizontal grid, highlighted when selected.
    #[allow(dead_code)]
    pub(crate) fn selectable_card(p: Palette, selected: bool) -> Div {
        div()
            .flex()
            .flex_col()
            .flex_shrink_0()
            .min_h(px(TOUCH_TARGET))
            .gap(px(4.))
            .px(px(12.))
            .py(px(10.))
            .rounded(px(CARD_RADIUS))
            .bg(rgb(if selected { p.raised } else { p.panel }))
            .border_1()
            .border_color(rgb(if selected { p.accent } else { p.line }))
    }

    /// Interactive list-row card with tactile touch-down (`.active`) feedback.
    #[allow(dead_code)]
    pub(crate) fn tappable_card(
        id: impl Into<ElementId>,
        p: Palette,
        selected: bool,
    ) -> Stateful<Div> {
        let active_bg = pressed_card_bg(p);
        let active_border = p.accent;
        selectable_card(p, selected)
            .id(id)
            .active(move |style| style.bg(rgb(active_bg)).border_color(rgb(active_border)))
    }

    /// Signature OX Arcade primary key-cap CTA: 48pt height, accent fill, and a
    /// crisp 3pt bottom bevel in `accent_dim`.
    pub(crate) fn primary_keycap(button: Button, p: Palette) -> Button {
        button
            .primary()
            .h(px(PRIMARY_HEIGHT))
            .border_b(px(KEYCAP_BEVEL))
            .border_color(rgb(p.accent_dim))
    }

    /// The same key while it cannot be pressed: the bevel keeps its height, so
    /// nothing moves, and loses its light.
    pub(crate) fn disabled_keycap(button: Button, p: Palette) -> Button {
        button
            .h(px(PRIMARY_HEIGHT))
            .border_b(px(KEYCAP_BEVEL))
            .border_color(rgb(p.line))
    }

    /// Recessed monospace well for shell commands, paths, and tool output.
    pub(crate) fn mono_well(p: Palette, cx: &App) -> Div {
        div()
            .flex()
            .flex_col()
            .flex_shrink_0()
            .gap(px(4.))
            .px(px(12.))
            .py(px(8.))
            .rounded(px(CONTROL_RADIUS))
            .bg(rgb(p.nav))
            .border_1()
            .border_color(rgb(p.line))
            .font_family(cx.theme().mono_font_family.clone())
            .text_size(cx.theme().mono_font_size)
            .text_color(rgb(p.fg))
    }

    /// Small uppercase monospaced eyebrow for message roles and card labels.
    pub(crate) fn eyebrow(p: Palette, tone: Tone, label: impl Into<SharedString>, cx: &App) -> Div {
        div()
            .font_family(cx.theme().mono_font_family.clone())
            .text_xs()
            .font_weight(FontWeight::BOLD)
            .text_color(rgb(tone.color(p)))
            .child(label.into())
    }
}

#[cfg(target_os = "android")]
pub(crate) use gpui_impl::install_bold_faces;
#[cfg(any(target_os = "ios", target_os = "android"))]
#[allow(unused_imports)]
pub(crate) use gpui_impl::{
    apply_font_size, apply_theme, banner, banner_dismiss, card, cartridge, choice_mark,
    disabled_keycap, disclosure, error_banner_dismiss, eyebrow, flame, key_glyph, keyboard_glyph,
    marquee, mono_well, ox, primary_keycap, refresh_motion, section_rule, selectable_card,
    status_pill, stripe, tab_icon, tappable_card,
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disclosure_points_right_when_closed_and_down_when_open() {
        let closed = disclosure_pixels(false);
        let open = disclosure_pixels(true);
        assert!(closed.iter().chain(&open).all(|row| *row < 1 << 5));
        // Closed is widest on its middle row, open on its first inked row.
        assert!(
            closed
                .iter()
                .all(|row| row.count_ones() <= closed[2].count_ones())
        );
        assert_eq!(open[1], 0b11111);
        assert!(
            open[1..]
                .windows(2)
                .all(|pair| pair[1].count_ones() <= pair[0].count_ones())
        );
    }

    #[test]
    fn keyboard_glyph_fits_its_grid_and_hide_adds_the_chevron() {
        let show = keyboard_pixels(false);
        let hide = keyboard_pixels(true);
        assert!(show.iter().chain(&hide).all(|row| *row < 1 << 11));
        assert_eq!(show[..8], hide[..8]);
        assert!(show[8..].iter().all(|row| *row == 0));
        assert!(hide[8..].iter().all(|row| *row != 0));
    }

    #[test]
    fn house_palettes_pass_wcag_aa_contrast_on_every_text_role() {
        for light in [false, true] {
            let p = Palette::house(light);
            let mode = if light { "light" } else { "dark" };
            assert!(
                contrast(p.fg, p.bg) >= 10.0,
                "{mode} fg/bg contrast: {}",
                contrast(p.fg, p.bg)
            );
            assert!(
                contrast(p.fg, p.panel) >= 8.0,
                "{mode} fg/panel contrast: {}",
                contrast(p.fg, p.panel)
            );
            assert!(
                contrast(p.fg, p.raised) >= 7.0,
                "{mode} fg/raised contrast: {}",
                contrast(p.fg, p.raised)
            );
            assert!(
                contrast(p.muted, p.bg) >= 4.5,
                "{mode} muted/bg contrast: {}",
                contrast(p.muted, p.bg)
            );
            assert!(
                contrast(p.muted, p.panel) >= 4.5,
                "{mode} muted/panel contrast: {}",
                contrast(p.muted, p.panel)
            );
            assert!(
                contrast(p.on_accent, p.accent) >= 4.5,
                "{mode} on_accent/accent contrast: {}",
                contrast(p.on_accent, p.accent)
            );
            for (name, token) in [
                ("accent", p.accent),
                ("warning", p.warning),
                ("success", p.success),
                ("error", p.error),
            ] {
                assert!(
                    contrast(token, mix(p.panel, token, pill_tint(p))) >= 4.5,
                    "{mode} {name} on its own pill"
                );
                assert!(
                    contrast(token, p.bg) >= 4.5,
                    "{mode} {name}/bg contrast: {}",
                    contrast(token, p.bg)
                );
                assert!(
                    contrast(Palette::on_color(token), token) >= 4.5,
                    "{mode} on_{name}/{name} contrast: {}",
                    contrast(Palette::on_color(token), token)
                );
            }
        }
    }

    #[test]
    fn a_switch_shows_its_thumb_and_its_state() {
        for light in [false, true] {
            let p = Palette::house(light);
            let (off, thumb) = p.switch();
            assert!(contrast(thumb, off) >= 3.0, "thumb on the off track");
            assert!(contrast(thumb, p.accent) >= 3.0, "thumb on the on track");
            assert!(contrast(off, p.accent) >= 1.9, "on and off tracks");
            assert!(contrast(off, p.panel) >= 2.5, "off track on a card");
        }
    }

    #[test]
    fn palette_tokens_stay_in_sync_with_desktop_house_palette() {
        let dark = Palette::house(false);
        assert_eq!(dark.bg, 0x191a29);
        assert_eq!(dark.nav, 0x12131f);
        assert_eq!(dark.panel, 0x222538);
        assert_eq!(dark.raised, 0x2d3149);
        assert_eq!(dark.accent, 0xa6b9ff);
        assert_eq!(dark.accent_dim, 0x6b81c8);
        assert_eq!(dark.warning, 0xf3bc80);
        assert_eq!(dark.success, 0x92d9bc);
        assert_eq!(dark.error, 0xf3a598);

        let light = Palette::house(true);
        assert_eq!(light.bg, 0xf5f5fa);
        assert_eq!(light.nav, 0xffffff);
        assert_eq!(light.panel, 0xeceef8);
        assert_eq!(light.raised, 0xe3e6f4);
        assert_eq!(light.accent, 0x465d9c);
        assert_eq!(light.accent_dim, 0x2f4274);
    }

    #[test]
    fn touch_targets_meet_apple_hig_minimum() {
        const {
            assert!(TOUCH_TARGET >= 44.0);
            assert!(PRIMARY_HEIGHT >= TOUCH_TARGET);
        }
    }

    #[test]
    fn routes_map_to_their_matching_arcade_cartridges() {
        assert_eq!(
            cartridge_for_route(&Runtime::Codex.route(None)).pixels(),
            Cartridge::Codex.pixels()
        );
        assert_eq!(
            cartridge_for_route(&Runtime::Claude.route(None)).pixels(),
            Cartridge::Claude.pixels()
        );
        assert_eq!(
            cartridge_for_route(&Runtime::Antigravity.route(None)).pixels(),
            Cartridge::Antigravity.pixels()
        );
        assert_eq!(
            cartridge_for_route(&Runtime::Codex.route(Some("openrouter".into()))).pixels(),
            Cartridge::Api.pixels()
        );
        assert_eq!(
            cartridge_for_route(&Runtime::OpenCode.route(None)).pixels(),
            Cartridge::Api.pixels()
        );
    }

    #[test]
    fn tab_icons_and_pressed_surfaces_stay_legible() {
        for icon in [
            TabIcon::Home,
            TabIcon::Hosts,
            TabIcon::Settings,
            TabIcon::Tools,
        ] {
            let pixels = icon.pixels();
            assert!(pixels.iter().any(|&row| row != 0));
            assert!(pixels.iter().all(|&row| row <= 0b111_1111));
        }
        for light in [false, true] {
            let p = Palette::house(light);
            assert!(contrast(p.fg, pressed_card_bg(p)) >= 4.5);
            assert!(contrast(p.accent, pressed_tab_bg(p)) >= 4.5);
        }
    }
}
