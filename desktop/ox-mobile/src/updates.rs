//! Host update controls for the phone.
//!
//! The screen reads and changes the same signed `host_update` settings action
//! as the web settings page (`desktop/ox-host-web/assets/settings.js`). The
//! phone never downloads or replaces anything itself: the host decides whether
//! it is managed, when it is idle enough to update, and how to switch the
//! installed package. Every reply is the host's own `Status`, so what the
//! screen shows is what the host now holds, not what the phone asked for.
use crate::mobile::{Mobile, button, column, scroll};
use gpui::{
    AppContext as _, Context, IntoElement, ParentElement as _, Styled as _, Task, Window, div,
    prelude::FluentBuilder as _,
};
use gpui_component::{
    ActiveTheme as _, Disableable as _, Selectable as _, button::ButtonVariants as _,
};
use ox_host_web::{
    client::{self, PairedClient},
    host_updates::{self, Channel, Command, Mode, Status},
};
use std::io;

#[derive(Default)]
pub(crate) struct Updates {
    /// The host's last reply. `None` until one request has succeeded.
    pub(crate) status: Option<Status>,
    pub(crate) busy: bool,
    /// Why the initial load failed. The screen offers a retry for it.
    pub(crate) load_error: Option<String>,
    /// Bumped when the paired host or this screen changes, so a reply that
    /// belongs to the previous one is dropped instead of shown.
    generation: u64,
    request: Option<Task<()>>,
}

impl Updates {
    /// Stop waiting for a reply. The next load starts from the host again.
    pub(crate) fn cancel(&mut self) {
        self.request = None;
        self.busy = false;
        self.generation = self.generation.wrapping_add(1);
    }

    /// Forget everything shown for the previous host.
    pub(crate) fn reset(&mut self) {
        self.cancel();
        self.status = None;
        self.load_error = None;
    }
}

async fn send(client: PairedClient, command: Command) -> io::Result<Status> {
    let reply = client.settings(host_updates::request(command)).await?;
    serde_json::from_value(reply).map_err(io::Error::other)
}

pub(crate) fn refresh(app: &mut Mobile, window: &mut Window, cx: &mut Context<Mobile>) {
    perform(app, window, cx, Command::Status);
}

/// Send one command to this host. A request already in flight owns the screen
/// until its reply lands, so a second tap cannot race it.
fn perform(app: &mut Mobile, window: &mut Window, cx: &mut Context<Mobile>, command: Command) {
    let Some(client) = app.client.clone().filter(|_| !app.updates.busy) else {
        return;
    };
    app.updates.busy = true;
    app.updates.load_error = None;
    app.clear_error();
    let origin = app.origin.clone();
    let generation = app.updates.generation;
    let task =
        cx.background_spawn(async move { client::runtime()?.block_on(send(client, command)) });
    app.updates.request = Some(cx.spawn_in(window, async move |view, cx| {
        let result = task.await;
        let _ = view.update_in(cx, |app, _, cx| {
            // The host was re-paired, or the screen was left, while this
            // request was out. Its answer describes something else now.
            if app.origin != origin || app.updates.generation != generation {
                return;
            }
            app.updates.busy = false;
            match result {
                Ok(status) => {
                    app.updates.status = Some(status);
                    app.updates.load_error = None;
                }
                Err(error) if app.updates.status.is_none() => {
                    app.updates.load_error = Some(error.to_string());
                }
                Err(error) => app.failure(error, cx),
            }
            cx.notify();
        });
    }));
    cx.notify();
}

fn mode_label(mode: Mode) -> &'static str {
    match mode {
        Mode::Automatic => "Automatic when idle",
        Mode::Download => "Download only",
        Mode::Manual => "Manual",
    }
}

fn channel_label(channel: Channel) -> &'static str {
    match channel {
        Channel::Stable => "Stable",
        Channel::Dev => "Dev",
    }
}

