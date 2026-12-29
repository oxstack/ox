//! The kinds of alert this phone gets from the host, one control each.
use super::{Mobile, button};
use crate::{
    alert_settings::{Event, Preferences},
    arcade,
};
use gpui::{Context, ParentElement as _, Styled as _, Window, div};
use gpui_component::{Disableable as _, Selectable as _};

/// Wraps at large text sizes; each control is a full touch target and says
/// what it is set to.
pub(super) fn row(
    preferences: Preferences,
    events: &[Event],
    busy: bool,
    change: fn(&mut Mobile, (Event, bool), &mut Window, &mut Context<Mobile>),
    cx: &mut Context<Mobile>,
) -> gpui::Div {
    div()
        .flex()
        .flex_wrap()
        .gap_2()
        .children(events.iter().map(|&event| {
            let active = preferences.get(event);
            button(event.control_id(), preferences.control_label(event))
                .selected(active)
                .toggled(active)
                .disabled(busy)
                .on_click(cx.listener(move |app, _, window, cx| {
                    arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                    change(app, (event, !active), window, cx);
                }))
        }))
}
