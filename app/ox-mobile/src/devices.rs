//! Paired-device management for the phone.
use crate::{
    arcade::{self, Palette, Tone},
    keyboard_on_tap,
    mobile::{Mobile, button, column, keyboard, scroll},
    pairing_expiry,
    settings_ui::HostFacts,
};
use gpui::{
    AppContext as _, Context, Entity, Focusable as _, FontWeight, IntoElement, ParentElement as _,
    Styled as _, Subscription, Task, Window, div, prelude::FluentBuilder as _, px, rgb,
};
use gpui_component::{
    Disableable as _, Selectable as _,
    button::ButtonVariants as _,
    input::{Input, InputState},
};
use ox_host_web::{
    client::{self, PairedClient},
    devices::{Device, DeviceClass, LegacyPairing, now, sort_by_last_used},
};
use serde::Deserialize;
use serde_json::json;
use std::{io, time::Duration};

mod invitation;

/// A device that asked to pair while a window was open. `approved` is set once
/// the operator accepted; the device disappears from this list when it
/// collects its credential.
#[derive(Clone, Debug, Deserialize)]
pub(crate) struct Pending {
    pub id: String,
    pub label: String,
    #[serde(default)]
    pub class: DeviceClass,
    #[serde(default)]
    pub expires_at: Option<i64>,
    #[serde(default)]
    pub approved: bool,
}

#[derive(Clone, Debug, Deserialize)]
pub(crate) struct PairingWindow {
    #[serde(default)]
    pub paired: u8,
}

/// The subset of the host's `devices` reply this screen shows. Unknown fields
/// (worker grants, logins) are ignored, so a newer host still lists here.
#[derive(Clone, Debug, Default, Deserialize)]
pub(crate) struct Reply {
    #[serde(default)]
    pub devices: Vec<Device>,
    #[serde(default)]
    worker_hosts: Vec<Device>,
    #[serde(default)]
    pub pending: Vec<Pending>,
    /// The id of the device that asked, so its row can say "This device".
    #[serde(default, rename = "self")]
    pub this: Option<String>,
    #[serde(default)]
    pub window: Option<PairingWindow>,
    /// Devices the host dropped because they had paired through Tailscale.
    #[serde(default)]
    pub legacy_tailscale: Vec<LegacyPairing>,
    #[serde(default = "crate::pairing_expiry::default_pairing_expiry_days")]
    pub pairing_expiry_days: Option<u32>,
}

impl Reply {
    fn this(&self, device: &Device) -> bool {
        self.this.as_deref() == Some(device.id.as_str())
    }

    pub(crate) fn this_has_terminal(&self) -> bool {
        self.devices
            .iter()
            .find(|device| self.this(device))
            .is_some_and(|device| device.terminal)
    }
}

struct Rename {
    id: String,
    input: Entity<InputState>,
    _keyboard: Subscription,
}

#[derive(Default)]
pub(crate) struct Devices {
    pub snapshot: Option<Reply>,
    pub busy: bool,
    pub notice: Option<String>,
    request: Option<Task<()>>,
    polling: Option<Task<()>>,
    resume: Option<Subscription>,
    visible: bool,
    invitation: invitation::State,
    rename: Option<Rename>,
}

impl Devices {
    pub(crate) fn leave(&mut self) {
        self.visible = false;
        self.polling = None;
        self.resume = None;
        self.invitation.leave();
        self.close_rename();
    }

    /// Show the host's reply, and count it for the row on Settings.
    fn show(&mut self, reply: Reply, facts: &mut HostFacts) {
        facts.devices = Some((reply.devices.len(), reply.pending.len()));
        self.snapshot = Some(reply);
    }

    fn close_rename(&mut self) {
        if self.rename.take().is_some() {
            gpui_mobile::hide_keyboard();
        }
    }
}

#[derive(Clone)]
enum Action {
    Load,
    OpenWindow,
    CloseWindow,
    Rename {
        id: String,
        label: String,
    },
    DismissLegacy {
        id: String,
    },
    Revoke {
        id: String,
        label: String,
    },
    TerminalGrant {
        device_id: String,
        allow: bool,
        label: String,
    },
    Approve {
        id: String,
        label: String,
        terminal: bool,
    },
    Deny {
        id: String,
        label: String,
    },
    PairingExpiry {
        days: Option<u32>,
    },
}

