//! How a screen spends the room it has: a landscape phone, a split-screen
//! window, an open keyboard, or the width of a tablet.
//!
//! Everything here is in points and free of GPUI state, so host tests cover it.

/// The widest a column of text and controls gets, its side padding included.
/// Longer lines are hard to read and spread a row's label from its value.
pub(crate) const READABLE_WIDTH: f32 = 720.;
/// Below this height a sheet and the transcript behind it do not both fit. A
/// phone in landscape is around 330 to 410, one in portrait well over 550.
const SHORT_HEIGHT: f32 = 440.;
/// Below this height only the field being typed in and its action fit.
const SLIM_HEIGHT: f32 = 300.;
/// Two columns, or a field with its buttons beside it, need this much width.
const WIDE_WIDTH: f32 = 560.;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Room {
    /// Leave out what is behind the thing being answered.
    pub(crate) short: bool,
    /// The keyboard left so little that only the edited field stays.
    pub(crate) slim: bool,
    /// Wide enough to put a control beside its content.
    pub(crate) wide: bool,
    /// Extra space on each side that centers the readable column.
    pub(crate) gutter: f32,
    height: f32,
}

impl Room {
    /// `width` and `height` are what the system bars leave; `keyboard` is the
    /// part of that height the software keyboard covers.
    pub(crate) fn new(width: f32, height: f32, keyboard: f32) -> Self {
        let keyboard = keyboard.max(0.);
        let open = (height - keyboard).max(0.);
        let slim = keyboard > 0. && open < SLIM_HEIGHT;
        Self {
            short: slim || height < SHORT_HEIGHT,
            slim,
            wide: width >= WIDE_WIDTH,
            gutter: ((width - READABLE_WIDTH) / 2.).max(0.),
            height: open,
        }
    }

    /// An iPhone fills the screen, so it is short exactly in landscape. Its
    /// height cannot say so: the UIKit composer and its suggestions take their
    /// share out of the GPUI view as they grow.
    #[cfg_attr(not(target_os = "ios"), allow(dead_code))]
    pub(crate) fn iphone(width: f32, height: f32, keyboard: f32) -> Self {
        let room = Self::new(width, height, 0.);
        Self {
            short: room.wide,
            slim: room.wide && keyboard > 0.,
            ..room
        }
    }

    /// The fewest and most lines the Android message field takes.
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    pub(crate) fn composer_lines(self) -> (usize, usize) {
        if self.slim {
            (1, 1)
        } else if self.short {
            (1, 3)
        } else {
            (2, 5)
        }
    }

    /// The tallest the suggestions above the Android message field get: what
    /// the header and the field leave when space is tight.
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    pub(crate) fn suggestions_height(self) -> f32 {
        const FULL: f32 = 224.;
        const HEADER_AND_FIELD: f32 = 130.;
        if self.short {
            (self.height - HEADER_AND_FIELD).clamp(0., FULL)
        } else {
            FULL
        }
    }
}

/// How the screen in front replaced the one before it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Motion {
    /// Nothing has moved yet: the first screen is simply there.
    #[default]
    None,
    /// Deeper: the new screen comes in from the right.
    Push,
    /// Back: the earlier screen comes in from the left.
    Pop,
    /// Between tabs, which have no order.
    Fade,
}

impl Motion {
    /// `back` says the screen is the one Back led to; `tabs` that both ends
    /// are roots of the tab bar.
    #[cfg_attr(not(any(target_os = "ios", target_os = "android")), allow(dead_code))]
    pub(crate) fn between(back: bool, tabs: bool) -> Self {
        if tabs {
            Self::Fade
        } else if back {
            Self::Pop
        } else {
            Self::Push
        }
    }

    /// Where the new screen starts, in points from its place. Small, because
    /// the UIKit composer and the terminal do not move with it.
    #[cfg_attr(not(any(target_os = "ios", target_os = "android")), allow(dead_code))]
    pub(crate) fn offset(self) -> f32 {
        match self {
            Self::None | Self::Fade => 0.,
            Self::Push => 20.,
            Self::Pop => -20.,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_portrait_phone_keeps_the_ordinary_layout() {
        let closed = Room::new(390., 763., 0.);
        assert!(!closed.short && !closed.slim && !closed.wide);
        assert_eq!(closed.gutter, 0.);
        assert_eq!(closed.composer_lines(), (2, 5));
        assert_eq!(closed.suggestions_height(), 224.);
        // The keyboard on the smallest supported iPhone.
        let typing = Room::new(375., 647., 260.);
        assert!(!typing.short && !typing.slim);
    }

    #[test]
    fn landscape_is_short_and_its_keyboard_makes_it_slim() {
        let closed = Room::new(760., 345., 0.);
        assert!(closed.short && closed.wide && !closed.slim);
        assert_eq!(closed.gutter, 20.);
        let typing = Room::new(760., 345., 190.);
        assert!(typing.short && typing.slim);
        assert_eq!(typing.composer_lines(), (1, 1));
        // Suggestions never push the field off the screen.
        assert_eq!(typing.suggestions_height(), 25.);
        assert_eq!(Room::new(760., 300., 200.).suggestions_height(), 0.);
    }

    #[test]
    fn an_iphone_keeps_its_controls_while_the_composer_grows() {
        // Portrait, with the keyboard and four suggestions above the composer.
        let portrait = Room::iphone(375., 95., 260.);
        assert!(!portrait.short && !portrait.slim);
        let landscape = Room::iphone(734., 305., 0.);
        assert!(landscape.short && !landscape.slim);
        assert!(Room::iphone(734., 105., 200.).slim);
    }

    #[test]
    fn a_small_split_screen_window_is_not_slim_until_someone_types() {
        let closed = Room::new(400., 280., 0.);
        assert!(closed.short && !closed.slim && !closed.wide);
        assert!(Room::new(400., 380., 200.).slim);
    }

    #[test]
    fn a_tablet_centers_the_readable_column() {
        let tablet = Room::new(1180., 780., 0.);
        assert_eq!(tablet.gutter, 230.);
        assert!(!tablet.short && tablet.wide);
    }

    #[test]
    fn back_returns_from_the_other_side_and_tabs_only_fade() {
        assert_eq!(Motion::between(false, false), Motion::Push);
        assert_eq!(Motion::between(true, false), Motion::Pop);
        assert_eq!(Motion::between(true, true), Motion::Fade);
        assert!(Motion::Push.offset() > 0. && Motion::Pop.offset() < 0.);
        assert_eq!(Motion::Fade.offset(), 0.);
    }
}
