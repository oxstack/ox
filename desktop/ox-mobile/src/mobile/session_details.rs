//! Identity of the selected conversation from the already loaded host replica.

use super::{Mobile, Screen, button, column, scroll};
use crate::session_usage::Binding;
use gpui::{Context, IntoElement, ParentElement as _, Styled as _, div};
use gpui_component::{ActiveTheme as _, button::Button};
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
    let view = scroll("session-details");
    let Some(fields) = fields(app) else {
        return view.child("This conversation is no longer open.");
    };
    view.child(
        column()
            .flex_shrink_0()
            .children(fields.map(|(label, value)| {
                column()
                    .gap_1()
                    .child(
                        div()
                            .text_sm()
                            .text_color(cx.theme().muted_foreground)
                            .child(label),
                    )
                    .child(div().child(value))
            })),
    )
}