async fn load(client: PairedClient) -> io::Result<Reply> {
    let reply = client.settings(json!({"action": "devices"})).await?;
    let mut reply: Reply = serde_json::from_value(reply).map_err(io::Error::other)?;
    reply.devices.append(&mut reply.worker_hosts);
    sort_by_last_used(&mut reply.devices);
    Ok(reply)
}

/// Send one signed device action and require the host's own confirmation, so a
/// reply that changed nothing surfaces instead of looking like success.
async fn send(client: PairedClient, action: serde_json::Value, expected: &str) -> io::Result<()> {
    let reply = client.settings(action).await?;
    if reply["status"].as_str() == Some(expected) {
        Ok(())
    } else {
        Err(io::Error::other(
            "The host did not confirm the change. Refresh and try again.",
        ))
    }
}

/// Apply an action and reload, so the list shows what the host now holds.
async fn apply(client: PairedClient, action: Action) -> io::Result<(Reply, Option<String>)> {
    let (notice, request) = match action {
        Action::Load => return load(client).await.map(|reply| (reply, None)),
        Action::OpenWindow => {
            let confirmation = client
                .settings(json!({"action":"open_pairing_window"}))
                .await?;
            if confirmation["expires_at"]
                .as_i64()
                .is_none_or(|expires| expires <= 0)
            {
                return Err(io::Error::other(
                    "The host did not confirm the pairing window. Refresh to check its status.",
                ));
            }
            return load(client).await.map(|reply| (reply, None));
        }
        Action::CloseWindow => {
            send(
                client.clone(),
                json!({"action":"close_pairing_window"}),
                "closed",
            )
            .await?;
            return load(client)
                .await
                .map(|reply| (reply, Some("Pairing window closed.".into())));
        }
        Action::Rename { id, label } => (
            format!("Renamed device to {}.", label.trim()),
            json!({"action": "rename_device", "id": id, "label": label}),
        ),
        Action::DismissLegacy { id } => (
            "Removed legacy pairing.".into(),
            json!({"action": "dismiss_legacy_pairing", "id": id}),
        ),
        Action::Revoke { id, label } => (
            format!("Revoked {label}."),
            json!({"action": "revoke_device", "id": id}),
        ),
        Action::TerminalGrant {
            device_id,
            allow,
            label,
        } => (
            if allow {
                format!("Allowed terminal access for {label}.")
            } else {
                format!("Disabled terminal access for {label}.")
            },
            json!({"action": "terminal_grant", "device_id": device_id, "allow": allow}),
        ),
        Action::Approve {
            id,
            label,
            terminal,
        } => (
            if terminal {
                format!("Approved {label} with terminal access. It can finish pairing now.")
            } else {
                format!("Approved {label}. It can finish pairing now.")
            },
            json!({"action": "approve_pending", "id": id, "terminal": terminal}),
        ),
        Action::Deny { id, label } => (
            format!("Declined {label}."),
            json!({"action": "deny_pending", "id": id}),
        ),
        Action::PairingExpiry { days } => {
            let reply = client.settings(pairing_expiry::request(days)).await?;
            pairing_expiry::confirm(&reply, days)?;
            return load(client)
                .await
                .map(|reply| (reply, Some(pairing_expiry::notice(days))));
        }
    };
    let expected = match request["action"].as_str() {
        Some("approve_pending") => "approved",
        Some("deny_pending") => "denied",
        _ => "applied",
    };
    send(client.clone(), request, expected).await?;
    load(client).await.map(|reply| (reply, Some(notice)))
}

pub(crate) fn refresh(app: &mut Mobile, window: &mut Window, cx: &mut Context<Mobile>) {
    app.devices.visible = true;
    perform(app, window, cx, Action::Load);
}

fn perform(app: &mut Mobile, window: &mut Window, cx: &mut Context<Mobile>, action: Action) {
    let Some(client) = app.client.clone().filter(|_| !app.devices.busy) else {
        return;
    };
    app.devices.polling = None;
    app.devices.busy = true;
    app.devices.notice = None;
    let renamed = matches!(action, Action::Rename { .. });
    let task =
        cx.background_spawn(async move { client::runtime()?.block_on(apply(client, action)) });
    app.devices.request = Some(cx.spawn_in(window, async move |view, cx| {
        let result = task.await;
        let _ = view.update_in(cx, |app, window, cx| {
            app.devices.busy = false;
            match result {
                Ok((reply, notice)) => {
                    if renamed {
                        app.devices.close_rename();
                    }
                    app.devices.show(reply, &mut app.settings_ui.facts);
                    app.devices.notice = notice;
                    poll_window(app, window, cx);
                }
                // A failure after a successful change only reaches here when
                // the reload failed; the next refresh shows the host's state.
                Err(error) => app.failure(error, cx),
            }
            cx.notify();
        });
    }));
    cx.notify();
}

