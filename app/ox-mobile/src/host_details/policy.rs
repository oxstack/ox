use crate::{
    arcade::{self, Palette, Tone},
    mobile::{Mobile, button, column},
};
use gpui::{
    AppContext as _, Context, IntoElement, ParentElement as _, Styled as _, Task, Window, div,
    prelude::FluentBuilder as _, rgb,
};
use gpui_component::{Disableable as _, Selectable as _};
use ox_desk_core::host_policy::HostPolicy;
use ox_host_web::client::{self, PairedClient};
use serde::Deserialize;
use std::io;

#[derive(Default)]
pub(super) struct State {
    current: Option<HostPolicy>,
    selected: Option<HostPolicy>,
    error: Option<String>,
    saved: bool,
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

    fn edit(&self) -> Option<(HostPolicy, HostPolicy)> {
        let before = self.current?;
        let selected = self.selected?;
        (before != selected && self.request.is_none()).then_some((before, selected))
    }
}

#[derive(Deserialize)]
struct Reply {
    policy: HostPolicy,
}

async fn request(
    client: PairedClient,
    edit: Option<(HostPolicy, HostPolicy)>,
) -> io::Result<HostPolicy> {
    let request = match edit {
        Some((before, set)) => serde_json::json!({
            "action": "host_mode_policy", "before": before, "set": set,
        }),
        None => serde_json::json!({"action": "host_mode_policy"}),
    };
    let reply: Reply = serde_json::from_value(client.settings(request).await?)?;
    Ok(reply.policy)
}

pub(super) fn read(app: &mut Mobile, window: &mut Window, cx: &mut Context<Mobile>) {
    send(app, None, window, cx);
}

fn send(
    app: &mut Mobile,
    edit: Option<(HostPolicy, HostPolicy)>,
    window: &mut Window,
    cx: &mut Context<Mobile>,
) {
    let state = &mut app.details.policy;
    let Some(client) = app.client.clone().filter(|_| state.request.is_none()) else {
        return;
    };
    let pairing = client.local_pairing_id().to_owned();
    let generation = state.generation;
    state.error = None;
    state.saved = false;
    let task =
        cx.background_spawn(async move { client::runtime()?.block_on(request(client, edit)) });
    state.request = Some(cx.spawn_in(window, async move |view, cx| {
        let result = task.await;
        let _ = view.update_in(cx, |app, _, cx| {
            let state = &mut app.details.policy;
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
                Ok(policy) => {
                    state.current = Some(policy);
                    state.selected = Some(policy);
                    state.saved = edit.is_some();
                }
                Err(error) => {
                    state.current = None;
                    state.selected = None;
                    state.error = Some(if error.kind() == io::ErrorKind::AlreadyExists {
                        "This host's starting permissions changed. Refresh and choose again.".into()
                    } else if edit.is_some() && error.kind() == io::ErrorKind::InvalidInput {
                        "The host refused the change. Update OX on the host and try again.".into()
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
    let state = &app.details.policy;
    let busy = state.request.is_some();
    let generation = state.generation;
    let edit = state.edit();
    let pairing = app
        .client
        .as_ref()
        .map(|client| client.local_pairing_id().to_owned());
    let mut card = arcade::card(palette).child(
        div()
            .text_sm()
            .text_color(rgb(palette.muted))
            .child("Applies to new sessions opened from paired devices."),
    );
    if let Some(current) = state.current {
        let is_yolo = current == HostPolicy::AlwaysYolo;
        card = card
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(arcade::eyebrow(palette, Tone::Muted, "ON THIS HOST", cx))
                    .child(arcade::status_pill(
                        palette,
                        if is_yolo { Tone::Warning } else { Tone::Accent },
                        current.label().to_uppercase(),
                        cx,
                    )),
            )
            .child(
                div().flex().flex_wrap().gap_2().children(
                    HostPolicy::ALL
                        .into_iter()
                        .enumerate()
                        .map(|(index, choice)| {
                            button(("host-start-mode", index), choice.label())
                                .selected(state.selected == Some(choice))
                                .disabled(busy)
                                .on_click(cx.listener(move |app, _, _, cx| {
                                    let state = &mut app.details.policy;
                                    if state.generation == generation
                                        && state.current == Some(current)
                                        && state.request.is_none()
                                    {
                                        arcade::haptics::trigger(
                                            if choice == HostPolicy::AlwaysYolo {
                                                arcade::haptics::Haptic::Warning
                                            } else {
                                                arcade::haptics::Haptic::Light
                                            },
                                        );
                                        state.selected = Some(choice);
                                        state.saved = false;
                                        cx.notify();
                                    }
                                }))
                        }),
                ),
            )
            .when(state.selected == Some(HostPolicy::AlwaysYolo), |view| {
                view.child(arcade::banner(
                    palette,
                    Tone::Warning,
                    "ALWAYS YOLO",
                    "Always YOLO starts new sessions without permission prompts.",
                    cx,
                ))
            })
            .when(
                state.selected == Some(HostPolicy::YoloAsksEveryTime),
                |view| {
                    view.child(
                        div()
                            .text_xs()
                            .text_color(rgb(palette.muted))
                            .child("A paired device must confirm each new entry into YOLO."),
                    )
                },
            )
            .child(
                button("save-host-start-mode", "Save starting permissions")
                    .w_full()
                    .disabled(edit.is_none() || pairing.is_none())
                    .on_click(cx.listener(move |app, _, window, cx| {
                        if let Some(edit) = edit
                            && app.details.policy.generation == generation
                            && app.details.policy.edit() == Some(edit)
                            && app.client.as_ref().map(PairedClient::local_pairing_id)
                                == pairing.as_deref()
                        {
                            arcade::haptics::trigger(arcade::haptics::Haptic::Success);
                            send(app, Some(edit), window, cx);
                        }
                    })),
            );
    }
    column()
        .child(super::section("Starting permissions", cx))
        .child(
            card.when(busy, |view| {
                view.child(arcade::banner(
                    palette,
                    Tone::Accent,
                    "CONTACTING HOST",
                    "Contacting host…",
                    cx,
                ))
            })
            .when(state.saved, |view| {
                view.child(arcade::banner_dismiss(
                    palette,
                    Tone::Success,
                    "SAVED",
                    "Saved on the host.",
                    "dismiss-host-policy-saved",
                    cx.listener(|app, _, _, cx| {
                        app.details.policy.saved = false;
                        cx.notify();
                    }),
                    cx,
                ))
            })
            .when_some(state.error.clone(), |view, error| {
                view.child(arcade::banner_dismiss(
                    palette,
                    Tone::Error,
                    "POLICY ERROR",
                    error,
                    "dismiss-host-policy-error",
                    cx.listener(|app, _, _, cx| {
                        app.details.policy.error = None;
                        cx.notify();
                    }),
                    cx,
                ))
            })
            .child(
                button("refresh-host-start-mode", "Refresh starting permissions")
                    .w_full()
                    .disabled(busy)
                    .on_click(cx.listener(|app, _, window, cx| {
                        arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                        read(app, window, cx);
                    })),
            ),
        )
}
