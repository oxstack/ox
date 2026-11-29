//! The read-only move destination review.
//!
//! It asks the paired host for the same worker inventory the browser's move
//! controls read and lists what the source conversation could move to. It
//! sends no move, changes no grant, and has no Submit: the screen exists to
//! review destinations.

use crate::{
    mobile::{Mobile, button, column, scroll},
    move_destinations, remote,
};
use gpui::{AppContext as _, Context, IntoElement, ParentElement as _, Styled as _, Window, div};
use gpui_component::{ActiveTheme as _, Disableable as _};
use ox_desk_core::store::Connection;

/// Ask for the destination inventory once, unless a review is not open or the
/// bound conversation or host changed.
pub(crate) fn load(app: &mut Mobile, window: &mut Window, cx: &mut Context<Mobile>) {
    let Some(binding) = app.move_destinations.binding().cloned() else {
        return;
    };
    if !binding.is_current(app.scope.as_ref(), app.owner(), &app.origin) {
        app.move_destinations.refuse(
            "This review belongs to a conversation that is no longer selected. Open it again."
                .into(),
        );
        cx.notify();
        return;
    }
    if app
        .store()
        .is_none_or(|store| store.state() != &Connection::Ready)
    {
        app.move_destinations
            .refuse("Reconnect to the host before reviewing move destinations.".into());
        cx.notify();
        return;
    }
    let Some(client) = app.client.clone() else {
        app.move_destinations
            .refuse("Reconnect to the host before reviewing move destinations.".into());
        cx.notify();
        return;
    };
    if app.move_destinations.loading() {
        return;
    }
    let Some(generation) = app.move_destinations.request() else {
        return;
    };
    let route = app.store().map_or_else(
        || binding.scope.route.clone(),
        |store| store.thread_route(Some(&binding.thread)),
    );
    let project = app.store().map_or_else(
        || binding.scope.project.clone(),
        |store| store.profile().project.clone(),
    );
    let task = cx.background_spawn(async move {
        remote::move_destinations(client, project)
            .map(|inventory| move_destinations::read(&inventory, &route))
            .map_err(|error| error.to_string())
    });
    app.move_review_task = Some(cx.spawn_in(window, async move |view, cx| {
        let result = task.await;
        let _ = view.update_in(cx, |app, _, cx| {
            // The person moved to another conversation, re-paired, or asked
            // again while this request was out. Its answer describes something
            // else now, so it is dropped.
            let current = app.move_destinations.binding().is_some_and(|binding| {
                binding.is_current(app.scope.as_ref(), app.owner(), &app.origin)
            });
            if app.move_destinations.apply(generation, current, result) {
                cx.notify();
            }
        });
    }));
    cx.notify();
}

pub(crate) fn screen(app: &Mobile, cx: &mut Context<Mobile>) -> impl IntoElement {
    let view = scroll("move-destinations");
    let Some(binding) = app.move_destinations.binding() else {
        return view.child("Open Review destinations from a conversation.");
    };
    let current = binding.is_current(app.scope.as_ref(), app.owner(), &app.origin);
    let source = app
        .directory
        .host_name
        .as_deref()
        .map(move_destinations::display_name)
        .filter(|name| name != "Unnamed host")
        .unwrap_or_else(|| "this host".to_owned());
    let running = app
        .store()
        .and_then(|store| store.transcript(&binding.thread))
        .is_some_and(|transcript| transcript.active_turn().is_some());
    let title = app
        .store()
        .and_then(|store| {
            store
                .threads()
                .iter()
                .find(|thread| thread.id == binding.thread)
        })
        .map(|thread| thread.title().to_owned())
        .unwrap_or_else(|| "this conversation".to_owned());
    let loading = app.move_destinations.loading();

    let mut view = view
        .child(
            div()
                .text_sm()
                .text_color(cx.theme().muted_foreground)
                .child(format!("Destinations for {title} on {source}.")),
        )
        .child(
            div()
                .text_sm()
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .child(move_destinations::REVIEW_ONLY),
        )
        .child(
            div()
                .text_sm()
                .text_color(cx.theme().muted_foreground)
                .child(move_destinations::running_note(running, &source)),
        )
        .child(
            button(
                "refresh-move-destinations",
                if loading {
                    "Checking connected hosts…"
                } else {
                    "Refresh destinations"
                },
            )
            .disabled(loading || !current)
            .on_click(cx.listener(|app, _, window, cx| load(app, window, cx))),
        );
    if !current {
        view = view.child(div().text_sm().text_color(cx.theme().warning).child(
            "This review belongs to a conversation that is no longer selected. Open it again.",
        ));
    }
    match app.move_destinations.result() {
        None if loading => view = view.child(div().text_sm().child("Checking connected hosts…")),
        None => {}
        Some(Err(error)) => {
            view = view.child(
                div()
                    .text_sm()
                    .text_color(cx.theme().danger)
                    .child(error.clone()),
            );
        }
        Some(Ok(inventory)) => {
            if let Some(warning) = inventory.warning.clone() {
                view = view.child(
                    div()
                        .text_sm()
                        .text_color(cx.theme().warning)
                        .child(warning),
                );
            } else if let Some(message) = move_destinations::guidance(&inventory.destinations) {
                view = view.child(
                    div()
                        .text_sm()
                        .text_color(cx.theme().warning)
                        .child(message),
                );
            }
            view = view.children(
                inventory
                    .destinations
                    .iter()
                    .map(|destination| card(destination, cx)),
            );
        }
    }
    view
}

/// One destination: the host's own name, whether it can take this move, and
/// what a move would create there. There is no action in the card.
fn card(destination: &move_destinations::Destination, cx: &Context<Mobile>) -> gpui::Div {
    let (status, color) = if destination.available() {
        ("Available", cx.theme().success)
    } else {
        (
            destination.unavailable.unwrap_or("Unavailable"),
            cx.theme().muted_foreground,
        )
    };
    column()
        .p_2()
        .rounded_md()
        .bg(cx.theme().secondary)
        .gap_1()
        .child(
            div()
                .flex()
                .justify_between()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .truncate()
                        .child(destination.name.clone()),
                )
                .child(div().text_sm().text_color(color).child(status)),
        )
        .child(
            div()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(destination.detail.clone()),
        )
}