pub(crate) fn screen(app: &Mobile, cx: &mut Context<Mobile>) -> impl IntoElement {
    let busy = app.updates.busy;
    let load_error = app.updates.load_error.clone();
    let failed = load_error.is_some();
    let status = app.updates.status.clone();
    scroll("host-updates")
        .child(
            button(
                "refresh-host-updates",
                if busy {
                    "Refreshing…"
                } else {
                    "Refresh status"
                },
            )
            .disabled(busy)
            .on_click(cx.listener(|app, _, window, cx| refresh(app, window, cx))),
        )
        .when_some(load_error, |view, error| {
            view.child(div().text_sm().text_color(cx.theme().danger).child(error))
                .child(
                    button("retry-host-updates", "Try again")
                        .primary()
                        .disabled(busy)
                        .on_click(cx.listener(|app, _, window, cx| refresh(app, window, cx))),
                )
        })
        .when(status.is_none() && !busy && !failed, |view| {
            view.child(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child("No update status yet. Refresh to ask the host."),
            )
        })
        .when_some(status, |view, status| view.child(card(&status, busy, cx)))
}

/// One card built from the host's reply, mirroring the web settings page.
fn card(status: &Status, busy: bool, cx: &mut Context<Mobile>) -> gpui::Div {
    let card = column()
        .p_2()
        .rounded_md()
        .bg(cx.theme().secondary)
        .child(
            div()
                .text_sm()
                .text_color(cx.theme().muted_foreground)
                .child(format!("Installed on this host: {}", status.installed)),
        )
        .child(div().text_sm().child(status.message.clone()));
    if !status.managed {
        // The host's message is its installation guidance. Say plainly that
        // there is nothing this screen can change.
        return card.child(
            div()
                .text_sm()
                .text_color(cx.theme().muted_foreground)
                .child("Update controls are unavailable on an unmanaged installation. Install or update OX with install.sh --host or install.sh --desktop, then refresh."),
        );
    }
    // The host treats every mode change as a fresh decision: `SetMode` clears
    // a scheduled update. A tap on the option already stored must not send it.
    let current_mode = status.mode;
    let mut card = card.child(section("Update mode", cx));
    for (index, mode) in [Mode::Automatic, Mode::Download, Mode::Manual]
        .into_iter()
        .enumerate()
    {
        card = card.child(
            button(("update-mode", index), mode_label(mode))
                .selected(status.mode == mode)
                .disabled(busy)
                .on_click(cx.listener(move |app, _, window, cx| {
                    if current_mode != mode {
                        perform(app, window, cx, Command::SetMode { mode });
                    }
                })),
        );
    }
    let current_channel = status.channel;
    let channels =
        div()
            .flex()
            .gap_2()
            .children([Channel::Stable, Channel::Dev].into_iter().enumerate().map(
                |(index, channel)| {
                    button(("update-channel", index), channel_label(channel))
                        .selected(status.channel == channel)
                        .disabled(busy)
                        .on_click(cx.listener(move |app, _, window, cx| {
                            if current_channel != channel {
                                perform(app, window, cx, Command::SetChannel { channel });
                            }
                        }))
                },
            ));
    let schedule = if status.scheduled {
        Command::Cancel
    } else {
        Command::UpdateWhenIdle
    };
    card.child(section("Release channel", cx))
        .child(channels)
        .when(status.scheduled, |card| {
            card.child(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child("An update is scheduled for this host's next idle point."),
            )
        })
        .child(
            button(
                "update-when-idle",
                if status.scheduled {
                    "Cancel scheduled update"
                } else {
                    "Update when idle"
                },
            )
            .disabled(busy)
            .on_click(cx.listener(move |app, _, window, cx| {
                perform(app, window, cx, schedule);
            })),
        )
}

fn section(title: &'static str, cx: &mut Context<Mobile>) -> gpui::Div {
    div()
        .mt_2()
        .text_sm()
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .text_color(cx.theme().muted_foreground)
        .child(title)
}
