//! Paired-device management for the phone.
//!
//! The host answers `{"action":"devices"}` with the same shape its desktop
//! admin screen reads: `Reply`, `Device` and `PendingPair` in
//! `ox-host-web/src/admin.rs`. Those types are not compiled for iOS or
//! Android, so this module keeps a read-only copy of the fields the phone
//! shows and never asks the host for anything else. Revoking, approving and
//! declining are the existing signed `DeviceAction` requests; the host decides
//! whether this device may make them.
use crate::mobile::{Mobile, button, column, scroll};
use gpui::{
    AppContext as _, Context, IntoElement, ParentElement as _, Styled as _, Task, Window, div,
    prelude::FluentBuilder as _,
};
use gpui_component::{ActiveTheme as _, Disableable as _, button::ButtonVariants as _};
use ox_host_web::client::{self, PairedClient};
use serde::Deserialize;
use serde_json::json;
use std::{
    io,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

mod invitation;

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Class {
    #[default]
    Phone,
    Desktop,
    Host,
}

impl Class {
    fn label(self) -> &'static str {
        match self {
            Self::Phone => "Phone",
            Self::Desktop => "Desktop",
            Self::Host => "Host",
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
pub(crate) struct Device {
    pub id: String,
    #[serde(default)]
    pub class: Class,
    pub label: String,
    #[serde(default)]
    pub terminal: bool,
    #[serde(default)]
    pub last_used: i64,
}

/// A device that asked to pair while a window was open. `approved` is set once
/// the operator accepted; the device disappears from this list when it
/// collects its credential.
#[derive(Clone, Debug, Deserialize)]
pub(crate) struct Pending {
    pub id: String,
    pub label: String,
    #[serde(default)]
    pub class: Class,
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
    pub worker_hosts: Vec<Device>,
    #[serde(default)]
    pub pending: Vec<Pending>,
    /// The id of the device that asked, so its row can say "This phone".
    #[serde(default, rename = "self")]
    pub this: Option<String>,
    #[serde(default)]
    pub window: Option<PairingWindow>,
}

impl Reply {
    fn this(&self, device: &Device) -> bool {
        self.this.as_deref() == Some(device.id.as_str())
    }
}

#[derive(Default)]
pub(crate) struct Devices {
    pub snapshot: Option<Reply>,
    pub busy: bool,
    pub notice: Option<String>,
    request: Option<Task<()>>,
    polling: Option<Task<()>>,
    visible: bool,
    invitation: invitation::State,
}

impl Devices {
    pub(crate) fn leave(&mut self) {
        self.visible = false;
        self.polling = None;
        self.invitation.leave();
    }
}

#[derive(Clone)]
enum Action {
    Load,
    OpenWindow,
    CloseWindow,
    Revoke { id: String, label: String },
    Approve { id: String, label: String },
    Deny { id: String, label: String },
}

async fn load(client: PairedClient) -> io::Result<Reply> {
    let reply = client.settings(json!({"action": "devices"})).await?;
    serde_json::from_value(reply).map_err(io::Error::other)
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
        Action::Revoke { id, label } => (
            format!("Revoked {label}."),
            json!({"action": "revoke_device", "id": id}),
        ),
        Action::Approve { id, label } => (
            format!("Approved {label}. It can finish pairing now."),
            json!({"action": "approve_pending", "id": id}),
        ),
        Action::Deny { id, label } => (
            format!("Declined {label}."),
            json!({"action": "deny_pending", "id": id}),
        ),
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
    let task =
        cx.background_spawn(async move { client::runtime()?.block_on(apply(client, action)) });
    app.devices.request = Some(cx.spawn_in(window, async move |view, cx| {
        let result = task.await;
        let _ = view.update_in(cx, |app, window, cx| {
            app.devices.busy = false;
            match result {
                Ok((reply, notice)) => {
                    app.devices.snapshot = Some(reply);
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

/// Check for incoming requests while the host has a pairing window open.
fn poll_window(app: &mut Mobile, window: &mut Window, cx: &mut Context<Mobile>) {
    if !app.devices.visible
        || app
            .devices
            .snapshot
            .as_ref()
            .is_none_or(|reply| reply.window.is_none())
    {
        return;
    }
    let Some(client) = app.client.clone() else {
        return;
    };
    let pairing = client.local_pairing_id().to_owned();
    let pause = cx.background_executor().timer(Duration::from_secs(3));
    app.devices.polling = Some(cx.spawn_in(window, async move |view, cx| {
        pause.await;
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
                    app.devices.snapshot = Some(reply);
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
    let mut view = column().child(section("Pair another device", cx));
    let Some(client) = app.client.as_ref() else {
        return view;
    };
    let pairing = client.local_pairing_id().to_owned();
    let open = reply.window.is_some();
    if let Some(window) = reply.window.as_ref() {
        view = view
            .child("Enter this host’s address on the other device and leave the pairing code blank. Review its request here.")
            .child(app.origin.clone())
            .when(window.paired > 0, |view| view.child(format!("{} paired during this window", window.paired)));
    } else {
        view = view.child("Open a five-minute pairing window for another device signed in to the same Tailscale account.");
    }
    let label = if open {
        "Close pairing window"
    } else {
        "Open pairing window"
    };
    view.child(
        button("pairing-window", label)
            .disabled(busy)
            .on_click(cx.listener(move |app, _, window, cx| {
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
            })),
    )
}

pub(crate) fn screen(app: &Mobile, cx: &mut Context<Mobile>) -> impl IntoElement {
    let busy = app.devices.busy;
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
            view.child(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(notice),
            )
        })
        .when(snapshot.is_none() && !busy, |view| {
            view.child("No devices loaded yet. Refresh to ask the host.")
        })
        .when_some(snapshot, |view, reply| {
            view.child(pairing_window(app, reply, busy, cx))
                .child(invitation::controls(app, cx))
                .when(!reply.pending.is_empty(), |view| {
                    view.child(section("Waiting to pair", cx)).children(
                        reply
                            .pending
                            .iter()
                            .enumerate()
                            .map(|(index, waiting)| pending_row(index, waiting, busy, cx)),
                    )
                })
                .child(section("Paired devices", cx))
                .when(
                    reply.devices.is_empty() && reply.worker_hosts.is_empty(),
                    |view| {
                        view.child(
                            div()
                                .text_sm()
                                .text_color(cx.theme().muted_foreground)
                                .child("No devices are paired with this host."),
                        )
                    },
                )
                .children(
                    reply
                        .devices
                        .iter()
                        .chain(&reply.worker_hosts)
                        .enumerate()
                        .map(|(index, device)| {
                            device_row(index, device, reply.this(device), busy, cx)
                        }),
                )
        });
    scroll("paired-devices").child(content)
}

fn section(title: &'static str, cx: &mut Context<Mobile>) -> gpui::Div {
    div()
        .mt_2()
        .text_sm()
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .text_color(cx.theme().muted_foreground)
        .child(title)
}

fn pending_row(index: usize, waiting: &Pending, busy: bool, cx: &mut Context<Mobile>) -> gpui::Div {
    let id = waiting.id.clone();
    let label = waiting.label.clone();
    let detail = match (waiting.approved, waiting.expires_at.map(expires_in)) {
        (true, _) => "Approved. The device is collecting its credentials.".to_owned(),
        (false, Some(expiry)) => format!("{} · {}", waiting.class.label(), expiry),
        (false, None) => waiting.class.label().to_owned(),
    };
    column()
        .p_2()
        .rounded_md()
        .bg(cx.theme().secondary)
        .child(div().child(label.clone()))
        .child(
            div()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(detail),
        )
        .when(!waiting.approved, |row| {
            let approved = id.clone();
            let declined = id.clone();
            let approve_label = label.clone();
            let deny_label = label.clone();
            row.child(
                div()
                    .flex()
                    .gap_2()
                    .child(
                        button(("approve-pending", index), "Approve")
                            .primary()
                            .disabled(busy)
                            .on_click(cx.listener(move |app, _, window, cx| {
                                perform(
                                    app,
                                    window,
                                    cx,
                                    Action::Approve {
                                        id: approved.clone(),
                                        label: approve_label.clone(),
                                    },
                                );
                            })),
                    )
                    .child(
                        button(("deny-pending", index), "Decline")
                            .disabled(busy)
                            .on_click(cx.listener(move |app, _, window, cx| {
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

fn device_row(
    index: usize,
    device: &Device,
    this: bool,
    busy: bool,
    cx: &mut Context<Mobile>,
) -> gpui::Div {
    let id = device.id.clone();
    let label = device.label.clone();
    let detail = if this {
        if device.terminal {
            "This phone · Terminal enabled".to_owned()
        } else {
            "This phone".to_owned()
        }
    } else if device.terminal {
        format!("{} · Terminal enabled", device.class.label())
    } else {
        format!("{} · {}", device.class.label(), used(device.last_used))
    };
    column()
        .p_2()
        .rounded_md()
        .bg(cx.theme().secondary)
        .child(div().child(label.clone()))
        .child(
            div()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(detail),
        )
        .when(!this, |row| {
            row.child(
                button(("revoke-device", index), format!("Revoke {label}"))
                    .danger()
                    .disabled(busy)
                    .on_click(cx.listener(move |app, _, window, cx| {
                        perform(
                            app,
                            window,
                            cx,
                            Action::Revoke {
                                id: id.clone(),
                                label: label.clone(),
                            },
                        );
                    })),
            )
        })
}

/// `last_used` is Unix seconds. Reading the clock here keeps the phone's
/// relative label honest even if the host's clock differs by a little.
fn used(last_used: i64) -> String {
    if last_used <= 0 {
        return "Never active".to_owned();
    }
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs() as i64);
    let delta = now.saturating_sub(last_used).max(0);
    match delta {
        0..60 => "Active now".to_owned(),
        60..3_600 => format!("Active {} min ago", delta / 60),
        3_600..86_400 => format!("Active {} h ago", delta / 3_600),
        delta => format!("Active {} d ago", delta / 86_400),
    }
}

fn expires_in(expires_at: i64) -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs() as i64);
    match expires_at.saturating_sub(now) {
        ..=0 => "request expired".to_owned(),
        seconds if seconds < 60 => "expires in under a minute".to_owned(),
        seconds => format!("expires in {} min", seconds / 60),
    }
}
