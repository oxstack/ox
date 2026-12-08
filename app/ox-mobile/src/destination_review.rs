//! Review linked hosts and request a move using the paired host's signed inventory.
//!
//! An idle conversation offers an immediate move. A running conversation offers
//! the existing after-turn action. Only signed progress confirms a move.

use crate::{
    handoff::Binding,
    mobile::{Mobile, button, scroll},
    move_destinations, move_status, remote,
};
use gpui::{
    AppContext as _, Context, IntoElement, ParentElement as _, Styled as _, Window, div,
    prelude::FluentBuilder as _,
};
use gpui_component::Disableable as _;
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
    let palette = crate::arcade::Palette::get(cx);
    let view = scroll("move-destinations");
    let Some(binding) = app.move_destinations.binding() else {
        return view.child(crate::arcade::banner(
            palette,
            crate::arcade::Tone::Muted,
            "DESTINATIONS",
            "Open Review destinations from a conversation.",
            cx,
        ));
    };
    let current = binding.is_current(app.scope.as_ref(), app.owner(), &app.origin);
    let source = app
        .directory
        .host_name
        .as_deref()
        .map(move_destinations::display_name)
        .filter(|name| name != "Unnamed host")
        .unwrap_or_else(|| "this host".to_owned());
    let running = source_running(app, &binding.thread);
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

    let mut view = view.child(
        crate::arcade::card(palette)
            .child(
                div()
                    .text_sm()
                    .text_color(gpui::rgb(palette.muted))
                    .child(format!("Destinations for {title} on {source}.")),
            )
            .child(
                div()
                    .text_sm()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(gpui::rgb(palette.fg))
                    .child(move_destinations::MOVE_EFFECT),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(gpui::rgb(palette.muted))
                    .child(match running {
                        Some(running) => move_destinations::running_note(running, &source),
                        None => "Waiting for the source conversation to load.".into(),
                    }),
            ),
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
    let palette = crate::arcade::Palette::get(cx);
    if !current {
        view = view.child(crate::arcade::banner(
            palette,
            crate::arcade::Tone::Warning,
            "STALE REVIEW",
            move_destinations::STALE_REVIEW,
            cx,
        ));
    }
    if let Some(refusal) = app.move_destinations.refusal() {
        view = view.child(crate::arcade::banner_dismiss(
            palette,
            crate::arcade::Tone::Error,
            "REFUSED",
            refusal.to_owned(),
            "dismiss-move-refusal",
            cx.listener(|app, _, _, cx| {
                app.move_destinations.clear_refusal();
                cx.notify();
            }),
            cx,
        ));
    }
    if let Some(progress) = confirmed {
        return view.child(
            crate::arcade::card(palette)
                .child(crate::arcade::eyebrow(
                    palette,
                    crate::arcade::Tone::Accent,
                    "MOVE STATUS",
                    cx,
                ))
                .child(
                    div()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .child(progress.title),
                )
                .child(
                    div()
                        .text_sm()
                        .text_color(gpui::rgb(palette.muted))
                        .child(progress.detail),
                ),
        );
    }
    if scheduled.is_some() {
        // Written to the host; the signed progress has not named it yet.
        return view.child(crate::arcade::banner(
            palette,
            crate::arcade::Tone::Accent,
            "SCHEDULED",
            if ready {
                move_destinations::WAITING_CONFIRM
            } else {
                move_destinations::RECONNECT_STATUS
            },
            cx,
        ));
    }
    if moving {
        view = view.child(crate::arcade::banner(
            palette,
            crate::arcade::Tone::Warning,
            "IN PROGRESS",
            move_destinations::ALSO_MOVING,
            cx,
        ));
    }
    match app.move_destinations.result() {
        None if loading => {
            view = view.child(crate::arcade::card(palette).child("Checking connected hosts…"))
        }
        None => {}
        Some(Err(error)) => {
            view = view.child(crate::arcade::banner_dismiss(
                palette,
                crate::arcade::Tone::Error,
                "ERROR",
                error.clone(),
                "dismiss-move-destinations-error",
                cx.listener(|app, _, _, cx| {
                    app.move_destinations.clear_error();
                    cx.notify();
                }),
                cx,
            ));
        }
        Some(Ok(inventory)) => {
            if let Some(warning) = inventory.warning.clone() {
                view = view.child(crate::arcade::banner_dismiss(
                    palette,
                    crate::arcade::Tone::Warning,
                    "NOTICE",
                    warning,
                    "dismiss-move-destinations-warning",
                    cx.listener(|app, _, _, cx| {
                        app.move_destinations.clear_warning();
                        cx.notify();
                    }),
                    cx,
                ));
            } else if let Some(message) = move_destinations::guidance(&inventory.destinations) {
                view = view.child(crate::arcade::banner(
                    palette,
                    crate::arcade::Tone::Warning,
                    "GUIDANCE",
                    message,
                    cx,
                ));
            }
            let offer = running
                .filter(|_| current && ready && !moving)
                .zip(app.client.as_ref().map(|client| client.local_pairing_id()));
            view = view.children(
                inventory
                    .destinations
                    .iter()
                    .enumerate()
                    .map(|(index, destination)| card(binding, destination, index, offer, cx)),
            );
        }
    }
    view
}