fn defer_poll_until_active(app: &mut Mobile, window: &mut Window, cx: &mut Context<Mobile>) {
    app.devices.polling = None;
    app.devices.resume = Some(cx.observe_window_activation(window, |app, window, cx| {
        if !window.is_window_active() {
            return;
        }
        app.devices.resume = None;
        if app.devices.visible && !app.devices.busy {
            refresh(app, window, cx);
        }
    }));
}

/// Check for incoming requests while the host has a pairing window open.
fn poll_window(app: &mut Mobile, window: &mut Window, cx: &mut Context<Mobile>) {
    if !app.devices.visible
        || app
            .devices
            .snapshot
            .as_ref()
            .is_none_or(|reply| reply.window.is_none())
    {
        app.devices.polling = None;
        app.devices.resume = None;
        return;
    }
    let Some(client) = app.client.clone() else {
        app.devices.polling = None;
        app.devices.resume = None;
        return;
    };
    if !window.is_window_active() {
        defer_poll_until_active(app, window, cx);
        return;
    }
    app.devices.resume = None;
    let pairing = client.local_pairing_id().to_owned();
    let pause = cx.background_executor().timer(Duration::from_secs(3));
    app.devices.polling = Some(cx.spawn_in(window, async move |view, cx| {
        pause.await;
        let active = view
            .update_in(cx, |app, window, cx| {
                if !app.devices.visible
                    || app.devices.busy
                    || app
                        .client
                        .as_ref()
                        .is_none_or(|client| client.local_pairing_id() != pairing)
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
            .background_spawn(async move { client::runtime()?.block_on(load(client)) })
            .await;
        let _ = view.update_in(cx, |app, window, cx| {
            if !app.devices.visible
                || app.devices.busy
                || app
                    .client
                    .as_ref()
                    .is_none_or(|client| client.local_pairing_id() != pairing)
            {
                return;
            }
            match result {
                Ok(reply) => {
                    app.devices.show(reply, &mut app.settings_ui.facts);
                    poll_window(app, window, cx);
                }
                Err(_) => {
                    app.devices.notice = Some(
                        "Could not check for new pairing requests. Refresh to try again.".into(),
                    );
                }
            }
            cx.notify();
        });
    }));
}

fn pairing_window(
    app: &Mobile,
    reply: &Reply,
    busy: bool,
    cx: &mut Context<Mobile>,
) -> impl IntoElement {
    let p = Palette::get(cx);
    let mut view = column().child(section("Pair another device", cx));
    let Some(client) = app.client.as_ref() else {
        return view;
    };
    let pairing = client.local_pairing_id().to_owned();
    let open = reply.window.is_some();
    let mut card = arcade::card(p);
    if let Some(window) = reply.window.as_ref() {
        card = card
            .border_color(rgb(p.success))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(arcade::eyebrow(p, Tone::Success, "PAIRING WINDOW", cx))
                    .child(arcade::status_pill(p, Tone::Success, "OPEN", cx)),
            )
            .child(
                div()
                    .text_sm()
                    .text_color(rgb(p.muted))
                    .child("Enter this host’s address on the other device and leave the pairing code blank. Review its request here."),
            )
            .child(arcade::mono_well(p, cx).child(app.origin.clone()))
            .when(window.paired > 0, |card| {
                card.child(arcade::status_pill(
                    p,
                    Tone::Accent,
                    format!("{} PAIRED", window.paired),
                    cx,
                ))
            });
    } else {
        card = card.child(
            div()
                .text_sm()
                .text_color(rgb(p.muted))
                .child("Open a five-minute pairing window for another device. That device enters this host's address, and you accept its request here."),
        );
    }
    let action_button = if open {
        button("pairing-window", "Close pairing window")
    } else {
        arcade::primary_keycap(button("pairing-window", "Open pairing window"), p)
    };
    card = card.child(action_button.disabled(busy).on_click(cx.listener(
        move |app, _, window, cx| {
            if !app.devices.visible
                || app
                    .client
                    .as_ref()
                    .is_none_or(|client| client.local_pairing_id() != pairing)
                || app
                    .devices
                    .snapshot
                    .as_ref()
                    .is_none_or(|reply| reply.window.is_some() != open)
            {
                return;
            }
            perform(
                app,
                window,
                cx,
                if open {
                    Action::CloseWindow
                } else {
                    Action::OpenWindow
                },
            );
        },
    )));
    view = view.child(card);
    view
}

pub(crate) fn screen(app: &Mobile, cx: &mut Context<Mobile>) -> impl IntoElement {
    let p = Palette::get(cx);
    let busy = app.devices.busy;
    if let Some(rename) = &app.devices.rename {
        // Start above the keyboard even when Rename was tapped far down the list.
        return scroll("rename-paired-device").child(rename_form(rename, busy, cx));
    }
    let snapshot = app.devices.snapshot.as_ref();
    let content = column()
        .flex_shrink_0()
        .child(
            button(
                "refresh-devices",
                if busy {
                    "Refreshing…"
                } else {
                    "Refresh devices"
                },
            )
            .disabled(busy)
            .on_click(cx.listener(|app, _, window, cx| refresh(app, window, cx))),
        )
        .when_some(app.devices.notice.clone(), |view, notice| {
            view.child(arcade::banner_dismiss(
                p,
                Tone::Accent,
                "DEVICES",
                notice,
                "dismiss-devices-notice",
                cx.listener(|app, _, _, cx| {
                    app.devices.notice = None;
                    cx.notify();
                }),
                cx,
            ))
        })
        .when(snapshot.is_none() && !busy, |view| {
            view.child(arcade::banner(
                p,
                Tone::Muted,
                "NOT LOADED",
                "No devices loaded yet. Refresh to ask the host.",
                cx,
            ))
        })
        .when_some(snapshot, |view, reply| {
            let this_has_terminal = reply.this_has_terminal();
            view.when(!reply.legacy_tailscale.is_empty(), |view| {
                view.child(section("Legacy Tailscale pairings", cx))
                    .child(arcade::banner(
                        p,
                        Tone::Warning,
                        "PAIR AGAIN",
                        ox_host_web::LEGACY_TAILSCALE_HELP,
                        cx,
                    ))
                    .children(reply.legacy_tailscale.iter().map(|entry| {
                        let id = entry.id.clone();
                        arcade::card(p)
                            .child(format!("{} · {}", entry.label, entry.class.label()))
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(rgb(p.muted))
                                    .child(entry.dropped(now())),
                            )
                            .when(!id.is_empty(), |card| {
                                card.child(
                                    button(format!("dismiss-legacy-{id}"), "Remove")
                                        .danger()
                                        .disabled(busy)
                                        .on_click(cx.listener(move |app, _, window, cx| {
                                            perform(
                                                app,
                                                window,
                                                cx,
                                                Action::DismissLegacy { id: id.clone() },
                                            );
                                        })),
                                )
                            })
                    }))
            })
            .child(pairing_window(app, reply, busy, cx))
            .child(invitation::controls(app, cx))
            .child(pairing_expiry_card(reply, busy, cx))
            .when(!reply.pending.is_empty(), |view| {
                view.child(section("Waiting to pair", cx)).children(
                    reply.pending.iter().enumerate().map(|(index, waiting)| {
                        pending_row(index, waiting, this_has_terminal, busy, cx)
                    }),
                )
            })
            .child(section("Paired devices", cx))
            .when(reply.devices.is_empty(), |view| {
                view.child(arcade::banner(
                    p,
                    Tone::Muted,
                    "NONE PAIRED",
                    "No devices are paired with this host.",
                    cx,
                ))
            })
            .children(reply.devices.iter().enumerate().map(|(index, device)| {
                let this = reply.this(device);
                device_row(index, device, this, this_has_terminal, busy, cx)
            }))
        });
    scroll("paired-devices").child(content)
}

