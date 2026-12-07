//! Background host (start at login / `ox host install`) controls for OX Mobile.
//!
//! Reads and toggles the same signed `host_service` setting as OX Desktop.
//! Disabling removes the login service and stops the active login service after
//! replying, matching `ox host uninstall`.
use crate::{
    arcade::{self, Palette, Tone},
    mobile::{Mobile, button, column},
};
use gpui::{
    AppContext as _, Context, IntoElement, ParentElement as _, Styled as _, Task, Window, div,
    prelude::FluentBuilder as _, px, rgb,
};
use gpui_component::{Disableable as _, Selectable as _, switch::Switch};
use ox_host_web::{
    client::{self, PairedClient},
    host_service::{self, Status},
};
use std::io;

#[derive(Default)]
pub(crate) struct State {
    current: Option<Status>,
    error: Option<String>,
    saved: bool,
    /// True when the host does not support `host_service` yet.
    unsupported: bool,
    generation: u64,
    request: Option<Task<()>>,
}

impl State {
    /// Drop everything for the previous host when switching or forgetting hosts.
    pub(crate) fn reset(&mut self) {
        *self = Self {
            generation: self.generation.wrapping_add(1),
            ..Self::default()
        };
    }

    /// Drop any in-flight request and transient banners when leaving Settings,
    /// while keeping the last known status cached so re-entering Settings does
    /// not flicker the Switch into a placeholder.
    pub(crate) fn leave(&mut self) {
        self.request = None;
        self.saved = false;
        self.error = None;
        self.generation = self.generation.wrapping_add(1);
    }

    pub(crate) fn needs_initial_read(&self) -> bool {
        self.current.is_none()
            && self.error.is_none()
            && !self.unsupported
            && self.request.is_none()
    }
}

async fn request(client: PairedClient, enabled: Option<bool>) -> io::Result<Status> {
    let reply = client.settings(host_service::request(enabled)).await?;
    serde_json::from_value(reply).map_err(io::Error::other)
}

pub(crate) fn read(app: &mut Mobile, window: &mut Window, cx: &mut Context<Mobile>) {
    send(app, None, window, cx);
}

pub(crate) fn read_if_needed(app: &mut Mobile, window: &mut Window, cx: &mut Context<Mobile>) {
    if app.details.service.needs_initial_read() {
        read(app, window, cx);
    }
}

/// Refresh in the background without blanking any cached status.
pub(crate) fn refresh_in_background(
    app: &mut Mobile,
    window: &mut Window,
    cx: &mut Context<Mobile>,
) {
    if !app.details.service.unsupported && app.details.service.request.is_none() {
        read(app, window, cx);
    }
}

pub(crate) fn set(app: &mut Mobile, enabled: bool, window: &mut Window, cx: &mut Context<Mobile>) {
    send(app, Some(enabled), window, cx);
}

fn send(app: &mut Mobile, enabled: Option<bool>, window: &mut Window, cx: &mut Context<Mobile>) {
    let state = &mut app.details.service;
    let Some(client) = app.client.clone().filter(|_| state.request.is_none()) else {
        return;
    };
    let pairing = client.local_pairing_id().to_owned();
    let generation = state.generation;
    state.error = None;
    state.saved = false;
    state.unsupported = false;
    let task =
        cx.background_spawn(async move { client::runtime()?.block_on(request(client, enabled)) });
    state.request = Some(cx.spawn_in(window, async move |view, cx| {
        let result = task.await;
        let _ = view.update_in(cx, |app, _, cx| {
            let state = &mut app.details.service;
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
                    state.current = Some(status);
                    state.saved = enabled.is_some();
                }
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::InvalidInput | io::ErrorKind::Unsupported
                    ) =>
                {
                    state.unsupported = true;
                }
                Err(error) => {
                    state.error = Some(error.to_string());
                }
            }
            cx.notify();
        });
    }));
    cx.notify();
}

fn status_badge(state: &State) -> (Tone, &'static str) {
    if state.request.is_some() {
        return if state.current.is_some() {
            (Tone::Accent, "SAVING")
        } else {
            (Tone::Muted, "CHECKING")
        };
    }
    if state.unsupported {
        return (Tone::Muted, "UPDATE HOST");
    }
    match &state.current {
        Some(status) if !status.managed => (Tone::Warning, "USER-MANAGED"),
        Some(status) if status.installed => (Tone::Success, "ON"),
        Some(_) => (Tone::Muted, "OFF"),
        None if state.error.is_some() => (Tone::Error, "ERROR"),
        None => (Tone::Muted, "UNKNOWN"),
    }
}

