//! How this phone reaches the active host, and which relay the host uses
//! when a direct path is not possible. One page, so the path in use and the
//! choice behind it are read together.

use crate::{
    arcade::{self, Palette, Tone},
    host_status::{self, ConnectionOverview},
    mobile::{Mobile, button, scroll},
    remote,
};

mod relay;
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
    relay: relay::State,
}

impl Connection {
    /// Clear the view and invalidate any reply still in flight, the relay's
    /// too: the host changed or the page was left.
    pub(crate) fn reset(&mut self) {
        self.relay.cancel();
        self.reset_check();
    }

    /// Start the connection check over. A relay change still on its way to
    /// the host keeps its answer, so the page shows what the host did.
    fn reset_check(&mut self) {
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
    app.host_connection.reset_check();
    // Reads nothing while a relay change is still out.
    relay::read(app, window, cx);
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
    let reach = app
        .client
        .as_ref()
        .and_then(|client| ox_host_web::iroh_link::reach(client.origin()));
    scroll("host-connection")
        .child(arcade::section_rule(palette, "THIS PHONE", cx))
        .child(card(overview.as_ref(), error.is_some(), busy, reach, cx))
        .when_some(error, |view, error| {
            view.child(arcade::banner_dismiss(
                palette,
                Tone::Error,
                "UNREACHABLE",
                error,
                "dismiss-host-connection-error",
                cx.listener(|app, _, _, cx| {
                    app.host_connection.error = None;
                    cx.notify();
                }),
                cx,
            ))
        })
        .child(relay::controls(app, cx))
        .child(
            button(
                "refresh-host-connection",
                if busy { "Checking…" } else { "Check again" },
            )
            .w_full()
            .disabled(busy)
            .on_click(cx.listener(|app, _, window, cx| refresh(app, window, cx))),
        )
        .child(
            div()
                .text_xs()
                .text_color(rgb(palette.muted))
                .child(host_status::DOCTOR_HINT),
        )
}

/// How this phone reaches the host: the path and round trip it has now,
/// then what the host reported about itself.
fn card(
    overview: Option<&ConnectionOverview>,
    failed: bool,
    busy: bool,
    reach: Option<ox_host_web::iroh_link::Reach>,
    cx: &Context<Mobile>,
) -> gpui::Div {
    let palette = Palette::get(cx);
    let (tone, state) = match (overview, failed) {
        (Some(_), _) => (Tone::Success, "REACHABLE"),
        (None, true) => (Tone::Error, "UNREACHABLE"),
        (None, false) if busy => (Tone::Accent, "CHECKING"),
        (None, false) => (Tone::Accent, "NOT CHECKED"),
    };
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
                        .child(overview.map_or("This host", |o| o.host()).to_owned()),
                )
                .child(arcade::status_pill(palette, tone, state, cx)),
        )
        .child(fact(
            "Path",
            &reach
                .as_ref()
                .map_or_else(|| "Not connected".to_owned(), |reach| reach.path()),
            cx,
        ))
        .when_some(reach.as_ref(), |card, reach| {
            card.child(fact("Round trip", &format!("{} ms", reach.millis()), cx))
        });
    if let Some(overview) = overview {
        card = card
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
