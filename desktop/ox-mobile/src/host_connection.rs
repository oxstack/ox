//! Native host connection status.
//!
//! The screen follows the active paired host's own status samples, read only,
//! over the authenticated mobile `remote::Link`. It shows reachability, the
//! host's profile name, its build and protocol version, and how many workers
//! it runs. Nothing else from the host status is exposed; the detailed checks
//! stay in `ox host doctor` on the host.
//!
//! A reply is accepted only for the host and screen that asked, so leaving the
//! screen, re-pairing, or a newer check drops it. A host too old to advertise
//! `host_status` is still shown as reachable from its hello.
use crate::{
    host_status::{self, ConnectionOverview},
    mobile::{Mobile, button, column, scroll},
    remote::{self, ConnectionEvent, HostWatch},
};
use gpui::{
    AppContext as _, Context, IntoElement, ParentElement as _, Styled as _, Task, Window, div,
    prelude::FluentBuilder as _,
};
use gpui_component::{ActiveTheme as _, Disableable as _};

#[derive(Default)]
pub(crate) struct Connection {
    /// The host's last safe summary. `None` until one check has succeeded.
    overview: Option<ConnectionOverview>,
    error: Option<String>,
    busy: bool,
    /// Bumped when the paired host or this screen changes, so a reply that
    /// belongs to the previous one is dropped instead of shown.
    generation: u64,
    watch: Option<HostWatch>,
    events: Option<Task<()>>,
    request: Option<Task<()>>,
}

impl Connection {
    /// Stop following the host and drop any reply still in flight.
    pub(crate) fn cancel(&mut self) {
        self.request = None;
        self.events = None;
        self.watch = None;
        self.busy = false;
        self.generation = self.generation.wrapping_add(1);
    }

    /// Forget everything shown for the previous host.
    pub(crate) fn reset(&mut self) {
        self.cancel();
        self.overview = None;
        self.error = None;
    }
}

/// Ask this host for its connection status. A check already in flight owns the
/// screen until its result lands, so a second tap cannot race it.
pub(crate) fn refresh(app: &mut Mobile, window: &mut Window, cx: &mut Context<Mobile>) {
    if app.host_connection.busy {
        return;
    }
    let Some(client) = app.client.clone() else {
        return;
    };
    app.host_connection.cancel();
    let generation = app.host_connection.generation;
    let origin = app.origin.clone();
    app.host_connection.busy = true;
    app.host_connection.error = None;
    app.clear_error();
    let task = cx.background_spawn(async move { remote::watch_host(client) });
    app.host_connection.request = Some(cx.spawn_in(window, async move |view, cx| {
        let result = task.await;
        let _ = view.update_in(cx, |app, window, cx| {
            // The host was re-paired, or the screen was left, while this
            // check was out. Its answer describes something else now.
            if app.origin != origin || app.host_connection.generation != generation {
                return;
            }
            app.host_connection.busy = false;
            match result {
                Ok((overview, watch)) => {
                    app.host_connection.overview = Some(overview);
                    app.host_connection.error = None;
                    app.host_connection.watch = watch;
                    app.host_connection.follow(window, cx, origin, generation);
                }
                Err(error) => {
                    app.host_connection.watch = None;
                    app.host_connection.error =
                        Some(host_status::connection_error(error.kind()).to_owned());
                }
            }
            cx.notify();
        });
    }));
    cx.notify();
}

impl Connection {
    /// Follow the live samples until the link closes or the screen changes.
    fn follow(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Mobile>,
        origin: String,
        generation: u64,
    ) {
        let Some(watch) = self.watch.as_ref() else {
            return;
        };
        let events = watch.events();
        self.events = Some(cx.spawn_in(window, async move |view, cx| {
            while let Ok(event) = events.recv_async().await {
                if view
                    .update_in(cx, |app, _, cx| {
                        if app.origin != origin || app.host_connection.generation != generation {
                            return;
                        }
                        match event {
                            ConnectionEvent::Status(overview) => {
                                app.host_connection.overview = Some(overview);
                                app.host_connection.error = None;
                            }
                            ConnectionEvent::Disconnected(kind) => {
                                app.host_connection.watch = None;
                                app.host_connection.error =
                                    Some(host_status::connection_error(kind).to_owned());
                            }
                        }
                        cx.notify();
                    })
                    .is_err()
                {
                    break;
                }
            }
        }));
    }
}

pub(crate) fn screen(app: &Mobile, cx: &mut Context<Mobile>) -> impl IntoElement {
    let busy = app.host_connection.busy;
    let overview = app.host_connection.overview.clone();
    let has_overview = overview.is_some();
    let error = app.host_connection.error.clone();
    let failed = error.is_some();
    scroll("host-connection")
        .child(
            button(
                "refresh-host-connection",
                if busy {
                    "Checking…"
                } else {
                    "Check connection"
                },
            )
            .disabled(busy)
            .on_click(cx.listener(|app, _, window, cx| refresh(app, window, cx))),
        )
        .when_some(error, |view, error| {
            view.child(div().text_sm().text_color(cx.theme().danger).child(error))
        })
        .when(!has_overview && busy, |view| {
            view.child(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child("Checking the host connection…"),
            )
        })
        .when_some(overview, |view, overview| {
            view.child(card(&overview, !failed, cx))
                .when(failed, |view| {
                    view.child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child("These details are what the host last reported."),
                    )
                })
        })
        .when(!has_overview && !busy && !failed, |view| {
            view.child(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child("No connection check yet."),
            )
        })
        .child(
            div()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(host_status::DOCTOR_HINT),
        )
}

/// One card built only from the safe summary.
fn card(overview: &ConnectionOverview, reachable: bool, cx: &Context<Mobile>) -> gpui::Div {
    let (status, color) = if reachable {
        ("Reachable", cx.theme().success)
    } else {
        ("Not reachable", cx.theme().danger)
    };
    let mut card = column()
        .p_2()
        .gap_1()
        .rounded_md()
        .bg(cx.theme().secondary)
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
                        .child(overview.host().to_owned()),
                )
                .child(div().text_sm().text_color(color).child(status)),
        )
        .child(fact(
            "Version",
            overview.version().unwrap_or("Not reported"),
            cx,
        ))
        .child(fact(
            "Protocol",
            &format!("OX protocol {}", overview.protocol()),
            cx,
        ));
    if let Some(workers) = overview.workers() {
        card = card.child(fact("Workers", &workers, cx));
    }
    if !overview.live() {
        card = card.child(
            div()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(host_status::NO_LIVE_STATUS),
        );
    }
    card
}

fn fact(label: &'static str, value: &str, cx: &Context<Mobile>) -> gpui::Div {
    div()
        .flex()
        .justify_between()
        .gap_2()
        .child(
            div()
                .text_sm()
                .text_color(cx.theme().muted_foreground)
                .child(label),
        )
        .child(div().text_sm().truncate().child(value.to_owned()))
}
