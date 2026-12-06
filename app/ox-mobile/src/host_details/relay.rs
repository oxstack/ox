//! Which iroh relay the host uses: the OX relay in Helsinki, the public
//! ones, or its own. The phone reads and changes the same signed
//! `host_relay` setting as OX Desktop. An own relay needs its operator token,
//! so it is set on the host with `ox host relay set` and only shown here.
use crate::{
    arcade::{self, Palette, Tone},
    mobile::{Mobile, button, column},
};
use gpui::{
    AppContext as _, Context, IntoElement, ParentElement as _, Styled as _, Task, Window, div,
    prelude::FluentBuilder as _, rgb,
};
use gpui_component::{Disableable as _, Selectable as _};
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

    pub(super) fn needs_initial_read(&self) -> bool {
        self.current.is_none() && self.error.is_none() && self.request.is_none()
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
    let state = &mut app.details.relay;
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
            let state = &mut app.details.relay;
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

pub(super) fn controls(app: &Mobile, cx: &mut Context<Mobile>) -> impl IntoElement {
    let palette = Palette::get(cx);
    let state = &app.details.relay;
    let busy = state.request.is_some();
    let generation = state.generation;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64);
    let mut card = arcade::card(palette).child(
        div()
            .text_sm()
            .text_color(rgb(palette.muted))
            .child("Devices reach this host through a relay when they cannot connect directly. The relay cannot read the traffic."),
    );
    if let Some(reach) = app
        .client
        .as_ref()
        .and_then(|client| ox_host_web::iroh_link::reach(client.origin()))
    {
        card = card.child(
            div()
                .text_sm()
                .text_color(rgb(palette.muted))
                .child(format!(
                    "This phone\u{2019}s connection now: {}.",
                    reach.label()
                )),
        );
    }
    if let Some(current) = &state.current {
        let chosen = current.chosen();
        card = card
            .child(
                div().flex().flex_wrap().gap_2().children(
                    Choice::ALL.into_iter().enumerate().map(|(index, choice)| {
                        button(("host-relay", index), choice.label())
                            .selected(chosen == choice)
                            .disabled(
                                busy || chosen == choice
                                    || (choice == Choice::Own && chosen != Choice::Own),
                            )
                            .on_click(cx.listener(move |app, _, window, cx| {
                                if app.details.relay.generation == generation
                                    && app.details.relay.request.is_none()
                                {
                                    arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                                    send(app, Some(choice), window, cx);
                                }
                            }))
                    }),
                ),
            )
            .child(
                div()
                    .text_sm()
                    .child(current.summary(now)),
            )
            .when(chosen != Choice::Own, |card| {
                card.child(
                    div()
                        .text_xs()
                        .text_color(rgb(palette.muted))
                        .child("An own relay is set on the host with ox host relay set URL, which asks for its operator token."),
                )
            });
    }
    column().child(super::section("Relay", cx)).child(
        card.when(busy, |view| {
            view.child(arcade::banner(
                palette,
                Tone::Accent,
                "CONTACTING HOST",
                "Contacting host…",
                cx,
            ))
        })
        .when_some(state.error.clone(), |view, error| {
            view.child(arcade::banner(
                palette,
                Tone::Error,
                "RELAY ERROR",
                error,
                cx,
            ))
        })
        .child(
            button("refresh-host-relay", "Refresh relay")
                .w_full()
                .disabled(busy)
                .on_click(cx.listener(|app, _, window, cx| {
                    arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                    read(app, window, cx);
                })),
        ),
    )
}
