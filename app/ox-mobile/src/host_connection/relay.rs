//! Which iroh relay the host uses: the OX relay in Helsinki, the public
//! ones, or its own. The phone reads and changes the same signed
//! `host_relay` setting as OX Desktop, including setting an own relay.
use crate::{
    arcade::{self, Palette, Tone},
    keyboard_on_tap,
    mobile::{Mobile, button, column, keyboard, keyboard_for},
};
use gpui::{
    AppContext as _, Context, Entity, Focusable as _, IntoElement, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, Subscription, Task, Window, div,
    prelude::FluentBuilder as _, px, rgb,
};
use gpui_component::{
    Disableable as _,
    input::{Input, InputState},
};
use gpui_mobile::KeyboardType;
use ox_host_web::{
    client::{self, PairedClient},
    relay::{Choice, Edit, Status},
};
use std::io;

struct OwnRelayForm {
    url: Entity<InputState>,
    gate: Entity<InputState>,
    token: Entity<InputState>,
    _subscriptions: Vec<Subscription>,
}

#[derive(Default)]
pub(super) struct State {
    current: Option<Status>,
    error: Option<String>,
    generation: u64,
    request: Option<Task<()>>,
    own_form: Option<OwnRelayForm>,
}

impl State {
    pub(super) fn cancel(&mut self) {
        if self.own_form.take().is_some() {
            gpui_mobile::hide_keyboard();
        }
        *self = Self {
            generation: self.generation.wrapping_add(1),
            ..Self::default()
        };
    }
}

enum RelayRequest {
    Read,
    Choice(Choice),
    Edit(Edit),
}

fn request_body(req: &RelayRequest) -> serde_json::Value {
    match req {
        RelayRequest::Read => serde_json::json!({"action": "host_relay"}),
        RelayRequest::Choice(choice) => {
            serde_json::json!({"action": "host_relay", "choice": choice})
        }
        RelayRequest::Edit(edit) => serde_json::json!({"action": "host_relay", "edit": edit}),
    }
}

async fn request(client: PairedClient, req: RelayRequest) -> io::Result<Status> {
    let reply = client.settings(request_body(&req)).await?;
    if let Some(error) = reply.get("error").and_then(serde_json::Value::as_str) {
        return Err(io::Error::other(error.to_owned()));
    }
    serde_json::from_value(reply).map_err(io::Error::other)
}

pub(super) fn read(app: &mut Mobile, window: &mut Window, cx: &mut Context<Mobile>) {
    send(app, RelayRequest::Read, window, cx);
}

