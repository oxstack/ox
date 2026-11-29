//! The move destination review, and the one move it can schedule.
//!
//! It asks the paired host for the same worker inventory the browser's move
//! controls read and lists what the source conversation could move to. A tap
//! on an available host while the conversation runs a turn schedules the same
//! typed `Action::MoveSession` the browser sends, with `after_turn: true`. It
//! changes no grant and starts nothing while the screen is opened or
//! refreshed: until the source host's signed progress names the operation the
//! screen says only that it is waiting.

use crate::{
    mobile::{Mobile, button, column, scroll},
    move_destinations, move_status, remote,
};
use gpui::{AppContext as _, Context, IntoElement, ParentElement as _, Styled as _, Window, div};
use gpui_component::{ActiveTheme as _, Disableable as _};
use ox_desk_core::store::Connection;
use std::io;

/// Ask for the destination inventory once, unless a review is not open or the
/// bound conversation or host changed.
pub(crate) fn load(app: &mut Mobile, window: &mut Window, cx: &mut Context<Mobile>) {
    let Some(binding) = app.move_destinations.binding().cloned() else {
        return;
    };
    if !binding.is_current(app.scope.as_ref(), app.owner(), &app.origin) {
        app.move_destinations
            .refuse(move_destinations::STALE_REVIEW.into());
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
    let ready = app
        .store()
        .is_some_and(|store| store.state() == &Connection::Ready);
    let marked = app
        .store()
        .and_then(|store| store.session_mark(&binding.thread, "move"));
    let scheduled = app.move_destinations.scheduled().map(str::to_owned);
    // Only the source host's progress for this exact operation confirms the
    // schedule; an earlier move's mark is not this review's acknowledgement.
    let confirmed = scheduled
        .as_deref()
        .and_then(|operation| move_status::read_operation(ready, marked, operation));
    let moving = scheduled.is_none() && move_destinations::move_in_flight(ready, marked);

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
                .child(move_destinations::SCHEDULE_PROMISE),
        )
        .child(
            div()
                .text_sm()
                .text_color(cx.theme().muted_foreground)
                .child(move_destinations::running_note(running, &source)),
        );
    if scheduled.is_none() {
        view = view.child(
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
    }
    if !current {
        view = view.child(
            div()
                .text_sm()
                .text_color(cx.theme().warning)
                .child(move_destinations::STALE_REVIEW),
        );
    }
    if let Some(refusal) = app.move_destinations.refusal() {
        view = view.child(
            div()
                .text_sm()
                .text_color(cx.theme().danger)
                .child(refusal.to_owned()),
        );
    }
    if let Some(progress) = confirmed {
        return view.child(
            column()
                .p_2()
                .rounded_md()
                .bg(cx.theme().secondary)
                .child(
                    div()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .child(progress.title),
                )
                .child(
                    div()
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                        .child(progress.detail),
                ),
        );
    }
    if scheduled.is_some() {
        // Written to the host; the signed progress has not named it yet.
        return view.child(
            div()
                .text_sm()
                .text_color(cx.theme().muted_foreground)
                .child(if ready {
                    move_destinations::WAITING_CONFIRM
                } else {
                    move_destinations::RECONNECT_STATUS
                }),
        );
    }
    if moving {
        view = view.child(
            div()
                .text_sm()
                .text_color(cx.theme().warning)
                .child(move_destinations::ALSO_MOVING),
        );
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
            let can_schedule = running && current && ready && !moving;
            view = view.children(
                inventory
                    .destinations
                    .iter()
                    .enumerate()
                    .map(|(index, destination)| card(destination, index, can_schedule, cx)),
            );
        }
    }
    view
}

/// Schedule the move this person just chose. The destination is checked
/// against the signed inventory the review showed, the review must still
/// describe the phone's conversation, and the action is written once. If the
/// connection does not take it, nothing is scheduled and the review may be
/// tapped again.
pub(crate) fn schedule(app: &mut Mobile, destination: &str, cx: &mut Context<Mobile>) {
    let current = app
        .move_destinations
        .binding()
        .is_some_and(|binding| binding.is_current(app.scope.as_ref(), app.owner(), &app.origin));
    let connected = app.client.is_some()
        && app
            .store()
            .is_some_and(|store| store.state() == &Connection::Ready);
    if current && connected {
        let unavailable = app.store().zip(app.owner()).and_then(|(store, thread)| {
            if move_destinations::move_in_flight(true, store.session_mark(thread, "move")) {
                Some(move_destinations::ALSO_MOVING)
            } else if !app.can_review_move_destinations() {
                Some("This host no longer offers a move for this conversation.")
            } else if !store
                .transcript(thread)
                .is_some_and(|transcript| transcript.active_turn().is_some())
            {
                Some("The turn finished. A move can be scheduled during a running turn.")
            } else {
                None
            }
        });
        if let Some(reason) = unavailable {
            app.move_destinations.refuse_schedule(reason.into());
            cx.notify();
            return;
        }
    }
    match app
        .move_destinations
        .schedule(current, connected, destination)
    {
        Ok(session) => {
            // The typed action goes out on the subscription that answered the
            // review. Its signed reply says whether the host took it; the
            // move itself appears in the host's progress.
            let result = match app
                .store()
                .filter(|store| store.state() == &Connection::Ready)
            {
                Some(store) => store.start_replica_move(session),
                None => Err(io::Error::other(move_destinations::NOT_CONNECTED)),
            };
            match result {
                Ok(request) => {
                    app.move_destinations.sent(request);
                    app.clear_error();
                }
                Err(error) => {
                    // The subscription refused to write the action, so the
                    // host never saw it and a later tap is a new attempt.
                    app.move_destinations.release_schedule();
                    app.failure(error, cx);
                }
            }
        }
        Err(error) => {
            app.move_destinations.refuse_schedule(error);
        }
    }
    cx.notify();
}

/// One destination: the host's own name, whether it can take this move, and
/// what a move would create there. Only a host that can take it, while a turn
/// is running and no move is in progress, offers the deliberate schedule.
fn card(
    destination: &move_destinations::Destination,
    index: usize,
    can_schedule: bool,
    cx: &Context<Mobile>,
) -> gpui::Div {
    let (status, color) = if destination.available() {
        ("Available", cx.theme().success)
    } else {
        (
            destination.unavailable.unwrap_or("Unavailable"),
            cx.theme().muted_foreground,
        )
    };
    let mut card = column()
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
        );
    if can_schedule && destination.available() {
        let id = destination.id.clone();
        card = card.child(
            button(
                ("schedule-move", index),
                format!("Schedule move to {}", destination.name),
            )
            .on_click(cx.listener(move |app, _, _, cx| schedule(app, &id, cx))),
        );
    }
    card
}
