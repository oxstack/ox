//! When the phone puts its keyboard away. One rule set, applied once at the
//! root of every GPUI screen (`Mobile::render`), so a new screen with a text
//! field gets it without wiring anything:
//!
//! - A tap outside the focused field moves focus to the screen itself, which
//!   blurs the field; its `InputEvent::Blur` hides the keyboard
//!   (`mobile::keyboard`). Buttons keep focus where it is (they prevent the
//!   default focus move), so a tap on one does what it says and the keyboard
//!   stays, as in UIKit.
//! - A finger pan that scrolls content hides it, like a UIKit scroll view
//!   with on-drag dismissal. On iOS the same pan also ends editing in the
//!   native message composer, whose integrated hide-keyboard control and the
//!   tap recogniser in `App.m` cover the rest.
//! - While a GPUI form field holds the keyboard, a Done bar sits right above
//!   it. Conversation composers keep their hide-keyboard button inside the
//!   composer itself instead of adding a second bar above the keyboard.
//!
//! Dismissing only blurs or resigns: the text stays where it was typed and
//! nothing is sent. Nothing here animates, so Reduce Motion has nothing to
//! turn off; the keyboard's own slide is the system's.

/// A pan must move content this far, in logical pixels, before it counts as
/// a scroll. Smaller movement is a tap that wobbled.
pub(crate) const SCROLL_SLOP: f32 = 4.0;

/// Whether one scroll event should put the keyboard away.
///
/// Only while the keyboard is on screen, and only for a finger pan: a pointer
/// wheel on a tablet keyboard or a simulator is not a drag. Only a started or
/// moving pan counts, not its end, and only once it has moved past
/// `SCROLL_SLOP`. The terminal keeps its keyboard while its output scrolls,
/// since typing there is the point of the screen.
pub(crate) fn scroll_dismisses(
    keyboard_visible: bool,
    touch: bool,
    moving: bool,
    delta_y: f32,
    terminal: bool,
) -> bool {
    keyboard_visible && touch && moving && delta_y.abs() >= SCROLL_SLOP && !terminal
}

/// Whether the separate Done bar shows: a GPUI text field has focus and the
/// keyboard is on screen, unless the conversation composer already shows an
/// inline hide-keyboard button. A field can keep focus after the system hid the
/// keyboard (Android's Back, or an iOS scene change); then there is nothing to
/// hide.
pub(crate) fn done_bar(
    field_focused: bool,
    keyboard_visible: bool,
    composer_inline_dismiss: bool,
) -> bool {
    field_focused && keyboard_visible && !composer_inline_dismiss
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_moving_finger_pan_outside_the_terminal_dismisses() {
        assert!(scroll_dismisses(true, true, true, -12.0, false));
        assert!(scroll_dismisses(true, true, true, SCROLL_SLOP, false));
        assert!(
            !scroll_dismisses(false, true, true, 40.0, false),
            "no keyboard"
        );
        assert!(
            !scroll_dismisses(true, true, true, 1.0, false),
            "a wobbling tap"
        );
        assert!(!scroll_dismisses(true, false, true, 40.0, false), "a wheel");
        assert!(
            !scroll_dismisses(true, true, false, 40.0, false),
            "the end of a pan"
        );
        assert!(
            !scroll_dismisses(true, true, true, 40.0, true),
            "the terminal"
        );
    }

    #[test]
    fn the_done_bar_needs_a_focused_field_and_a_keyboard() {
        assert!(done_bar(true, true, false));
        assert!(
            !done_bar(true, true, true),
            "the conversation composer integrates keyboard dismissal inline"
        );
        assert!(
            !done_bar(true, false, false),
            "focus left after the system hid it"
        );
        assert!(
            !done_bar(false, true, false),
            "the native composer integrates keyboard dismissal inline"
        );
        assert!(!done_bar(false, false, false));
    }
}