fn section(title: &'static str, cx: &mut Context<Mobile>) -> gpui::Div {
    arcade::section_rule(Palette::get(cx), title.to_uppercase(), cx)
}

fn pairing_expiry_card(reply: &Reply, busy: bool, cx: &mut Context<Mobile>) -> gpui::Div {
    let p = Palette::get(cx);
    let current = reply.pairing_expiry_days;
    column()
        .child(section("Pairing inactivity expiry", cx))
        .child(
            arcade::card(p)
                .child(div().flex().flex_wrap().gap_2().children(
                    pairing_expiry::PRESETS.into_iter().enumerate().map(
                        |(index, (preset, label))| {
                            let selected = current == preset;
                            button(("pairing-expiry-preset", index), label)
                                .selected(selected)
                                .toggled(selected)
                                .disabled(busy)
                                .on_click(cx.listener(move |app, _, window, cx| {
                                    if app
                                        .devices
                                        .snapshot
                                        .as_ref()
                                        .is_some_and(|r| r.pairing_expiry_days != preset)
                                    {
                                        arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                                        perform(
                                            app,
                                            window,
                                            cx,
                                            Action::PairingExpiry { days: preset },
                                        );
                                    }
                                }))
                        },
                    ),
                ))
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(p.muted))
                        .child(pairing_expiry::summary(current)),
                ),
        )
}

