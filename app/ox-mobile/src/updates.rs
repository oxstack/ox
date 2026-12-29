//! Host update controls for the phone.
//!
//! The screen reads and changes the same signed `host_update` settings action
//! as the web settings page (`app/ox-host-web/assets/settings.js`). The
//! phone never downloads or replaces anything itself: the host decides whether
//! it is managed, when it is idle enough to update, and how to switch the
//! installed package. Every reply is the host's own `Status`, so what the
//! screen shows is what the host now holds, not what the phone asked for.
use crate::{
    arcade::{self, Palette, Tone},
    mobile::{Mobile, button, scroll},
};
use gpui::{
    AppContext as _, Context, IntoElement, ParentElement as _, Styled as _, Subscription, Task,
    Window, div, prelude::FluentBuilder as _, rgb,
};
use gpui_component::{ActiveTheme as _, Disableable as _, Selectable as _};
use ox_host_web::{
    client::{self, PairedClient},
    host_updates::{self, Channel, Command, Mode, Status},
};
use std::{io, time::Duration};

const POLL_INTERVAL: Duration = Duration::from_secs(3);
const MAX_POLL_INTERVAL: Duration = Duration::from_secs(30);
const MAX_POLL_FAILURES: u32 = 8;

fn status_in_progress(status: &Status) -> bool {
    status.scheduled
        || status.message.starts_with("Checking")
        || status.message.starts_with("Waiting")
        || status.message.starts_with("Installing")
        || status.message.starts_with("Restarting")
        || status.message.starts_with("Update scheduled")
}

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
    poll_failures: u32,
    request: Option<Task<()>>,
    poll: Option<Task<()>>,
    /// Waits passively for foreground reactivation when backgrounded during an
    /// active update, avoiding radio wakeups while the app is inactive.
    resume: Option<Subscription>,
}

impl Updates {
    /// Whether a reply is still out, for the row on Settings.
    pub(crate) fn reading(&self) -> bool {
        self.request.is_some()
    }

