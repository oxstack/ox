//! On-demand status for the active paired host.

use crate::{
    arcade::{self, Palette, Tone},
    host_status::{self, ConnectionOverview},
    mobile::{Mobile, button, scroll},
    remote,
};
use gpui::{
    AppContext as _, Context, IntoElement, ParentElement as _, Styled as _, Task, Window, div,
    prelude::FluentBuilder as _, rgb,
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
    request: Option<Task<()>>,
}

impl Connection {
    /// Clear the view and invalidate any reply still in flight.
    pub(crate) fn reset(&mut self) {
        self.request = None;
        self.busy = false;
        self.generation = self.generation.wrapping_add(1);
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
    app.host_connection.reset();
    let generation = app.host_connection.generation;
    let origin = app.origin.clone();
    app.host_connection.busy = true;
    app.host_connection.error = None;
    app.clear_error();
    let task = cx.background_spawn(async move { remote::host_connection(client) });
    app.host_connection.request = Some(cx.spawn_in(window, async move |view, cx| {
        let result = task.await;
        let _ = view.update_in(cx, |app, _, cx| {
            // The host was re-paired, or the screen was left, while this
            // check was out. Its answer describes something else now.
            if app.origin != origin || app.host_connection.generation != generation {
                return;
            }
            app.host_connection.busy = false;
            match result {
                Ok(overview) => app.host_connection.overview = Some(overview),
                Err(error) => {
                    app.host_connection.error =
                        Some(host_status::connection_error(error.kind()).to_owned());
                }
            }
            cx.notify();
        });
    }));
    cx.notify();
}

pub(crate) fn screen(app: &Mobile, cx: &mut Context<Mobile>) -> impl IntoElement {
    let palette = Palette::get(cx);
    let busy = app.host_connection.busy;
    let overview = app.host_connection.overview.clone();
    let error = app.host_connection.error.clone();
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
            view.child(arcade::banner(
                palette,
                Tone::Error,
                "UNREACHABLE",
                error,
                cx,
            ))
        })
        .when_some(overview, |view, overview| view.child(card(&overview, cx)))
        .child(
            div()
                .text_xs()
                .text_color(rgb(palette.muted))
                .child(host_status::DOCTOR_HINT),
        )
}

/// One card built only from the safe summary.
fn card(overview: &ConnectionOverview, cx: &Context<Mobile>) -> gpui::Div {
    let palette = Palette::get(cx);
    let mut card = arcade::card(palette)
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
                        .font_family(cx.theme().mono_font_family.clone())
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .truncate()
                        .child(overview.host().to_owned()),
                )
                .child(arcade::status_pill(palette, Tone::Success, "REACHABLE", cx)),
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
    card
}

fn fact(label: &'static str, value: &str, cx: &Context<Mobile>) -> gpui::Div {
    let palette = Palette::get(cx);
    div()
        .flex()
        .justify_between()
        .gap_2()
        .child(div().text_sm().text_color(rgb(palette.muted)).child(label))
        .child(
            div()
                .font_family(cx.theme().mono_font_family.clone())
                .text_sm()
                .truncate()
                .child(value.to_owned()),
        )
}
