use crate::preferences::behavior::{Active, Behavior, ThemeSource};
use gpui::{App, Global, Pixels, px, rgb};
use gpui_component::{Theme, ThemeMode, input::CursorBlink};
use serde::{Deserialize, Serialize};
use std::{
    env,
    io::{self, Read},
    path::Path,
    time::Duration,
};
use toml_edit::DocumentMut;

/// The six named OX Arcade accent colours for threads, project groups and user sections.
/// Every colour resolves against the active theme and passes the contrast guard against `nav`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AccentColor {
    Cobalt,
    Amber,
    Emerald,
    Coral,
    Violet,
    Cyan,
}

impl AccentColor {
    pub const ALL: [Self; 6] = [
        Self::Cobalt,
        Self::Amber,
        Self::Emerald,
        Self::Coral,
        Self::Violet,
        Self::Cyan,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Cobalt => "Cobalt",
            Self::Amber => "Amber",
            Self::Emerald => "Emerald",
            Self::Coral => "Coral",
            Self::Violet => "Violet",
            Self::Cyan => "Cyan",
        }
    }

    pub const fn next(current: Option<Self>) -> Option<Self> {
        match current {
            None => Some(Self::Cobalt),
            Some(Self::Cobalt) => Some(Self::Amber),
            Some(Self::Amber) => Some(Self::Emerald),
            Some(Self::Emerald) => Some(Self::Coral),
            Some(Self::Coral) => Some(Self::Violet),
            Some(Self::Violet) => Some(Self::Cyan),
            Some(Self::Cyan) => None,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Palette {
    pub bg: u32,
    pub nav: u32,
    pub panel: u32,
    pub raised: u32,
    pub line: u32,
    pub line_strong: u32,
    pub fg: u32,
    pub muted: u32,
    pub accent: u32,
    pub accent_dim: u32,
    pub hover: u32,
    pub on_accent: u32,
    pub warning: u32,
    pub success: u32,
    pub error: u32,
    pub light: bool,
    pub motion: bool,
    /// The user's text-size preference (14 to 20, house base 16). Type steps scale with it.
    pub text_base: u32,
}

impl Global for Palette {}

/// Pixel-grid mono for labels, status chips, counters and key hints. Departure Mono is the
/// planned face (polish plan 2.2) but is not bundled until its licence is confirmed.
// TODO(docs/design/polish-plan.md §2.2): bundle Departure Mono once its SIL OFL licence is verified.
pub const LABEL_FONT: &str = "monospace";

/// The six type steps of the desktop scale (polish plan 2.2), in px at the house base of 16.
/// Every step is a multiple of 2 so the scale stays on the 2 px grid.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// Section labels, status chips, key hints. Pixel mono, caps.
    Label,
    /// Secondary row text, timestamps, banners.
    Meta,
    /// Buttons, list titles, menus.
    Ui,
    /// Transcript and forms.
    Body,
    /// Thread title, sheet title.
    Title,
    /// Page headings.
    Display,
}

impl Step {
    #[cfg(test)]
    pub const ALL: [Step; 6] = [
        Step::Label,
        Step::Meta,
        Step::Ui,
        Step::Body,
        Step::Title,
        Step::Display,
    ];

    /// Size in px at the house base of 16.
    pub const fn base_px(self) -> u32 {
        match self {
            Step::Label => 12,
            Step::Meta => 12,
            Step::Ui => 14,
            Step::Body => 16,
            Step::Title => 20,
            Step::Display => 28,
        }
    }

    /// Size in px for a user text-size base, so the preference still scales the UI.
    pub fn px(self, base: u32) -> Pixels {
        px(self.base_px() as f32 * base as f32 / 16.)
    }
}

impl Default for Palette {
    fn default() -> Self {
        Self::house(false)
    }
}

impl Palette {
    /// The OX Arcade house palette. It is the default, and the fallback for any Omarchy
    /// token that is missing or fails the contrast guard.
    pub fn house(light: bool) -> Self {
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
                hover: 0xe3e6f4,
                on_accent: 0xffffff,
                warning: 0x935119,
                success: 0x216747,
                error: 0xa82f35,
                light: true,
                motion: true,
                text_base: 16,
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
                hover: 0x2d3149,
                on_accent: 0x12131f,
                warning: 0xf3bc80,
                success: 0x92d9bc,
                error: 0xf3a598,
                light: false,
                motion: true,
                text_base: 16,
            }
        }
    }
}

