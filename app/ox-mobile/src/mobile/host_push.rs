//! Host-wide push service configuration on Settings: turn push alerts on or off
//! for the paired host, set a custom HTTPS push relay origin, or switch back to
//! the built-in OX push service.

use super::{Mobile, button, column, keyboard_for};
use crate::{
    alert_settings,
    arcade::{self, Palette, Tone},
    keyboard_on_tap,
};
use gpui::{
    AnyElement, AppContext as _, Context, Entity, Focusable as _, IntoElement, ParentElement as _,
    Styled as _, Subscription, Task, Window, div, prelude::FluentBuilder as _, px, rgb,
};
use gpui_component::{
    Disableable as _, Selectable as _,
    input::{Input, InputState},
};
use gpui_mobile::KeyboardType;
use ox_host_web::push_service::{self, PushService};

pub(super) struct HostPush {
    current: Option<PushService>,
    origin_input: Entity<InputState>,
    editing_origin: bool,
    busy: bool,
    saved: bool,
    error: Option<String>,
    _request: Option<Task<()>>,
    generation: u64,
    _subscription: Subscription,
}

impl HostPush {
    pub(super) fn new(window: &mut Window, cx: &mut Context<Mobile>) -> Self {
        let origin_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("https://push.example"));
        let subscription = cx.subscribe_in(&origin_input, window, |_, _, event, window, cx| {
            keyboard_for(KeyboardType::URL, event, window, cx);
            cx.notify();
        });
        Self {
            current: None,
            origin_input,
            editing_origin: false,
            busy: false,
            saved: false,
            error: None,
            _request: None,
            generation: 0,
            _subscription: subscription,
        }
    }

    pub(super) fn reset(&mut self, window: &mut Window, cx: &mut Context<Mobile>) {
        self.current = None;
        self.editing_origin = false;
        self.busy = false;
        self.saved = false;
        self.error = None;
        self._request = None;
        self.generation = self.generation.wrapping_add(1);
        self.origin_input
            .update(cx, |input, cx| input.set_value("", window, cx));
    }
}