    /// Stop waiting for a reply. The next load starts from the host again.
    pub(crate) fn cancel(&mut self) {
        self.request = None;
        self.poll = None;
        self.resume = None;
        self.busy = false;
        self.poll_failures = 0;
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

fn defer_poll_until_active(app: &mut Mobile, window: &mut Window, cx: &mut Context<Mobile>) {
    app.updates.poll = None;
    let origin = app.origin.clone();
    let generation = app.updates.generation;
    app.updates.resume = Some(
        cx.observe_window_activation(window, move |app, window, cx| {
            if !window.is_window_active() {
                return;
            }
            app.updates.resume = None;
            if app.origin == origin && app.updates.generation == generation && !app.updates.busy {
                refresh(app, window, cx);
            }
        }),
    );
}

fn schedule_poll(app: &mut Mobile, window: &mut Window, cx: &mut Context<Mobile>) {
    let Some(client) = app.client.clone() else {
        app.updates.poll = None;
        app.updates.resume = None;
        return;
    };
    if !window.is_window_active() {
        defer_poll_until_active(app, window, cx);
        return;
    }
    app.updates.resume = None;
    let origin = app.origin.clone();
    let generation = app.updates.generation;
    let delay = POLL_INTERVAL
        .saturating_mul(1u32 << app.updates.poll_failures.min(4))
        .min(MAX_POLL_INTERVAL);
    app.updates.poll = Some(cx.spawn_in(window, async move |view, cx| {
        cx.background_executor().timer(delay).await;
        let active = view
            .update_in(cx, |app, window, cx| {
                if app.origin != origin || app.updates.generation != generation || app.updates.busy
                {
                    return false;
                }
                if !window.is_window_active() {
                    defer_poll_until_active(app, window, cx);
                    return false;
                }
                true
            })
            .unwrap_or(false);
        if !active {
            return;
        }
        let result = cx
            .background_spawn(
                async move { client::runtime()?.block_on(send(client, Command::Status)) },
            )
            .await;
        let _ = view.update_in(cx, |app, window, cx| {
            if app.origin != origin || app.updates.generation != generation || app.updates.busy {
                return;
            }
            match result {
                Ok(status) => {
                    app.updates.poll_failures = 0;
                    let keep_polling = status_in_progress(&status);
                    app.updates.status = Some(status);
                    app.updates.load_error = None;
                    if keep_polling {
                        schedule_poll(app, window, cx);
                    } else {
                        app.updates.poll = None;
                    }
                    cx.notify();
                }
                Err(error) => {
                    // During an in-place host restart the connection drops briefly;
                    // back off up to `MAX_POLL_FAILURES` before surfacing a retryable error.
                    app.updates.poll_failures = app.updates.poll_failures.saturating_add(1);
                    if app.updates.status.as_ref().is_some_and(status_in_progress)
                        && app.updates.poll_failures < MAX_POLL_FAILURES
                    {
                        schedule_poll(app, window, cx);
                    } else {
                        app.updates.poll = None;
                        if app.updates.status.as_ref().is_some_and(status_in_progress) {
                            app.updates.load_error = Some(error.to_string());
                            cx.notify();
                        }
                    }
                }
            }
        });
    }));
}

/// Send one command to this host. A request already in flight owns the screen
/// until its reply lands, so a second tap cannot race it.
fn perform(app: &mut Mobile, window: &mut Window, cx: &mut Context<Mobile>, command: Command) {
    let Some(client) = app.client.clone().filter(|_| !app.updates.busy) else {
        return;
    };
    app.updates.poll = None;
    app.updates.resume = None;
    app.updates.poll_failures = 0;
    app.updates.busy = true;
    app.updates.load_error = None;
    app.clear_error();
    let origin = app.origin.clone();
    let generation = app.updates.generation;
    let task =
        cx.background_spawn(async move { client::runtime()?.block_on(send(client, command)) });
    app.updates.request = Some(cx.spawn_in(window, async move |view, cx| {
        let result = task.await;
        let _ = view.update_in(cx, |app, window, cx| {
            // The host was re-paired, or the screen was left, while this
            // request was out. Its answer describes something else now.
            if app.origin != origin || app.updates.generation != generation {
                return;
            }
            app.updates.busy = false;
            app.updates.request = None;
            match result {
                Ok(status) => {
                    let keep_polling = status_in_progress(&status);
                    app.updates.status = Some(status);
                    app.updates.load_error = None;
                    if keep_polling {
                        schedule_poll(app, window, cx);
                    }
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

/// Read the installed version for the Settings row. Unlike [`refresh`], it
/// starts no polling, and a host that cannot answer leaves the last status.
pub(crate) fn read_quietly(app: &mut Mobile, window: &mut Window, cx: &mut Context<Mobile>) {
    let Some(client) = app.client.clone().filter(|_| !app.updates.busy) else {
        return;
    };
    let origin = app.origin.clone();
    let generation = app.updates.generation;
    let task =
        cx.background_spawn(
            async move { client::runtime()?.block_on(send(client, Command::Status)) },
        );
    app.updates.request = Some(cx.spawn_in(window, async move |view, cx| {
        let result = task.await;
        let _ = view.update_in(cx, |app, _, cx| {
            if app.origin != origin || app.updates.generation != generation {
                return;
            }
            app.updates.request = None;
            if let Ok(status) = result {
                app.updates.status = Some(status);
            }
            cx.notify();
        });
    }));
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
    let palette = Palette::get(cx);
    let busy = app.updates.busy;
    let load_error = app.updates.load_error.clone();
    let failed = load_error.is_some();
    let status = app.updates.status.clone();
    scroll("host-updates")
        .when(!failed, |view| {
            view.child(
                button(
                    "refresh-host-updates",
                    if busy {
                        "Refreshing…"
                    } else {
                        "Refresh status"
                    },
                )
                .w_full()
                .disabled(busy)
                .on_click(cx.listener(|app, _, window, cx| {
                    arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                    refresh(app, window, cx);
                })),
            )
        })
        .when_some(load_error, |view, error| {
            view.child(arcade::banner_dismiss(
                palette,
                Tone::Error,
                "ERROR",
                error,
                "dismiss-updates-error",
                cx.listener(|app, _, _, cx| {
                    app.updates.load_error = None;
                    cx.notify();
                }),
                cx,
            ))
            .child(
                arcade::primary_keycap(button("retry-host-updates", "Try again"), palette)
                    .w_full()
                    .disabled(busy)
                    .on_click(cx.listener(|app, _, window, cx| {
                        arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                        refresh(app, window, cx);
                    })),
            )
        })
        .when(status.is_none() && busy && !failed, |view| {
            view.child(arcade::banner(
                palette,
                Tone::Accent,
                "LOADING",
                "Checking update status on the host…",
                cx,
            ))
        })
        .when(status.is_none() && !busy && !failed, |view| {
            view.child(
                arcade::card(palette).child(
                    div()
                        .text_sm()
                        .text_color(rgb(palette.muted))
                        .child("No update status yet. Refresh to ask the host."),
                ),
            )
        })
        .when_some(status, |view, status| view.child(card(&status, busy, cx)))
}

/// One card built from the host's reply, mirroring the web settings page.
fn card(status: &Status, busy: bool, cx: &mut Context<Mobile>) -> gpui::Div {
    let palette = Palette::get(cx);
    let (pill_tone, pill_label) = if !status.managed {
        (Tone::Muted, "UNMANAGED")
    } else if status.scheduled {
        (Tone::Warning, "SCHEDULED")
    } else {
        (Tone::Success, "MANAGED")
    };
    let card = arcade::card(palette)
        .child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap_2()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .font_family(cx.theme().mono_font_family.clone())
                        .text_sm()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .child(status.installed.clone()),
                )
                .child(arcade::status_pill(palette, pill_tone, pill_label, cx)),
        )
        .child(div().text_sm().child(status.message.clone()));
    if !status.managed {
        // The host's message is its installation guidance. Say plainly that
        // there is nothing this screen can change.
        return card.child(
            div()
                .text_sm()
                .text_color(rgb(palette.muted))
                .child("Update controls are unavailable on an unmanaged installation. Install or update OX with install.sh --host or install.sh --desktop, then refresh."),
        );
    }
    // The host treats every mode change as a fresh decision: `SetMode` clears
    // a scheduled update. A tap on the option already stored must not send it.
    let current_mode = status.mode;
    let mut card = card.child(arcade::section_rule(palette, "UPDATE MODE", cx));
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
                        arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                        perform(app, window, cx, Command::SetMode { mode });
                    }
                })),
        );
    }
    let current_channel = status.channel;
    let channels = div().flex().flex_wrap().gap_2().children(
        [Channel::Stable, Channel::Dev]
            .into_iter()
            .enumerate()
            .map(|(index, channel)| {
                button(("update-channel", index), channel_label(channel))
                    .selected(status.channel == channel)
                    .disabled(busy)
                    .on_click(cx.listener(move |app, _, window, cx| {
                        if current_channel != channel {
                            arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                            perform(app, window, cx, Command::SetChannel { channel });
                        }
                    }))
            }),
    );
    let scheduled = status.scheduled;
    let schedule = if scheduled {
        Command::Cancel
    } else {
        Command::UpdateWhenIdle
    };
    let schedule_btn = if scheduled {
        button("update-when-idle", "Cancel scheduled update").w_full()
    } else {
        arcade::primary_keycap(button("update-when-idle", "Update when idle"), palette).w_full()
    };
    card.child(arcade::section_rule(palette, "RELEASE CHANNEL", cx))
        .child(channels)
        .when(scheduled, |card| {
            card.child(arcade::banner(
                palette,
                Tone::Warning,
                "SCHEDULED",
                "An update is scheduled for this host's next idle point.",
                cx,
            ))
        })
        .child(
            schedule_btn
                .disabled(busy)
                .on_click(cx.listener(move |app, _, window, cx| {
                    arcade::haptics::trigger(if scheduled {
                        arcade::haptics::Haptic::Light
                    } else {
                        arcade::haptics::Haptic::Medium
                    });
                    perform(app, window, cx, schedule);
                })),
        )
        .child(
            button("update-now", "Update now")
                .w_full()
                .disabled(busy)
                .on_click(cx.listener(|app, _, window, cx| {
                    arcade::haptics::trigger(arcade::haptics::Haptic::Warning);
                    perform(app, window, cx, Command::UpdateNow);
                })),
        )
}