fn lightness(color: u32) -> f32 {
    let linear = |shift| {
        let v = ((color >> shift) & 255u32) as f32 / 255.;
        if v <= 0.04045 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * linear(16) + 0.7152 * linear(8) + 0.0722 * linear(0)
}

/// WCAG contrast ratio between two colours.
pub(crate) fn contrast(a: u32, b: u32) -> f32 {
    let (x, y) = (lightness(a), lightness(b));
    (x.max(y) + 0.05) / (x.min(y) + 0.05)
}

/// Moves `color` toward `fg` until it reaches 4.5:1 against `bg`. None if it never does.
fn nudge_to_contrast(color: u32, bg: u32, fg: u32) -> Option<u32> {
    let mut current = color;
    for _ in 0..12 {
        if contrast(current, bg) >= 4.5 {
            return Some(current);
        }
        current = mix(current, fg, 10);
    }
    None
}

/// Keeps hairlines within 30% of the way from `bg` to `fg`, so a theme's muted text
/// colour cannot become a loud border.
fn clamp_line(line: u32, bg: u32, fg: u32) -> u32 {
    let span = lightness(fg) - lightness(bg);
    if span.abs() < f32::EPSILON {
        return line;
    }
    let t = (lightness(line) - lightness(bg)) / span;
    if t.abs() > 0.3 { mix(bg, fg, 30) } else { line }
}

pub fn mix(a: u32, b: u32, percent: u32) -> u32 {
    let ch = |s: u32| -> u32 {
        (((a >> s) & 255u32) * (100 - percent) + ((b >> s) & 255u32) * percent + 50) / 100
    };
    ch(16) << 16 | ch(8) << 8 | ch(0)
}

fn parse_color(value: &str) -> Option<u32> {
    let hex = value.strip_prefix('#')?;
    if !hex.bytes().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    match hex.len() {
        6 => u32::from_str_radix(hex, 16).ok(),
        3 => {
            let n = u32::from_str_radix(hex, 16).ok()?;
            Some((n >> 8) * 0x110000 + ((n >> 4) & 15) * 0x1100 + (n & 15) * 0x11)
        }
        _ => None,
    }
}

impl Palette {
    pub fn get(cx: &App) -> Self {
        let mut palette = *cx.global::<Self>();
        // The system's Reduce Motion counts too; `apply` says when it does not.
        palette.motion &= !cx.reduce_motion();
        palette
    }

    /// Resolves a named arcade accent colour against this palette, ensuring at least 4.5:1
    /// contrast against `nav` in both dark, light and Omarchy themes.
    pub fn thread_accent(self, color: AccentColor) -> u32 {
        let base = match color {
            AccentColor::Cobalt => self.accent,
            AccentColor::Amber => self.warning,
            AccentColor::Emerald => self.success,
            AccentColor::Coral => self.error,
            AccentColor::Violet => {
                let raw = if self.light { 0x6b3fa0 } else { 0xd4a5ff };
                mix(raw, self.accent, 25)
            }
            AccentColor::Cyan => {
                let raw = if self.light { 0x156585 } else { 0x7ee8fa };
                mix(raw, self.success, 25)
            }
        };
        nudge_to_contrast(base, self.nav, self.fg).unwrap_or(self.fg)
    }

    /// Pixel size of a type step at the user's text-size preference.
    pub fn text(self, step: Step) -> Pixels {
        step.px(self.text_base)
    }

    /// The third text tier (bright `fg`, `muted`, quiet): section labels, ages and hints.
    pub fn quiet(self) -> u32 {
        mix(self.muted, self.nav, 38)
    }

    /// Column titles in a reply's table, readable on the raised header row in any theme.
    fn table_head_ink(self) -> u32 {
        nudge_to_contrast(self.muted, self.raised, self.fg).unwrap_or(self.fg)
    }

    /// A calm raised surface for quiet controls on the sidebar or a panel.
    pub fn surface(self) -> u32 {
        mix(self.nav, self.fg, 7)
    }

    fn parse(text: &str) -> Option<Self> {
        let doc = text.parse::<DocumentMut>().ok()?;
        let color = |key| parse_color(doc.get(key)?.as_str()?);
        let bg = color("background")?;
        let fg = color("foreground")?;
        let accent = color("accent").or_else(|| color("color4")).unwrap_or(fg);
        let light = match doc.get("mode").and_then(|m| m.as_str()) {
            Some("light") => true,
            Some("dark") => false,
            _ => lightness(bg) > 0.45,
        };
        // Missing semantic colours fall back to the house value, never to text colour.
        let house = Self::house(light);
        let nav = color("dark_background").unwrap_or(mix(bg, 0, 7));
        let panel = color("lighter_background").unwrap_or(mix(bg, fg, 8));
        let line = clamp_line(
            color("muted")
                .or_else(|| color("color8"))
                .unwrap_or(mix(bg, fg, 22)),
            bg,
            fg,
        );
        let muted = nudge_to_contrast(mix(bg, fg, 78), bg, fg).unwrap_or(house.muted);
        let hover = color("selection").unwrap_or(mix(bg, accent, 20));
        let on_accent = [0x101115, 0xffffff]
            .into_iter()
            .max_by(|a, b| contrast(*a, accent).total_cmp(&contrast(*b, accent)))
            .filter(|c| contrast(*c, accent) >= 4.5)
            .unwrap_or(house.on_accent);
        Some(Self {
            bg,
            nav,
            panel,
            raised: mix(panel, fg, 8),
            line,
            line_strong: mix(line, fg, 20),
            fg,
            muted,
            accent,
            accent_dim: mix(bg, accent, 60),
            hover,
            on_accent,
            warning: color("yellow")
                .or_else(|| color("color3"))
                .unwrap_or(house.warning),
            success: color("green")
                .or_else(|| color("color2"))
                .unwrap_or(house.success),
            error: color("red")
                .or_else(|| color("color1"))
                .unwrap_or(house.error),
            light,
            motion: true,
            text_base: 16,
        })
    }

    fn read(system_light: bool, prefs: Behavior, custom: Option<Self>) -> Self {
        let light = match prefs.theme {
            ThemeSource::Light => true,
            ThemeSource::Dark => false,
            ThemeSource::System => system_light,
        };
        let mut palette = Self::house(light);
        #[cfg(target_os = "linux")]
        if let Some(files) = crate::platform::theme::ThemeFiles::discover() {
            for path in files
                .colors
                .into_iter()
                .filter(|_| prefs.theme == ThemeSource::System)
            {
                if std::fs::metadata(&path).is_ok_and(|m| m.is_file() && m.len() <= 65536)
                    && let Some(parsed) = std::fs::read_to_string(path)
                        .ok()
                        .and_then(|s| Self::parse(&s))
                {
                    palette = parsed;
                    break;
                }
            }
            palette.motion = !files.reduced_motion.is_file();
        }
        if let Some(mut custom) = custom.filter(|_| prefs.theme == ThemeSource::System) {
            custom.motion = palette.motion;
            palette = custom;
        }
        if let Some(reduce) = reduced_motion_override() {
            palette.motion = !reduce;
        }
        palette.motion &= !prefs.reduce_motion;
        palette.text_base = u32::from(prefs.font_size);
        palette
    }

    fn apply(self, cx: &mut App) {
        gpui_base::set_reduce_motion_preference(
            motion_preference(self.motion, reduced_motion_override()),
            cx,
        );
        let motion = self.motion && !cx.reduce_motion();
        cx.set_global(AppliedMotion(motion));
        Theme::change(
            if self.light {
                ThemeMode::Light
            } else {
                ThemeMode::Dark
            },
            None,
            cx,
        );
        let font_size = cx.global::<Active>().font_size;
        let on_error = [0x101115, 0xffffff]
            .into_iter()
            .max_by(|a, b| contrast(*a, self.error).total_cmp(&contrast(*b, self.error)))
            .unwrap_or(self.on_accent);
        Theme::update(cx, |theme| {
            // Stop blinking after 10 s of inactivity (or immediately under reduced motion)
            // so idle and unfocused windows do not submit 2 Hz full-window GPU frames.
            theme.cursor_blink = if motion {
                CursorBlink::blinking(Duration::from_millis(500))
                    .with_idle_timeout(Duration::from_secs(10))
            } else {
                CursorBlink::steady()
            };
            theme.font_size = px(font_size as f32);
            theme.mono_font_size = px(font_size.saturating_sub(3) as f32);
            theme.radius = px(crate::kit::CONTROL_RADIUS);
            theme.radius_lg = px(crate::kit::OVERLAY_RADIUS);
            theme.window_radius = px(10.);
            let c = &mut theme.colors;
            c.background = rgb(self.bg).into();
            c.foreground = rgb(self.fg).into();
            c.border = rgb(self.line).into();
            c.window_border = rgb(self.line_strong).into();
            c.title_bar = rgb(self.nav).into();
            c.title_bar_border = rgb(self.line).into();
            c.sidebar = rgb(self.nav).into();
            c.sidebar_foreground = rgb(self.fg).into();
            c.sidebar_border = rgb(self.line).into();
            c.sidebar_accent = rgb(self.hover).into();
            c.sidebar_accent_foreground = rgb(self.fg).into();
            c.list = rgb(self.nav).into();
            c.list_hover = rgb(self.hover).into();
            c.input = c.border;
            c.muted = rgb(self.panel).into();
            c.muted_foreground = rgb(self.muted).into();
            c.primary = rgb(self.accent).into();
            c.primary_foreground = rgb(self.on_accent).into();
            c.link = c.primary;
            c.caret = c.primary;
            c.ring = c.primary;
            c.accent = rgb(self.hover).into();
            c.accent_foreground = c.foreground;
            c.selection = rgb(mix(self.bg, self.accent, 45)).into();
            c.popover = c.muted;
            c.popover_foreground = c.foreground;
            c.secondary = c.muted;
            c.secondary_foreground = c.foreground;
            c.secondary_hover = rgb(self.hover).into();
            // Also the fill of an open or selected ghost button.
            c.secondary_active = rgb(self.raised).into();
            c.table_head = rgb(self.raised).into();
            c.table_head_foreground = rgb(self.table_head_ink()).into();
            c.table_foot = c.table_head;
            c.table_foot_foreground = c.table_head_foreground;
            c.table_hover = rgb(self.hover).into();
            c.table_row_border = c.border;
            c.scrollbar_thumb = c.border;
            c.danger = rgb(self.error).into();
            c.danger_foreground = rgb(on_error).into();
            c.danger_hover = rgb(mix(self.error, self.fg, 12)).into();
            c.danger_active = rgb(mix(self.error, self.bg, 16)).into();
            c.button_primary = c.primary;
            c.button_primary_foreground = c.primary_foreground;
            c.button_primary_hover = rgb(mix(self.accent, self.on_accent, 12)).into();
            c.button_primary_active = rgb(mix(self.accent, self.on_accent, 20)).into();
            c.button_secondary = rgb(self.raised).into();
            c.button_secondary_foreground = c.secondary_foreground;
            // A secondary button rests on the raised fill, which `hover` often equals.
            c.button_secondary_hover = rgb(mix(self.raised, self.fg, 8)).into();
            c.button_secondary_active = c.selection;
        });
        cx.set_global(self);
    }
}

/// The motion the component theme was last built for.
struct AppliedMotion(bool);
impl Global for AppliedMotion {}

/// `OXA_REDUCED_MOTION`: `Some(true)` keeps everything still, `Some(false)` lets
/// sprites move whatever the system asks for.
fn reduced_motion_override() -> Option<bool> {
    match env::var("OXA_REDUCED_MOTION")
        .ok()?
        .to_ascii_lowercase()
        .as_str()
    {
        "on" | "yes" | "true" | "1" => Some(true),
        "off" | "no" | "false" | "0" => Some(false),
        _ => None,
    }
}

/// What the components follow: OX's own choice when it reduces motion, the
/// environment when it asks for motion, else the system.
fn motion_preference(motion: bool, forced: Option<bool>) -> gpui_base::ReduceMotionPreference {
    use gpui_base::ReduceMotionPreference as Preference;
    if !motion {
        Preference::Reduce
    } else if forced == Some(false) {
        Preference::Allow
    } else {
        Preference::System
    }
}

/// Read the system's Reduce Motion again. macOS reports a change only when asked,
/// so this runs when a window comes to the front.
pub fn follow_system_motion(cx: &mut App) {
    gpui_base::apply_system_reduce_motion(cx);
    let palette = *cx.global::<Palette>();
    if cx.global::<AppliedMotion>().0 != Palette::get(cx).motion {
        palette.apply(cx);
    }
}

fn system_light(cx: &App) -> bool {
    matches!(
        cx.window_appearance(),
        gpui::WindowAppearance::Light | gpui::WindowAppearance::VibrantLight
    )
}

/// Sizes saved before the scale was fixed to 14, 16, 18 and 20 load as 18.
fn migrate(mut behavior: Behavior) -> Behavior {
    if behavior.font_size == 19 {
        behavior.font_size = 18;
    }
    behavior
}

/// The saved preference as the UI uses it. A legacy value is rewritten once, against the
/// revision read from disk, so the migrated value is what the file holds. Later saves
/// compare with the migrated value and no longer report "changed on another device".
fn settled(snapshot: ox_desk_core::desktop_behavior::Snapshot) -> Behavior {
    let migrated = migrate(snapshot.behavior);
    if migrated != snapshot.behavior {
        // A concurrent change wins the race; the watcher then loads that value.
        let _ = ox_desk_core::desktop_behavior::write(&snapshot.revision, migrated);
    }
    migrated
}

#[derive(Default)]
struct CustomTheme(Option<Palette>);
impl Global for CustomTheme {}

fn read_custom_theme(path: &Path) -> io::Result<Option<Palette>> {
    let invalid = || io::Error::new(io::ErrorKind::InvalidData, "Invalid ox theme");
    let metadata = match path.metadata() {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    const MAX_BYTES: u64 = 64 * 1024;
    if !metadata.is_file() || metadata.len() > MAX_BYTES {
        return Err(invalid());
    }
    let mut text = String::new();
    std::fs::File::open(path)?
        .take(MAX_BYTES + 1)
        .read_to_string(&mut text)?;
    if text.len() as u64 > MAX_BYTES {
        return Err(invalid());
    }
    Palette::parse(&text)
        .filter(|palette| contrast(palette.bg, palette.fg) >= 4.5)
        .map(Some)
        .ok_or_else(invalid)
}

fn current_palette(cx: &App) -> Palette {
    Palette::read(
        system_light(cx),
        cx.global::<Active>().0,
        cx.global::<CustomTheme>().0,
    )
}

pub fn observe_window(window: &mut gpui::Window) {
    window
        .observe_window_appearance(|_, cx| {
            let palette = current_palette(cx);
            if *cx.global::<Palette>() != palette {
                palette.apply(cx);
            }
        })
        .detach();
}

fn sync_native_appearance(cx: &App) {
    let target = match cx.global::<Active>().theme {
        ThemeSource::System => None,
        ThemeSource::Light => Some(gpui::WindowAppearance::Light),
        ThemeSource::Dark => Some(gpui::WindowAppearance::Dark),
    };
    cx.set_window_appearance(target);
}

pub fn refresh(cx: &mut App) {
    sync_native_appearance(cx);
    current_palette(cx).apply(cx);
    cx.refresh_windows();
}

pub fn init(cx: &mut App) {
    cx.set_global(Active(
        ox_desk_core::desktop_behavior::read()
            .map(settled)
            .unwrap_or_default(),
    ));
    let custom = ox_desk_core::desktop_behavior::directory()
        .and_then(|dir| read_custom_theme(&dir.join("theme.toml")).ok().flatten());
    cx.set_global(CustomTheme(custom));
    watch_appearance(cx);
    refresh(cx);
    #[cfg(target_os = "linux")]
    if let Some(paths) = crate::platform::theme::ThemeFiles::discover() {
        use gpui::AppContext;

        let (wake, updates) = flume::bounded(1);
        cx.spawn(async move |cx| {
            loop {
                let paths = paths.clone();
                let signal = wake.clone();
                let watcher = cx
                    .background_spawn(async move {
                        paths.watch(move || {
                            let _ = signal.try_send(());
                        })
                    })
                    .await;
                let settings = cx.update(|cx| {
                    (
                        system_light(cx),
                        cx.global::<Active>().0,
                        cx.global::<CustomTheme>().0,
                    )
                });
                let (light, prefs, custom) = settings;
                let palette = cx
                    .background_spawn(async move { Palette::read(light, prefs, custom) })
                    .await;
                cx.update(|cx| {
                    if (
                        system_light(cx),
                        cx.global::<Active>().0,
                        cx.global::<CustomTheme>().0,
                    ) == settings
                        && *cx.global::<Palette>() != palette
                    {
                        palette.apply(cx);
                        cx.refresh_windows();
                    }
                });
                let Ok(_watcher) = watcher else {
                    break;
                };
                if updates.recv_async().await.is_err() {
                    break;
                }
            }
        })
        .detach();
    }
}

// Watch the directory so editors and the companion service can replace files atomically.
fn watch_appearance(cx: &mut App) {
    use gpui::AppContext as _;
    use notify::Watcher as _;
    let Ok(path) = ox_desk_core::desktop_behavior::path() else {
        return;
    };
    let Some(dir) = path.parent().map(Path::to_path_buf) else {
        return;
    };
    let theme = dir.join("theme.toml");
    let watch_theme = theme.clone();
    let (tx, rx) = flume::bounded(1);
    cx.spawn(async move |cx| {
        let watcher = cx
            .background_spawn(async move {
                std::fs::create_dir_all(&dir).ok()?;
                let mut watcher =
                    notify::recommended_watcher(move |e: notify::Result<notify::Event>| {
                        if e.is_ok_and(|ev| {
                            ev.need_rescan()
                                || (matches!(
                                    ev.kind,
                                    notify::EventKind::Create(_)
                                        | notify::EventKind::Modify(_)
                                        | notify::EventKind::Remove(_)
                                ) && (ev.paths.contains(&path)
                                    || ev.paths.contains(&watch_theme)))
                        }) {
                            let _ = tx.try_send(());
                        }
                    })
                    .ok()?;
                watcher
                    .watch(&dir, notify::RecursiveMode::NonRecursive)
                    .ok()?;
                Some(watcher)
            })
            .await;
        let Some(_watcher) = watcher else {
            return;
        };
        loop {
            let path = theme.clone();
            let (behavior, custom) = cx
                .background_spawn(async move {
                    (
                        ox_desk_core::desktop_behavior::read(),
                        read_custom_theme(&path),
                    )
                })
                .await;
            cx.update(|cx| {
                let previous = cx.global::<Active>().0;
                let next = behavior.map(settled).unwrap_or(previous);
                let previous_theme = cx.global::<CustomTheme>().0;
                let next_theme = custom.unwrap_or(previous_theme);
                if previous != next {
                    cx.set_global(Active(next));
                }
                if previous_theme != next_theme {
                    cx.set_global(CustomTheme(next_theme));
                }
                if previous != next || previous_theme != next_theme {
                    refresh(cx);
                    if previous.live_weather != next.live_weather
                        || previous.weather_coordinates != next.weather_coordinates
                    {
                        crate::sky::reload(cx);
                    }
                }
            });
            if rx.recv_async().await.is_err() {
                break;
            }
        }
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_system_decides_motion_unless_ox_or_the_environment_does() {
        use gpui_base::ReduceMotionPreference as Preference;
        assert_eq!(motion_preference(true, None), Preference::System);
        assert_eq!(motion_preference(true, Some(false)), Preference::Allow);
        // The setting on this computer reduces motion whatever else says.
        assert_eq!(motion_preference(false, Some(false)), Preference::Reduce);
        assert_eq!(motion_preference(false, None), Preference::Reduce);
    }

    #[test]
    fn custom_theme_accepts_atomic_replacements_and_rejects_bad_palettes() {
        let dir = tempfile::tempdir().unwrap();
        let theme = dir.path().join("theme.toml");
        let replacement = dir.path().join("next.toml");
        assert_eq!(read_custom_theme(&theme).unwrap(), None);

        std::fs::write(
            &replacement,
            "background = '#18202e'\nforeground = '#eaf1ff'\naccent = '#92bcf5'\n",
        )
        .unwrap();
        std::fs::rename(&replacement, &theme).unwrap();
        let palette = read_custom_theme(&theme).unwrap().unwrap();
        assert_eq!(palette.accent, 0x92bcf5);
        assert_eq!(
            Palette::read(false, Behavior::default(), Some(palette)).bg,
            palette.bg
        );
        let prefs = Behavior {
            theme: ThemeSource::Dark,
            ..Behavior::default()
        };
        assert_eq!(
            Palette::read(false, prefs, Some(palette)).bg,
            Palette::house(false).bg
        );

        for invalid in ["background = [", "background = '#111'\nforeground = '#222'"] {
            std::fs::write(&theme, invalid).unwrap();
            assert_eq!(
                read_custom_theme(&theme).unwrap_err().kind(),
                io::ErrorKind::InvalidData
            );
        }
        std::fs::remove_file(&theme).unwrap();
        assert_eq!(read_custom_theme(&theme).unwrap(), None);
    }

    #[test]
    fn legacy_font_size_is_saved_once_so_the_next_save_is_not_a_conflict() {
        let dir = tempfile::tempdir().unwrap();
        // SAFETY: this is the only test in this crate that reads the state directory.
        unsafe { std::env::set_var("XDG_STATE_HOME", dir.path()) };
        let path = ox_desk_core::desktop_behavior::path().unwrap();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, r#"{"font_size":19}"#).unwrap();

        let active = settled(ox_desk_core::desktop_behavior::read().unwrap());
        assert_eq!(active.font_size, 18);
        // The file now holds the migrated size, so the page's next save (which compares
        // with the value it shows) is applied rather than reported as a conflict.
        let saved = ox_desk_core::desktop_behavior::read().unwrap();
        assert_eq!(saved.behavior.font_size, 18);
        let outcome = ox_desk_core::desktop_behavior::write(
            &ox_desk_core::desktop_behavior::revision(active),
            Behavior {
                font_size: 20,
                ..active
            },
        )
        .unwrap();
        assert!(matches!(
            outcome,
            ox_desk_core::desktop_behavior::Outcome::Applied
        ));
    }
    #[test]
    fn maps_both_generations_and_derives_readable_colors() {
        let modern = Palette::parse(
            "background='#191925'\nforeground='#bbc'\naccent='#79f'\ndark_background='#14141c'",
        )
        .unwrap();
        assert_eq!(
            (modern.nav, modern.accent, modern.fg),
            (0x14141c, 0x7799ff, 0xbbbbcc)
        );
        let legacy =
            Palette::parse("background='#fff'\nforeground='#111'\ncolor4='#202060'").unwrap();
        assert!(legacy.light);
        assert_eq!((legacy.accent, legacy.on_accent), (0x202060, 0xffffff));
        assert!(Palette::parse("background='incorrect'\nforeground='#000'").is_none());
    }

    #[test]
    fn table_headers_and_the_send_arrow_are_readable_in_every_theme() {
        let custom = Palette::parse(
            "background='#101010'\nforeground='#f0f0f0'\nmuted='#707070'\naccent='#4060d0'",
        )
        .unwrap();
        for p in [Palette::house(false), Palette::house(true), custom] {
            assert!(contrast(p.table_head_ink(), p.raised) >= 4.5, "{p:?}");
            assert!(contrast(p.on_accent, p.accent) >= 4.5, "{p:?}");
        }
    }

    #[test]
    fn missing_semantic_colours_fall_back_to_house_not_text() {
        let dark = Palette::parse("background='#191a29'\nforeground='#f0eff8'").unwrap();
        let house = Palette::house(false);
        assert_eq!(
            (dark.error, dark.warning, dark.success),
            (house.error, house.warning, house.success)
        );
        assert_ne!(dark.error, dark.fg);
    }

    #[test]
    fn hairlines_and_muted_text_stay_within_guard() {
        // A loud, mid-grey muted colour must not become the border.
        let loud = Palette::parse(
            "background='#101010'\nforeground='#f0f0f0'\nmuted='#909090'\ncolor2='#00aa00'",
        )
        .unwrap();
        let t =
            (lightness(loud.line) - lightness(loud.bg)) / (lightness(loud.fg) - lightness(loud.bg));
        assert!(t <= 0.31, "line sits {t} of the way to fg");
        assert!(contrast(loud.muted, loud.bg) >= 4.5);
        assert_eq!(loud.success, 0x00aa00);
    }
}

#[cfg(test)]
mod type_scale_test {
    use super::Step;

    #[test]
    fn type_scale_is_monotonic_and_on_the_two_pixel_grid() {
        let sizes: Vec<u32> = Step::ALL.iter().map(|s| s.base_px()).collect();
        assert_eq!(sizes.len(), 6);
        assert!(
            sizes.windows(2).all(|w| w[0] <= w[1]),
            "not monotonic: {sizes:?}"
        );
        assert!(
            sizes.iter().all(|s| s % 2 == 0),
            "off the 2 px grid: {sizes:?}"
        );
    }
}