fn send(app: &mut Mobile, req: RelayRequest, window: &mut Window, cx: &mut Context<Mobile>) {
    let state = &mut app.host_connection.relay;
    let Some(client) = app.client.clone().filter(|_| state.request.is_none()) else {
        return;
    };
    let pairing = client.local_pairing_id().to_owned();
    let generation = state.generation;
    let saving_own = matches!(req, RelayRequest::Edit(_));
    state.error = None;
    let task =
        cx.background_spawn(async move { client::runtime()?.block_on(request(client, req)) });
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
                Ok(status) => {
                    if saving_own && state.own_form.take().is_some() {
                        gpui_mobile::hide_keyboard();
                    }
                    state.current = Some(status);
                }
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
        Choice::Own => "Use your own iroh relay URL, gate origin, and operator token.",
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
        let current_url = current.url.clone().unwrap_or_default();
        let current_gate = current.gate.clone().unwrap_or_default();
        section = section
            .children(Choice::ALL.into_iter().enumerate().map(|(index, choice)| {
                let selected =
                    chosen == choice || (choice == Choice::Own && state.own_form.is_some());
                let url_seed = current_url.clone();
                let gate_seed = current_gate.clone();
                arcade::tappable_card(("host-relay", index), palette, selected)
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
                    .on_click(cx.listener(move |app, _, window, cx| {
                        if app.host_connection.relay.generation != generation
                            || app.host_connection.relay.request.is_some()
                        {
                            return;
                        }
                        arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                        if choice == Choice::Own {
                            if app.host_connection.relay.own_form.is_none() {
                                let url = cx.new(|cx| {
                                    InputState::new(window, cx)
                                        .placeholder("https://relay.example.com")
                                        .default_value(url_seed.clone())
                                });
                                let gate = cx.new(|cx| {
                                    InputState::new(window, cx)
                                        .placeholder("Gate origin (defaults to relay URL)")
                                        .default_value(gate_seed.clone())
                                });
                                let token = cx.new(|cx| {
                                    InputState::new(window, cx)
                                        .placeholder("Relay operator token")
                                        .masked(true)
                                });
                                let subscriptions = vec![
                                    cx.subscribe_in(&url, window, |_, _, event, window, cx| {
                                        keyboard_for(KeyboardType::URL, event, window, cx)
                                    }),
                                    cx.subscribe_in(&gate, window, |_, _, event, window, cx| {
                                        keyboard_for(KeyboardType::URL, event, window, cx)
                                    }),
                                    cx.subscribe_in(&token, window, |_, _, event, window, cx| {
                                        keyboard(event, window, cx)
                                    }),
                                ];
                                app.host_connection.relay.own_form = Some(OwnRelayForm {
                                    url,
                                    gate,
                                    token,
                                    _subscriptions: subscriptions,
                                });
                                cx.notify();
                            }
                            return;
                        }
                        if app.host_connection.relay.own_form.take().is_some() {
                            gpui_mobile::hide_keyboard();
                        }
                        if chosen != choice {
                            send(app, RelayRequest::Choice(choice), window, cx);
                        } else {
                            cx.notify();
                        }
                    }))
            }))
            .when_some(state.own_form.as_ref(), |view, form| {
                let url = form.url.clone();
                let gate = form.gate.clone();
                let token = form.token.clone();
                let url_focus = url.read(cx).focus_handle(cx);
                let gate_focus = gate.read(cx).focus_handle(cx);
                let token_focus = token.read(cx).focus_handle(cx);
                view.child(
                    arcade::card(palette)
                        .child(arcade::eyebrow(palette, Tone::Accent, "OWN RELAY", cx))
                        .child(keyboard_on_tap(
                            Input::new(&url)
                                .min_h(px(arcade::TOUCH_TARGET))
                                .disabled(busy),
                            url_focus,
                        ))
                        .child(keyboard_on_tap(
                            Input::new(&gate)
                                .min_h(px(arcade::TOUCH_TARGET))
                                .disabled(busy),
                            gate_focus,
                        ))
                        .child(keyboard_on_tap(
                            Input::new(&token)
                                .min_h(px(arcade::TOUCH_TARGET))
                                .disabled(busy),
                            token_focus,
                        ))
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .gap_2()
                                .child(
                                    arcade::primary_keycap(
                                        button("save-own-relay", "Save own relay"),
                                        palette,
                                    )
                                    .flex_1()
                                    .disabled(busy)
                                    .on_click(cx.listener(
                                        move |app, _, window, cx| {
                                            let url_val = url.read(cx).value().trim().to_owned();
                                            let gate_val = gate.read(cx).value().trim().to_owned();
                                            let token_val =
                                                token.read(cx).value().trim().to_owned();
                                            if url_val.is_empty() || token_val.is_empty() {
                                                app.host_connection.relay.error = Some(
                                                "Enter both the relay URL and its operator token."
                                                    .into(),
                                            );
                                                cx.notify();
                                                return;
                                            }
                                            let gate_resolved = if gate_val.is_empty() {
                                                url_val.clone()
                                            } else {
                                                gate_val
                                            };
                                            arcade::haptics::trigger(
                                                arcade::haptics::Haptic::Medium,
                                            );
                                            send(
                                                app,
                                                RelayRequest::Edit(Edit::Set {
                                                    url: url_val,
                                                    gate: gate_resolved,
                                                    token: token_val,
                                                }),
                                                window,
                                                cx,
                                            );
                                        },
                                    )),
                                )
                                .child(
                                    button("cancel-own-relay", "Cancel")
                                        .disabled(busy)
                                        .on_click(cx.listener(|app, _, _, cx| {
                                            if app.host_connection.relay.own_form.take().is_some() {
                                                gpui_mobile::hide_keyboard();
                                            }
                                            cx.notify();
                                        })),
                                ),
                        ),
                )
            })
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
