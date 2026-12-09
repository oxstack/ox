//! The edges a full-screen view keeps clear of.
//!
//! iOS confines the GPUI view to the safe area and keyboard layout guide, so
//! views there have no insets of their own. An Android app that targets API 35
//! or newer is laid out edge to edge: content would run under the status bar,
//! the navigation bar and the software keyboard, so every screen root pads by
//! these edges (`Mobile::render`, and the paired terminal probe that shows the
//! terminal screen without the app around it).

/// The bottom edge in points: the system bars, or the software keyboard where
/// it reaches higher. Android reports the keyboard in physical pixels,
/// including the navigation bar it covers.
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub(crate) fn bottom(system_bars: f32, keyboard_px: i32, scale: f32) -> f32 {
    if scale > 0. && keyboard_px > 0 {
        system_bars.max(keyboard_px as f32 / scale)
    } else {
        system_bars
    }
}

/// The window's system bar insets, with the bottom raised to the keyboard.
#[cfg(target_os = "android")]
pub(crate) fn android(window: &gpui::Window, keyboard_px: i32) -> gpui::Edges<gpui::Pixels> {
    let insets = window.insets().effective();
    gpui::Edges {
        bottom: gpui::px(bottom(
            f32::from(insets.bottom),
            keyboard_px,
            window.scale_factor(),
        )),
        ..insets
    }
}

#[cfg(test)]
mod tests {
    use super::bottom;

    #[test]
    fn the_bottom_edge_follows_the_taller_of_navigation_bar_and_keyboard() {
        // No keyboard: the navigation bar.
        assert_eq!(bottom(24., 0, 2.75), 24.);
        // A 300pt keyboard on a 2.75x screen, navigation bar included.
        assert_eq!(bottom(24., 825, 2.75), 300.);
        // While the keyboard slides in it can be lower than the bar.
        assert_eq!(bottom(48., 66, 2.75), 48.);
        // A window without a scale yet keeps the system bars.
        assert_eq!(bottom(24., 825, 0.), 24.);
    }
}
