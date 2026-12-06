//! Keyboard-accessible rows shared by the host directory and its detail pane.
use crate::appearance::{Palette, Step};
use crate::kit::{self, SPACE_M, SPACE_S, col, row};
use gpui::{prelude::*, *};
use gpui_component::{Icon, IconName, Sizable, button::Button};

pub(super) struct MachineRow {
    pub name: SharedString,
    pub detail: String,
    pub icon: IconName,
}

impl MachineRow {
    pub(super) fn button(
        self,
        p: Palette,
        id: impl Into<ElementId>,
        selected: bool,
        enabled: bool,
        click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Button {
        let Self { name, detail, icon } = self;
        let ink = if selected { p.accent } else { p.muted };
        let text = col()
            .min_w_0()
            .flex_1()
            .items_start()
            .child(
                div()
                    .max_w_full()
                    .truncate()
                    .text_size(p.text(Step::Body))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(p.fg))
                    .child(name.clone()),
            )
            .child(kit::small(p, detail).max_w_full().truncate());
        let height = f32::from(p.text(Step::Body) * 1.6 + p.text(Step::Meta) * 1.6) + 16.;
        kit::nav_row(id, name, height, enabled, click)
            .px(px(SPACE_M))
            .when(selected, |view| view.bg(rgb(p.raised)))
            .child(
                row()
                    .w_full()
                    .min_w_0()
                    .gap(px(SPACE_M))
                    .child(
                        row()
                            .size(px(32.))
                            .flex_shrink_0()
                            .justify_center()
                            .rounded(px(kit::CONTROL_RADIUS))
                            .bg(rgb(p.nav))
                            .text_color(rgb(ink))
                            .child(Icon::new(icon).small()),
                    )
                    .child(text)
                    .when(selected, |view| {
                        view.child(Icon::new(IconName::Check).small().text_color(rgb(ink)))
                    }),
            )
    }
}

pub(super) fn setting(
    p: Palette,
    id: &'static str,
    title: &'static str,
    action: &'static str,
    enabled: bool,
    click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Button {
    kit::nav_row(id, title, f32::from(p.text(Step::Ui)) + 24., enabled, click).child(
        row()
            .w_full()
            .min_w_0()
            .gap(px(SPACE_S))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_color(rgb(p.fg))
                    .child(title),
            )
            .child(kit::small(p, action))
            .child(kit::small(p, "›")),
    )
}
