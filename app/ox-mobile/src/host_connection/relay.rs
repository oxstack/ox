//! Which iroh relay the host uses: the OX relay in Helsinki, the public
//! ones, or its own. The phone reads and changes the same signed
//! `host_relay` setting as OX Desktop. An own relay needs its operator token,
//! so it is set on the host with `ox host relay set` and only shown here.
use crate::{
    arcade::{self, Palette, Tone},
    mobile::{Mobile, column},
};
use gpui::{
    AppContext as _, Context, IntoElement, ParentElement as _, StatefulInteractiveElement as _,
    Styled as _, Task, Window, div, prelude::FluentBuilder as _, rgb,
};
use ox_host_web::{
    client::{self, PairedClient},
    relay::{Choice, Status},
};
use std::io;

#[derive(Default)]
pub(super) struct State {
    current: Option<Status>,
    error: Option<String>,
    generation: u64,
    request: Option<Task<()>>,
}

impl State {
    pub(super) fn cancel(&mut self) {
        *self = Self {
            generation: self.generation.wrapping_add(1),
            ..Self::default()
        };
    }
}

/// The request for a read, or for a choice. The host's test
/// `a_phone_reads_and_chooses_the_hosts_relay` sends these same bodies.
fn request_body(choice: Option<Choice>) -> serde_json::Value {
    match choice {
        Some(choice) => serde_json::json!({"action": "host_relay", "choice": choice}),
        None => serde_json::json!({"action": "host_relay"}),
    }
}

async fn request(client: PairedClient, choice: Option<Choice>) -> io::Result<Status> {
    let reply = client.settings(request_body(choice)).await?;
    serde_json::from_value(reply).map_err(io::Error::other)
}

pub(super) fn read(app: &mut Mobile, window: &mut Window, cx: &mut Context<Mobile>) {
    send(app, None, window, cx);
}

fn send(app: &mut Mobile, choice: Option<Choice>, window: &mut Window, cx: &mut Context<Mobile>) {
    let state = &mut app.host_connection.relay;
    let Some(client) = app.client.clone().filter(|_| state.request.is_none()) else {
        return;
    };
    let pairing = client.local_pairing_id().to_owned();
    let generation = state.generation;
    state.error = None;
    let task =
        cx.background_spawn(async move { client::runtime()?.block_on(request(client, choice)) });
    state.request = Some(cx.spawn_in(window, async move |view, cx| {
        let result = task.await;
        let _ = view.update_in(cx, |app, _, cx| {
            let state = &mut app.host_connection.relay;
            if state.generation != generation
                || app
                    .client
                    .as_ref()
                    .is_none_or(|client| client.local_pairing_id() != pairing)
            {
                return;
            }
            state.request = None;
            match result {
                Ok(status) => state.current = Some(status),
                Err(error) => {
                    state.error = Some(if state.current.is_none() {
                        format!("Update OX on the host to choose its relay here. ({error})")
                    } else {
                        error.to_string()
                    });
                }
            }
            cx.notify();
        });
    }));
    cx.notify();
}

/// What each choice means, under its name.
fn description(choice: Choice) -> &'static str {
    match choice {
        Choice::Ox => "Run by OX in Finland. A phone running OX admits the host.",
        Choice::Public => "Run by the iroh project and open to everyone.",
        Choice::Own => "Set on the host with ox host relay set URL and its operator token.",
    }
}

pub(super) fn controls(app: &Mobile, cx: &mut Context<Mobile>) -> impl IntoElement {
    let palette = Palette::get(cx);
    let state = &app.host_connection.relay;
    let busy = state.request.is_some();
    let generation = state.generation;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64);
    let mut section = column()
        .child(arcade::section_rule(palette, "HOST RELAY", cx))
        .child(
            div()
                .text_sm()
                .text_color(rgb(palette.muted))
                .child("Used only when a device cannot reach this host directly. The relay forwards encrypted traffic it cannot read."),
        );
    if let Some(current) = &state.current {
        let chosen = current.chosen();
        section = section
            .children(Choice::ALL.into_iter().enumerate().map(|(index, choice)| {
                let selected = chosen == choice;
                // An own relay needs its operator token, so it is chosen on the host.
                let available = selected || choice != Choice::Own;
                arcade::tappable_card(("host-relay", index), palette, selected)
                    .when(!available, |card| card.opacity(0.55))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_sm()
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .child(choice.label()),
                            )
                            .when(selected, |row| {
                                row.child(arcade::status_pill(
                                    palette,
                                    Tone::Accent,
                                    "SELECTED",
                                    cx,
                                ))
                            }),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(palette.muted))
                            .child(description(choice)),
                    )
                    .when(available && !selected, |card| {
                        card.on_click(cx.listener(move |app, _, window, cx| {
                            if app.host_connection.relay.generation == generation
                                && app.host_connection.relay.request.is_none()
                            {
                                arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                                send(app, Some(choice), window, cx);
                            }
                        }))
                    })
            }))
            .child(div().text_sm().child(current.summary(now)));
    }
    section
        .when(busy, |view| {
            view.child(arcade::banner(
                palette,
                Tone::Accent,
                "CONTACTING HOST",
                "Contacting host…",
                cx,
            ))
        })
        .when_some(state.error.clone(), |view, error| {
            view.child(arcade::banner_dismiss(
                palette,
                Tone::Error,
                "RELAY ERROR",
                error,
                "dismiss-host-relay-error",
                cx.listener(|app, _, _, cx| {
                    app.host_connection.relay.error = None;
                    cx.notify();
                }),
                cx,
            ))
        })
}
