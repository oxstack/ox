//! Layout shared by desktop administration forms and launch sheets.

use crate::{
    appearance::{Palette, Step},
    kit::{SPACE_M, SPACE_S, col, row},
};
use gpui::{prelude::*, *};

pub(crate) fn measure() -> Div {
    col().w_full().min_w_0().max_w(px(720.)).mx_auto()
}

pub(crate) fn heading(p: Palette, title: impl Into<SharedString>) -> Div {
    div()
        .text_size(p.text(Step::Title))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(rgb(p.fg))
        .child(title.into())
}

pub(crate) fn section(p: Palette, title: impl Into<SharedString>) -> Div {
    col()
        .gap(px(SPACE_S))
        .pt(px(SPACE_M))
        .border_t_1()
        .border_color(rgb(p.line))
        .child(heading(p, title))
}

pub(crate) fn field(p: Palette, label: &'static str, control: impl IntoElement) -> Div {
    row()
        .items_start()
        .flex_wrap()
        .gap(px(SPACE_S))
        .child(
            div()
                .w(px(154.))
                .max_w_full()
                .flex_shrink_0()
                .pt(px(4.))
                .text_size(p.text(Step::Ui))
                .text_color(rgb(p.muted))
                .child(label),
        )
        .child(
            col()
                .flex_basis(px(210.))
                .min_w_0()
                .max_w_full()
                .flex_grow_1()
                .child(control),
        )
}

pub(super) fn search_target(
    p: Palette,
    anchor: Option<ScrollAnchor>,
    field: Div,
) -> impl IntoElement {
    col()
        .id("settings-field-target")
        .min_w_0()
        .when_some(anchor, |target, anchor| {
            target
                .anchor_scroll(Some(anchor))
                .border_l_2()
                .border_color(rgb(p.accent))
                .pl(px(SPACE_S))
        })
        .child(field)
}

impl super::Preferences {
    /// A setting the rail's filter can find: marked and scrolled to when it was.
    pub(super) fn target(
        &self,
        p: Palette,
        field: super::rail::SearchField,
        control: Div,
    ) -> impl IntoElement + use<> {
        search_target(p, self.anchor_for(field), control)
    }
}