fn pending_row(
    index: usize,
    waiting: &Pending,
    this_has_terminal: bool,
    busy: bool,
    cx: &mut Context<Mobile>,
) -> gpui::Div {
    let p = Palette::get(cx);
    let id = waiting.id.clone();
    let label = waiting.label.clone();
    let detail = match (waiting.approved, waiting.expires_at.map(expires_in)) {
        (true, _) => "Approved. The device is collecting its credentials.".to_owned(),
        (false, Some(expiry)) => format!("{} · {}", waiting.class.label(), expiry),
        (false, None) => waiting.class.label().to_owned(),
    };
    arcade::card(p)
        .border_color(rgb(if waiting.approved {
            p.success
        } else {
            p.warning
        }))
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
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(p.fg))
                        .child(label.clone()),
                )
                .child(arcade::status_pill(
                    p,
                    if waiting.approved {
                        Tone::Success
                    } else {
                        Tone::Warning
                    },
                    if waiting.approved {
                        "APPROVED"
                    } else {
                        "NEEDS YOU"
                    },
                    cx,
                )),
        )
        .child(div().text_xs().text_color(rgb(p.muted)).child(detail))
        .when(!waiting.approved, |row| {
            let approved = id.clone();
            let approved_terminal = id.clone();
            let declined = id.clone();
            let approve_label = label.clone();
            let approve_terminal_label = label.clone();
            let deny_label = label.clone();
            let can_grant_terminal = this_has_terminal && waiting.class != DeviceClass::Host;
            row.child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(
                        button(("approve-pending", index), "Approve")
                            .flex_1()
                            .h(px(arcade::PRIMARY_HEIGHT))
                            .disabled(busy)
                            .on_click(cx.listener(move |app, _, window, cx| {
                                arcade::haptics::trigger(arcade::haptics::Haptic::Success);
                                perform(
                                    app,
                                    window,
                                    cx,
                                    Action::Approve {
                                        id: approved.clone(),
                                        label: approve_label.clone(),
                                        terminal: false,
                                    },
                                );
                            })),
                    )
                    .when(can_grant_terminal, |buttons| {
                        buttons.child(
                            button(("approve-pending-terminal", index), "Approve + terminal")
                                .h(px(arcade::PRIMARY_HEIGHT))
                                .disabled(busy)
                                .on_click(cx.listener(move |app, _, window, cx| {
                                    arcade::haptics::trigger(arcade::haptics::Haptic::Success);
                                    perform(
                                        app,
                                        window,
                                        cx,
                                        Action::Approve {
                                            id: approved_terminal.clone(),
                                            label: approve_terminal_label.clone(),
                                            terminal: true,
                                        },
                                    );
                                })),
                        )
                    })
                    .child(
                        button(("deny-pending", index), "Decline")
                            .danger()
                            .h(px(arcade::PRIMARY_HEIGHT))
                            .disabled(busy)
                            .on_click(cx.listener(move |app, _, window, cx| {
                                arcade::haptics::trigger(arcade::haptics::Haptic::Warning);
                                perform(
                                    app,
                                    window,
                                    cx,
                                    Action::Deny {
                                        id: declined.clone(),
                                        label: deny_label.clone(),
                                    },
                                );
                            })),
                    ),
            )
        })
}

