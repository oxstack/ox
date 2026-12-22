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
//! - A terminal is the exception to both: a tap on its screen asks for the
//!   keyboard, and a pan that starts there reads back while the keyboard stays.
//! - While a GPUI form field holds the keyboard, a Done bar sits right above
//!   it. Conversation and terminal inputs keep the hide-keyboard button inline.
//!
//! Dismissing only blurs or resigns: the text stays where it was typed and
//! nothing is sent. Nothing here animates, so Reduce Motion has nothing to
//! turn off; the keyboard's own slide is the system's.

/// A pan must move content this far, in logical pixels, before it counts as
/// a scroll. Smaller movement is a tap that wobbled.
pub(crate) const SCROLL_SLOP: f32 = 4.0;

/// Whether one scroll event should put the keyboard away.
///
/// Only while the keyboard is on screen, and only for a vertical finger pan:
/// a pointer wheel on a tablet keyboard or a simulator is not a drag, and a
/// horizontal swipe (such as scrolling the terminal accessory key bar) keeps
/// the keyboard open. Only a started or moving pan counts, not its end, and
/// only once its vertical travel passes `SCROLL_SLOP`.
pub(crate) fn scroll_dismisses(
    keyboard_visible: bool,
    touch: bool,
    moving: bool,
    delta_x: f32,
    delta_y: f32,
) -> bool {
    keyboard_visible
        && touch
        && moving
        && delta_y.abs() >= SCROLL_SLOP
        && delta_y.abs() > delta_x.abs()
}

/// Whether a deferred blur callback should actually hide the system keyboard.
///
/// GPUI runs focus listeners in registration order, so moving focus from a
/// later-registered field to an earlier one fires `Focus` before `Blur`.
/// Hiding is skipped whenever another field now holds focus or a newer
/// `show_keyboard` request superseded this blur.
#[cfg_attr(not(any(target_os = "ios", target_os = "android")), allow(dead_code))]
pub(crate) fn should_hide_on_blur(same_generation: bool, field_focused: bool) -> bool {
    same_generation && !field_focused
}

/// Whether the separate Done bar shows: a GPUI text field has focus and the
/// keyboard is on screen, unless the conversation composer or active terminal
/// already shows an inline hide-keyboard button. A field can keep focus after
/// the system hid the keyboard (Android's Back, or an iOS scene change); then
/// there is nothing to hide.
pub(crate) fn done_bar(field_focused: bool, keyboard_visible: bool, inline_dismiss: bool) -> bool {
    field_focused && keyboard_visible && !inline_dismiss
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_vertical_moving_finger_pan_dismisses() {
        assert!(scroll_dismisses(true, true, true, 0.0, -12.0));
        assert!(scroll_dismisses(true, true, true, 1.0, SCROLL_SLOP));
        assert!(
            !scroll_dismisses(false, true, true, 0.0, 40.0),
            "no keyboard"
        );
        assert!(
            !scroll_dismisses(true, true, true, 0.0, 1.0),
            "a wobbling tap"
        );
        assert!(!scroll_dismisses(true, false, true, 0.0, 40.0), "a wheel");
        assert!(
            !scroll_dismisses(true, true, false, 0.0, 40.0),
            "the end of a pan"
        );
        assert!(
            !scroll_dismisses(true, true, true, -20.0, 6.0),
            "a horizontal swipe across the terminal key bar"
        );
        assert!(
            !scroll_dismisses(true, true, true, 10.0, 10.0),
            "a diagonal drag not predominantly vertical"
        );
    }

    #[test]
    fn blur_hides_only_when_no_field_took_focus_or_requested_the_keyboard() {
        assert!(should_hide_on_blur(true, false));
        assert!(
            !should_hide_on_blur(true, true),
            "focus moved directly to another text input"
        );
        assert!(
            !should_hide_on_blur(false, false),
            "a newer keyboard show superseded this blur"
        );
        assert!(!should_hide_on_blur(false, true));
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
