//! Identity of the selected conversation from the already loaded host replica.

use super::{Mobile, Screen, button, column, scroll};
use crate::{
    arcade::{self, Palette, Tone},
    session_usage::Binding,
};
use gpui::{Context, FontWeight, IntoElement, ParentElement as _, Styled as _, div, px, rgb};
use gpui_component::button::Button;
use ox_desk_core::codex::history::ThreadRow;

fn row(app: &Mobile) -> Option<&ThreadRow> {
    let scope = app.scope.as_ref()?;
    let store = app.store()?;
    if app.client.is_none()
        || store.profile().project != scope.project
        || store.profile().route != scope.route
    {
        return None;
    }
    store.catalog_row(app.owner()?)
}

fn binding(app: &Mobile) -> Option<Binding> {
    Some(Binding::new(
        app.client.as_ref()?.local_pairing_id().to_owned(),
        app.scope.clone()?,
        row(app)?.id.clone(),
    ))
}

pub(super) fn entry(app: &Mobile, cx: &mut Context<Mobile>) -> Option<Button> {
    let target = binding(app)?;
    Some(
        button("session-details", "Details")
            .accessibility_label("Session details")
            .on_click(cx.listener(move |app, _, window, cx| {
                if app.screen == Screen::Conversation && binding(app).as_ref() == Some(&target) {
                    app.session_details_open = Some(target.clone());
                    app.navigate(Screen::SessionDetails, window, cx);
                }
            })),
    )
}

fn fields(app: &Mobile) -> Option<[(&'static str, String); 4]> {
    let target = app.session_details_open.as_ref()?;
    let pairing = app.client.as_ref()?.local_pairing_id();
    let scope = app.scope.as_ref()?;
    if !target.matches(pairing, Some(scope), app.owner()) {
        return None;
    }
    let row = row(app)?;
    let host = app
        .directory
        .host_name
        .as_deref()
        .filter(|name| !name.trim().is_empty())
        .unwrap_or(&app.origin);
    Some([
        ("Title", row.title().to_owned()),
        ("Host", host.to_owned()),
        ("Project", scope.project.display().to_string()),
        (
            "Runtime and billing",
            app.store()?.thread_route(Some(&row.id)).label(),
        ),
    ])
}

pub(super) fn screen(app: &Mobile, cx: &mut Context<Mobile>) -> impl IntoElement {
    let palette = Palette::get(cx);
    let view = scroll("session-details");
    let Some(fields) = fields(app) else {
        return view.child(arcade::banner(
            palette,
            Tone::Muted,
            "CLOSED",
            "This conversation is no longer open.",
            cx,
        ));
    };
    let cartridge = app
        .scope
        .as_ref()
        .map(|scope| arcade::cartridge_for_route(&scope.route))
        .unwrap_or(ox_desk_core::cartridge::Cartridge::Codex);
    let [(_, title), (_, host), (_, project), (_, route)] = fields;
    view.child(arcade::section_rule(palette, "CONVERSATION", cx))
        .child(
            arcade::card(palette)
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .min_w_0()
                        .child(arcade::cartridge(palette, cartridge, true))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(palette.fg))
                                .child(title),
                        ),
                )
                .child(
                    column()
                        .gap(px(2.))
                        .child(arcade::eyebrow(palette, Tone::Muted, "RUNTIME", cx))
                        .child(div().text_sm().text_color(rgb(palette.fg)).child(route)),
                )
                .child(
                    column()
                        .gap(px(2.))
                        .child(arcade::eyebrow(palette, Tone::Muted, "HOST", cx))
                        .child(div().text_sm().text_color(rgb(palette.fg)).child(host)),
                )
                .child(
                    column()
                        .gap(px(4.))
                        .child(arcade::eyebrow(palette, Tone::Muted, "PROJECT", cx))
                        .child(arcade::mono_well(palette, cx).child(project)),
                ),
        )
}