fn rename_form(rename: &Rename, busy: bool, cx: &mut Context<Mobile>) -> gpui::Div {
    let input = rename.input.clone();
    let id = rename.id.clone();
    arcade::card(Palette::get(cx))
        .child(section("Rename device", cx))
        .child(keyboard_on_tap(
            Input::new(&input)
                .min_h(px(arcade::TOUCH_TARGET))
                .disabled(busy),
            input.read(cx).focus_handle(cx),
        ))
        .child(
            div()
                .flex()
                .flex_wrap()
                .gap_2()
                .child(
                    button("save-device-name", "Save name")
                        .disabled(busy)
                        .on_click(cx.listener(move |app, _, window, cx| {
                            let label = input.read(cx).value().to_string();
                            perform(
                                app,
                                window,
                                cx,
                                Action::Rename {
                                    id: id.clone(),
                                    label,
                                },
                            );
                        })),
                )
                .child(
                    button("cancel-device-name", "Cancel")
                        .disabled(busy)
                        .on_click(cx.listener(|app, _, _, cx| {
                            app.devices.close_rename();
                            cx.notify();
                        })),
                ),
        )
}

fn device_row(
    index: usize,
    device: &Device,
    this: bool,
    this_has_terminal: bool,
    busy: bool,
    cx: &mut Context<Mobile>,
) -> gpui::Div {
    let p = Palette::get(cx);
    let id = device.id.clone();
    let label = device.label.clone();
    let card = arcade::card(p)
        .when(this, |card| card.border_color(rgb(p.accent)))
        .child(
            div()
                .min_w_0()
                .font_weight(FontWeight::SEMIBOLD)
                .child(device.title()),
        )
        .child(
            div()
                .text_xs()
                .text_color(rgb(p.muted))
                .child(device.details(now())),
        )
        .when(this || device.terminal, |row| {
            row.child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_1()
                    .when(this, |badges| {
                        badges.child(arcade::status_pill(p, Tone::Accent, "This device", cx))
                    })
                    .when(device.terminal, |badges| {
                        badges.child(arcade::status_pill(p, Tone::Success, "TERMINAL", cx))
                    }),
            )
        });
    let revoke = id.clone();
    let grant_id = id.clone();
    let grant_label = label.clone();
    let allow_terminal = !device.terminal;
    let can_toggle_terminal = this_has_terminal && device.class != DeviceClass::Host;
    let default_name = label.clone();
    card.child(
        div()
            .flex()
            .flex_wrap()
            .gap_2()
            .child(
                button(("rename-device", index), "Rename")
                    .disabled(busy)
                    .on_click(cx.listener(move |app, _, window, cx| {
                        let input = cx.new(|cx| {
                            InputState::new(window, cx).default_value(default_name.clone())
                        });
                        let focus = input.read(cx).focus_handle(cx);
                        let subscription =
                            cx.subscribe_in(&input, window, |_, _, event, window, cx| {
                                keyboard(event, window, cx);
                            });
                        app.devices.rename = Some(Rename {
                            id: id.clone(),
                            input,
                            _keyboard: subscription,
                        });
                        window.on_next_frame(move |window, cx| focus.focus(window, cx));
                        cx.notify();
                    })),
            )
            .when(can_toggle_terminal, |row| {
                row.child(
                    button(
                        ("terminal-grant-device", index),
                        if allow_terminal {
                            "Allow terminal"
                        } else {
                            "Disable terminal"
                        },
                    )
                    .disabled(busy)
                    .on_click(cx.listener(move |app, _, window, cx| {
                        arcade::haptics::trigger(if allow_terminal {
                            arcade::haptics::Haptic::Success
                        } else {
                            arcade::haptics::Haptic::Warning
                        });
                        perform(
                            app,
                            window,
                            cx,
                            Action::TerminalGrant {
                                device_id: grant_id.clone(),
                                allow: allow_terminal,
                                label: grant_label.clone(),
                            },
                        );
                    })),
                )
            })
            .when(!this, |row| {
                row.child(
                    button(("revoke-device", index), "Revoke")
                        .danger()
                        .disabled(busy)
                        .on_click(cx.listener(move |app, _, window, cx| {
                            arcade::haptics::trigger(arcade::haptics::Haptic::Warning);
                            perform(
                                app,
                                window,
                                cx,
                                Action::Revoke {
                                    id: revoke.clone(),
                                    label: label.clone(),
                                },
                            );
                        })),
                )
            }),
    )
}

fn expires_in(expires_at: i64) -> String {
    let now = now();
    match expires_at.saturating_sub(now) {
        ..=0 => "request expired".to_owned(),
        seconds if seconds < 60 => "expires in under a minute".to_owned(),
        seconds => format!("expires in {} min", seconds / 60),
    }
}