fn source_running(app: &Mobile, thread: &str) -> Option<bool> {
    let store = app.store()?;
    let transcript = store.transcript(thread)?;
    (transcript.is_ready() && !store.sending(Some(thread)))
        .then(|| transcript.active_turn().is_some())
}

/// Send one explicitly chosen move from the current destination review.
fn request_move(
    app: &mut Mobile,
    reviewed: &Binding,
    pairing_id: &str,
    destination: &str,
    after_turn: bool,
    cx: &mut Context<Mobile>,
) {
    let current = app.move_destinations.binding() == Some(reviewed)
        && reviewed.is_current(app.scope.as_ref(), app.owner(), &app.origin)
        && app
            .client
            .as_ref()
            .is_some_and(|client| client.local_pairing_id() == pairing_id);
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
            } else if source_running(app, thread) != Some(after_turn) {
                Some("The conversation’s running state changed. Review the updated action before moving.")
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
        .schedule(current, connected, destination, after_turn)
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
/// what a move would create there.
fn card(
    binding: &Binding,
    destination: &move_destinations::Destination,
    index: usize,
    offer: Option<(bool, &str)>,
    cx: &Context<Mobile>,
) -> gpui::Div {
    let palette = crate::arcade::Palette::get(cx);
    let (status, tone) = if destination.available() {
        ("AVAILABLE", crate::arcade::Tone::Success)
    } else {
        ("UNAVAILABLE", crate::arcade::Tone::Muted)
    };
    let mut card = crate::arcade::card(palette)
        .child(
            div()
                .flex()
                .flex_wrap()
                .justify_between()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .truncate()
                        .text_color(gpui::rgb(palette.fg))
                        .child(destination.name.clone()),
                )
                .child(crate::arcade::status_pill(palette, tone, status, cx)),
        )
        .when_some(
            (!destination.available())
                .then_some(destination.unavailable)
                .flatten(),
            |card, reason| {
                card.child(
                    div()
                        .text_xs()
                        .text_color(gpui::rgb(palette.warning))
                        .child(reason),
                )
            },
        )
        .child(
            div()
                .text_xs()
                .text_color(gpui::rgb(palette.muted))
                .child(destination.detail.clone()),
        );
    if let Some((after_turn, pairing_id)) = offer.filter(|_| destination.available()) {
        let reviewed = binding.clone();
        let pairing_id = pairing_id.to_owned();
        let id = destination.id.clone();
        let label = if after_turn {
            format!("Schedule move to {}", destination.name)
        } else {
            format!("Move to {}", destination.name)
        };
        card = card.child(button(("request-move", index), label).on_click(cx.listener(
            move |app, _, _, cx| {
                request_move(app, &reviewed, &pairing_id, &id, after_turn, cx);
            },
        )));
    }
    card
}