impl Mobile {
    pub(super) fn refresh_host_push(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            return;
        };
        if self.host_push.busy {
            return;
        }
        let binding = client.local_pairing_id().to_owned();
        let epoch = self.pairing_epoch;
        let generation = self.host_push.generation;
        self.host_push.busy = true;
        self.host_push.error = None;
        let task = cx.background_spawn(async move { alert_settings::read_host_push(&client) });
        self.host_push._request = Some(cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |app, window, cx| {
                if app.pairing_epoch != epoch
                    || app.host_push.generation != generation
                    || app
                        .client
                        .as_ref()
                        .is_none_or(|client| client.local_pairing_id() != binding)
                {
                    return;
                }
                app.host_push.busy = false;
                app.host_push._request = None;
                match result {
                    Ok(service) => {
                        let origin = service.origin.clone();
                        app.host_push.current = Some(service);
                        if !app.host_push.editing_origin {
                            app.host_push.origin_input.update(cx, |input, cx| {
                                input.set_value(origin, window, cx);
                            });
                        }
                    }
                    Err(error) => {
                        app.host_push.error = Some(error.to_string());
                    }
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn apply_host_push_edit(
        &mut self,
        edit: push_service::Edit,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(client) = self.client.clone() else {
            return;
        };
        if self.host_push.busy {
            return;
        }
        let binding = client.local_pairing_id().to_owned();
        let epoch = self.pairing_epoch;
        let generation = self.host_push.generation;
        self.host_push.busy = true;
        self.host_push.saved = false;
        self.host_push.error = None;
        window.blur(cx);
        let task =
            cx.background_spawn(async move { alert_settings::edit_host_push(&client, edit) });
        self.host_push._request = Some(cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |app, window, cx| {
                if app.pairing_epoch != epoch
                    || app.host_push.generation != generation
                    || app
                        .client
                        .as_ref()
                        .is_none_or(|client| client.local_pairing_id() != binding)
                {
                    return;
                }
                app.host_push.busy = false;
                app.host_push._request = None;
                match result {
                    Ok(service) => {
                        let origin = service.origin.clone();
                        app.host_push.current = Some(service);
                        app.host_push.editing_origin = false;
                        app.host_push.saved = true;
                        app.host_push.error = None;
                        app.host_push.origin_input.update(cx, |input, cx| {
                            input.set_value(origin, window, cx);
                        });
                        #[cfg(target_os = "ios")]
                        app.check_alerts(window, cx);
                        #[cfg(all(target_os = "android", feature = "android-fcm"))]
                        app.check_android_alerts(window, cx);
                    }
                    Err(error) => {
                        app.host_push.error = Some(error.to_string());
                    }
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    pub(super) fn host_push_service_controls(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        self.client.as_ref()?;
        let p = Palette::get(cx);
        let state = &self.host_push;
        let busy = state.busy;
        let (pill_tone, pill_label) = if busy {
            (Tone::Accent, "SYNCING")
        } else if state.error.is_some() {
            (Tone::Error, "ERROR")
        } else if let Some(service) = &state.current {
            if service.enabled {
                (Tone::Success, "ON")
            } else {
                (Tone::Muted, "OFF")
            }
        } else {
            (Tone::Muted, "HOST")
        };

        let mut card = arcade::card(p)
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(arcade::eyebrow(p, Tone::Accent, "HOST PUSH SERVICE", cx))
                    .child(arcade::status_pill(p, pill_tone, pill_label, cx)),
            )
            .child(
                div()
                    .text_sm()
                    .text_color(rgb(p.muted))
                    .child("Whether this host sends push alerts and which relay it uses. Applies to every paired phone."),
            );
        if cfg!(all(target_os = "android", not(feature = "android-fcm"))) {
            card = card.child(div().text_sm().text_color(rgb(p.fg)).child(
                "This Android version cannot receive alerts yet. Activity lists sessions waiting for you.",
            ));
        }

        if let Some(service) = state.current.clone() {
            let on_service = service.clone();
            let off_service = service.clone();
            let origin_service = service.clone();
            let built_in_edit = alert_settings::use_built_in_edit(service.clone());
            let mut mode_row = div().flex().flex_wrap().gap_2();
            for (index, (label, enabled, snapshot)) in
                [("On", true, on_service), ("Off", false, off_service)]
                    .into_iter()
                    .enumerate()
            {
                mode_row = mode_row.child(
                    button(("host-push-enabled", index), label)
                        .selected(service.enabled == enabled)
                        .disabled(busy)
                        .on_click(cx.listener(move |app, _, window, cx| {
                            if let Some(edit) =
                                alert_settings::set_enabled_edit(snapshot.clone(), enabled)
                            {
                                arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                                app.apply_host_push_edit(edit, window, cx);
                            }
                        })),
                );
            }
            mode_row = mode_row.child(
                button(
                    "host-push-custom-relay-toggle",
                    if state.editing_origin {
                        "Hide custom relay"
                    } else {
                        "Custom relay…"
                    },
                )
                .disabled(busy)
                .on_click(cx.listener(|app, _, window, cx| {
                    arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                    app.host_push.editing_origin = !app.host_push.editing_origin;
                    app.host_push.error = None;
                    if app.host_push.editing_origin
                        && let Some(current) = app.host_push.current.as_ref()
                    {
                        let origin = current.origin.clone();
                        app.host_push
                            .origin_input
                            .update(cx, |input, cx| input.set_value(origin, window, cx));
                    }
                    cx.notify();
                })),
            );
            if let Some(reset_edit) = built_in_edit {
                mode_row = mode_row.child(
                    button("host-push-built-in", "Use built-in service")
                        .disabled(busy)
                        .on_click(cx.listener(move |app, _, window, cx| {
                            arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                            app.apply_host_push_edit(reset_edit.clone(), window, cx);
                        })),
                );
            }

            card = card
                .child(mode_row)
                .child(div().text_xs().text_color(rgb(p.muted)).child(format!(
                    "Service: {}",
                    alert_settings::push_service_summary(&service)
                )))
                .when(state.editing_origin, |card| {
                    let focus = state.origin_input.read(cx).focus_handle(cx);
                    card.child(
                        column()
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(rgb(p.muted))
                                    .child("Custom push relay origin (HTTPS)"),
                            )
                            .child(keyboard_on_tap(
                                Input::new(&state.origin_input)
                                    .min_h(px(arcade::TOUCH_TARGET))
                                    .disabled(busy),
                                focus,
                            ))
                            .child(
                                button("host-push-save-origin", "Save relay origin")
                                    .w_full()
                                    .disabled(busy)
                                    .on_click(cx.listener(move |app, _, window, cx| {
                                        let raw =
                                            app.host_push.origin_input.read(cx).value().to_string();
                                        match alert_settings::set_origin_edit(
                                            origin_service.clone(),
                                            &raw,
                                        ) {
                                            Ok(Some(edit)) => {
                                                arcade::haptics::trigger(
                                                    arcade::haptics::Haptic::Success,
                                                );
                                                app.apply_host_push_edit(edit, window, cx);
                                            }
                                            Ok(None) => {
                                                app.host_push.editing_origin = false;
                                                app.host_push.error = None;
                                                cx.notify();
                                            }
                                            Err(error) => {
                                                app.host_push.error = Some(error);
                                                cx.notify();
                                            }
                                        }
                                    })),
                            ),
                    )
                });
        } else {
            card = card.child(
                button(
                    "host-push-load",
                    if busy {
                        "Loading…"
                    } else {
                        "Configure host push"
                    },
                )
                .w_full()
                .disabled(busy)
                .on_click(cx.listener(|app, _, window, cx| {
                    arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                    app.refresh_host_push(window, cx);
                })),
            );
        }

        if state.saved && state.error.is_none() {
            card = card.child(arcade::banner_dismiss(
                p,
                Tone::Success,
                "SAVED",
                "Host push service updated.",
                "dismiss-host-push-saved",
                cx.listener(|app, _, _, cx| {
                    app.host_push.saved = false;
                    cx.notify();
                }),
                cx,
            ));
        }
        if let Some(error) = state.error.clone() {
            card = card.child(arcade::banner_dismiss(
                p,
                Tone::Error,
                "PUSH SERVICE",
                error,
                "dismiss-host-push-error",
                cx.listener(|app, _, _, cx| {
                    app.host_push.error = None;
                    cx.notify();
                }),
                cx,
            ));
        }

        Some(card.into_any_element())
    }
}