/// Quick one-tap switch in Settings → HOST & FLEET.
pub(crate) fn settings_card(app: &Mobile, cx: &mut Context<Mobile>) -> impl IntoElement {
    let palette = Palette::get(cx);
    let state = &app.details.service;
    let busy = state.request.is_some();
    let generation = state.generation;
    let connected = app.client.is_some();
    let (pill_tone, pill_label) = status_badge(state);
    let current = state.current.clone();
    let subtitle = if state.unsupported {
        "Update OX on this host to enable or disable the login service from your phone.".to_owned()
    } else if let Some(status) = &current {
        status.summary()
    } else if busy {
        "Checking whether this host starts automatically at login…".to_owned()
    } else {
        "Keep this host and its workers reachable at login without OX Desktop open.".to_owned()
    };

    let mut card = arcade::card(palette);
    let header = if let Some(status) = current.as_ref().filter(|s| s.managed) {
        let installed = status.installed;
        let enabled = connected && !busy;
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap_2()
            .min_h(px(arcade::TOUCH_TARGET))
            .child(
                Switch::new("settings-host-service")
                    .label("Background host (start at login)")
                    .checked(installed)
                    .disabled(!enabled)
                    .on_change(cx.listener(move |app, next: &bool, window, cx| {
                        if app.details.service.generation == generation
                            && app.details.service.request.is_none()
                        {
                            arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                            set(app, *next, window, cx);
                        }
                    })),
            )
            .child(arcade::status_pill(palette, pill_tone, pill_label, cx))
    } else {
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap_2()
            .min_h(px(arcade::TOUCH_TARGET))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(rgb(palette.fg))
                    .child("Background host (start at login)"),
            )
            .child(arcade::status_pill(palette, pill_tone, pill_label, cx))
    };

    card = card.child(header).child(
        div()
            .text_xs()
            .text_color(rgb(palette.muted))
            .child(subtitle),
    );
    if let Some(error) = state.error.clone() {
        card = card
            .child(arcade::banner_dismiss(
                palette,
                Tone::Error,
                "SERVICE ERROR",
                error,
                "dismiss-settings-host-service-error",
                cx.listener(|app, _, _, cx| {
                    app.details.service.error = None;
                    cx.notify();
                }),
                cx,
            ))
            .child(
                button("settings-host-service-retry", "Retry")
                    .w_full()
                    .disabled(busy || !connected)
                    .on_click(cx.listener(|app, _, window, cx| {
                        arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                        read(app, window, cx);
                    })),
            );
    } else if current.is_none() && !busy && !state.unsupported && connected {
        card = card.child(
            button("settings-host-service-check", "Check status")
                .w_full()
                .on_click(cx.listener(|app, _, window, cx| {
                    arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                    read(app, window, cx);
                })),
        );
    } else if state.saved
        && let Some(status) = &current
    {
        card = card.child(arcade::banner_dismiss(
            palette,
            Tone::Success,
            "SAVED",
            if status.installed {
                "Background host enabled for login startup."
            } else if status.stopping {
                "Background host disabled and login service stopping. Reopen OX Desktop or run ox host install to bring it back."
            } else {
                "Background host disabled. It will start on demand when OX Desktop opens."
            },
            "dismiss-settings-host-service-saved",
            cx.listener(|app, _, _, cx| {
                app.details.service.saved = false;
                cx.notify();
            }),
            cx,
        ));
    }
    card
}

/// Full section inside Host details, alongside Starting permissions.
pub(super) fn controls(app: &Mobile, cx: &mut Context<Mobile>) -> impl IntoElement {
    let palette = Palette::get(cx);
    let state = &app.details.service;
    let busy = state.request.is_some();
    let generation = state.generation;
    let (pill_tone, pill_label) = status_badge(state);
    let mut card = arcade::card(palette).child(
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap_2()
            .child(arcade::eyebrow(palette, Tone::Muted, "ON THIS HOST", cx))
            .child(arcade::status_pill(palette, pill_tone, pill_label, cx)),
    );
    if state.unsupported {
        card = card.child(
            div()
                .text_sm()
                .text_color(rgb(palette.muted))
                .child("Update OX on this host to enable or disable the login service here."),
        );
    } else if let Some(current) = &state.current {
        let installed = current.installed;
        if current.managed {
            card = card.child(div().flex().flex_wrap().gap_2().children(
                [("On", true), ("Off", false)].into_iter().enumerate().map(
                    |(index, (label, target))| {
                        button(("host-login-service", index), label)
                            .selected(installed == target)
                            .disabled(busy)
                            .on_click(cx.listener(move |app, _, window, cx| {
                                if app.details.service.generation == generation
                                    && app.details.service.request.is_none()
                                    && installed != target
                                {
                                    arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                                    set(app, target, window, cx);
                                }
                            }))
                    },
                ),
            ));
        }
        card = card.child(
            div()
                .text_sm()
                .text_color(rgb(palette.muted))
                .child(current.summary()),
        );
    } else if !busy {
        card = card.child(
            div()
                .text_sm()
                .text_color(rgb(palette.muted))
                .child("Keep this host running at login so mobile and remote workers can reach it without OX Desktop open."),
        );
    }
    column().child(super::section("Background host", cx)).child(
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
                "Updated on the host.",
                "dismiss-host-service-saved",
                cx.listener(|app, _, _, cx| {
                    app.details.service.saved = false;
                    cx.notify();
                }),
                cx,
            ))
        })
        .when_some(state.error.clone(), |view, error| {
            view.child(arcade::banner_dismiss(
                palette,
                Tone::Error,
                "SERVICE ERROR",
                error,
                "dismiss-host-service-error",
                cx.listener(|app, _, _, cx| {
                    app.details.service.error = None;
                    cx.notify();
                }),
                cx,
            ))
        })
        .child(
            button("refresh-host-service", "Refresh background host")
                .w_full()
                .disabled(busy)
                .on_click(cx.listener(|app, _, window, cx| {
                    arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                    read(app, window, cx);
                })),
        ),
    )
}
