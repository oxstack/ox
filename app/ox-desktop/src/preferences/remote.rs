use crate::appearance::Step;
use crate::{
    appearance::Palette,
    kit::button,
    platform::remote::{self, Operation, Report},
};
use gpui::{prelude::*, *};
use std::{
    path::PathBuf,
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

pub(super) struct Remote {
    report: Option<Report>,
    message: Option<String>,
    busy: bool,
    /// Completed status operations; lets a window test wait for the one it started.
    finished: u64,
    qr: Option<Arc<Image>>,
    session: Option<(String, String)>,
    expiry: Option<Task<()>>,
    /// Device whose terminal grant awaits a second click.
    confirm_grant: Option<String>,
}
impl Remote {
    pub fn new(_project: PathBuf, cx: &mut Context<Self>) -> Self {
        let mut view = Self {
            report: None,
            message: None,
            busy: false,
            finished: 0,
            qr: None,
            session: None,
            expiry: None,
            confirm_grant: None,
        };
        view.submit(Operation::Status, cx);
        view
    }
    pub(super) fn set_session(
        &mut self,
        scope: &ox_desk_core::host_protocol::Scope,
        thread: &str,
        title: String,
        cx: &mut Context<Self>,
    ) {
        match ox_host_web::phone_link::session_target(scope, thread) {
            Ok(target) => {
                self.session = Some((title, target));
                self.qr = None;
                self.expiry = None;
                if let Some(report) = &mut self.report {
                    report.access.host.pairing = None;
                }
            }
            Err(err) => self.message = Some(err.to_string()),
        }
        cx.notify();
    }
    fn submit(&mut self, op: Operation, cx: &mut Context<Self>) {
        self.perform(move || remote::run(op), cx);
    }
    fn perform(
        &mut self,
        work: impl FnOnce() -> Result<Report, String> + Send + 'static,
        cx: &mut Context<Self>,
    ) {
        if self.busy {
            return;
        }
        self.busy = true;
        self.message = None;
        self.qr = None;
        self.expiry = None;
        if let Some(r) = &mut self.report {
            r.access.host.pairing = None;
        }
        let result = cx.background_spawn(async move { work() });
        cx.spawn(async move |this, cx| {
            let result = result.await;
            let _ = this.update(cx, |s, cx| {
                s.busy = false;
                s.finished += 1;
                match result {
                    Ok(mut r) => {
                        if let Some(pair) = &mut r.access.host.pairing {
                            if let Some((_, target)) = &s.session {
                                match ox_host_web::phone_link::invitation_link(&pair.url, target) {
                                    Ok((url, svg)) => {
                                        pair.url = url;
                                        pair.qr_svg = svg;
                                    }
                                    Err(error) => s.message = Some(format!("Could not add the session to this pairing code: {error}")),
                                }
                            }
                            s.qr = Some(Arc::new(Image::from_bytes(
                                ImageFormat::Svg,
                                pair.qr_svg.as_bytes().to_vec(),
                            )));
                            let now = SystemTime::now()
                                .duration_since(UNIX_EPOCH)
                                .unwrap_or_default()
                                .as_secs() as i64;
                            let duration = Duration::from_secs(
                                pair.expires_at.saturating_sub(now).max(0) as u64,
                            );
                            s.expiry = Some(cx.spawn(async move |this, cx| {
                                cx.background_executor().timer(duration).await;
                                let _ = this.update(cx, |s, cx| {
                                    s.qr = None;
                                    if let Some(r) = &mut s.report {
                                        r.access.host.pairing = None;
                                    }
                                    cx.notify();
                                });
                            }));
                        }
                        s.report = Some(r);
                    }
                    Err(e) => s.message = Some(e),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }
    /// What Settings → Remote access shows, for the desk stats probe.
    pub fn probe_state(&self) -> crate::platform::layout_probe::RemoteProbe {
        let report = self.report.as_ref();
        crate::platform::layout_probe::RemoteProbe {
            checking: self.busy,
            finished: self.finished,
            notice: self.message.clone(),
            permission: None,
            enabled: report.is_some_and(|r| r.access.host.enabled),
            origin: report.and_then(|r| r.access.host.iroh.clone()),
        }
    }
    fn action(
        &self,
        p: Palette,
        id: &'static str,
        title: &'static str,
        op: Operation,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        button(
            p,
            id,
            title,
            false,
            !self.busy,
            cx.listener(move |s, _, _, cx| s.submit(op.clone(), cx)),
        )
    }
}
impl Render for Remote {
    fn render(&mut self, _w: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::get(cx);
        let mut view = div()
            .flex()
            .flex_col()
            .gap_3()
            .child(div().text_size(p.text(Step::Title)).child("Remote access"));
        if let Some(msg) = self.message.as_ref() {
            let text = msg.clone();
            view = view
                .child(
                    div()
                        .text_color(rgb(p.warning))
                        .child(msg.chars().take(600).collect::<String>()),
                )
                .child(button(
                    p,
                    "remote-copy-error",
                    "Copy error",
                    false,
                    true,
                    move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(text.clone())),
                ));
        }
        if self.busy {
            view = view.child("Checking remote access…");
        }
        if let Some((title, _)) = &self.session {
            view = view
                .child(div().text_size(p.text(Step::Title)).child("Open on your phone"))
                .child(title.clone())
                .child("Open OX on your phone, then scan a pairing code to go directly to this session.");
        }
        let mut buttons = div().flex().flex_wrap().gap_2();
        buttons = buttons.child(self.action(p, "remote-refresh", "Refresh", Operation::Status, cx));
        if let Some(report) = &self.report {
            // Stage 2 rewrites this page for remote access by host key.
            if !report.access.host.legacy_tailscale.is_empty() {
                view = view.child(ox_host_web::LEGACY_TAILSCALE_HELP);
            }
            {
                if let Some(origin) = report
                    .access
                    .host
                    .iroh
                    .clone()
                    .filter(|_| report.access.host.enabled)
                {
                    view = view.child(origin.clone());
                    buttons = buttons.child(self.action(
                        p,
                        "remote-pair",
                        if self.session.is_some() {
                            "Pair phone and open session"
                        } else {
                            "Pair a device"
                        },
                        Operation::Pair(ox_host_web::Grants::DEVICE),
                        cx,
                    ));
                    if let Some((_, target)) = &self.session
                        && let Ok(url) = ox_host_web::phone_link::session_url(&origin, target)
                    {
                        buttons = buttons.child(button(
                            p,
                            "remote-copy-session-link",
                            "Copy session link for a paired phone",
                            false,
                            true,
                            move |_, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(url.clone()))
                            },
                        ));
                    }
                    let now = SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .map_or(0, |d| d.as_secs() as i64);
                    match report
                        .access
                        .host
                        .window
                        .as_ref()
                        .filter(|w| w.expires_at > now)
                    {
                        Some(window) => {
                            let minutes = (window.expires_at - now + 59) / 60;
                            view = view.child(format!(
                                "Waiting for another device · {minutes} min left · {} connected. On the other machine, choose this host under Add host.",
                                window.paired
                            ));
                            buttons = buttons.child(self.action(
                                p,
                                "remote-window-close",
                                "Stop waiting",
                                Operation::CloseWindow,
                                cx,
                            ));
                        }
                        None => {
                            view = view.child(
                                "Waiting lets another device connect from its own Add host without a code. Its request appears here for you to accept. It lasts five minutes.",
                            );
                            buttons = buttons.child(self.action(
                                p,
                                "remote-window-open",
                                "Wait for another device",
                                Operation::OpenWindow,
                                cx,
                            ));
                        }
                    }
                    for (index, pending) in report.access.host.pending.iter().enumerate() {
                        let accept = pending.id.clone();
                        let deny = pending.id.clone();
                        let state = if pending.approved {
                            "accepted, waiting for the device"
                        } else {
                            "waiting for your answer"
                        };
                        let mut row = div()
                            .flex()
                            .flex_wrap()
                            .gap_2()
                            .items_center()
                            .child(format!("{} · {:?} · {state}", pending.label, pending.role));
                        if !pending.approved {
                            row = row.child(button(
                                p,
                                ("pending-accept", index),
                                "Accept",
                                true,
                                !self.busy,
                                cx.listener(move |s, _, _, cx| {
                                    s.submit(Operation::ApprovePending { id: accept.clone() }, cx)
                                }),
                            ));
                        }
                        // Accepting registered the device; there is nothing
                        // left to decline, and pretending otherwise would be
                        // wrong.
                        if !pending.approved {
                            row = row.child(button(
                                p,
                                ("pending-deny", index),
                                "Decline",
                                false,
                                !self.busy,
                                cx.listener(move |s, _, _, cx| {
                                    s.submit(Operation::DenyPending { id: deny.clone() }, cx)
                                }),
                            ));
                        }
                        view = view.child(row);
                    }
                } else {
                    buttons = buttons.child(self.action(
                        p,
                        "remote-enable",
                        "Turn on remote access",
                        Operation::Iroh(true),
                        cx,
                    ));
                }
            }
            if report.access.host.enabled {
                buttons = buttons.child(self.action(
                    p,
                    "remote-disable",
                    "Disable remote access",
                    Operation::Iroh(false),
                    cx,
                ));
            }
            if let (Some(image), Some(pair)) = (&self.qr, &report.access.host.pairing) {
                let url = pair.url.clone();
                if self.session.is_none()
                    && let Some(code) = &pair.short_code
                {
                    view = view.child(format!("Desktop pairing code · {code}"));
                }
                view = view
                    .child(if self.session.is_some() {
                        "Scan in OX on your phone to pair and open this session."
                    } else {
                        "Scan on your phone or paste the pairing link in Add host on your desktop."
                    })
                    .child(img(image.clone()).size(px(224.)).bg(white()))
                    .child(button(
                        p,
                        "remote-copy-link",
                        "Copy pairing link",
                        false,
                        true,
                        move |_, _, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(url.clone()))
                        },
                    ));
            }
            if !report.access.host.devices.is_empty() {
                view = view.child(div().text_size(p.text(Step::Title)).child("Paired devices"));
            }
            for device in &report.access.host.devices {
                let id = device.id.clone();
                let grant = id.clone();
                let enable = !device.terminal;
                let confirming =
                    enable && self.confirm_grant.as_deref() == Some(device.id.as_str());
                let ask = device.id.clone();
                let label = if !enable {
                    "Disable terminal access"
                } else if confirming {
                    "Yes, allow commands as me"
                } else {
                    "Allow terminal access"
                };
                let grant_button = if enable {
                    crate::kit::danger_button(
                        p,
                        format!("terminal-grant-{}", device.id),
                        label,
                        !self.busy,
                        cx.listener(move |s, _, _, cx| {
                            if s.confirm_grant.as_deref() == Some(grant.as_str()) {
                                s.confirm_grant = None;
                                s.submit(Operation::TerminalGrant(grant.clone(), true), cx)
                            } else {
                                s.confirm_grant = Some(ask.clone());
                                cx.notify();
                            }
                        }),
                    )
                } else {
                    button(
                        p,
                        format!("terminal-grant-{}", device.id),
                        label,
                        false,
                        !self.busy,
                        cx.listener(move |s, _, _, cx| {
                            s.submit(Operation::TerminalGrant(grant.clone(), false), cx)
                        }),
                    )
                };
                let mut line = div().flex().flex_col().gap_1().child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap_2()
                        .items_center()
                        .child(device.label.clone())
                        .child(grant_button)
                        .child(button(
                            p,
                            format!("revoke-{}", device.id),
                            "Revoke",
                            false,
                            !self.busy,
                            cx.listener(move |s, _, _, cx| {
                                s.submit(Operation::Revoke(id.clone()), cx)
                            }),
                        )),
                );
                if enable {
                    line = line.child(
                        div()
                            .text_size(p.text(Step::Label))
                            .text_color(rgb(if confirming { p.error } else { p.muted }))
                            .child(if confirming {
                                "Click again to confirm. This device will run commands as you on this computer."
                            } else {
                                "Lets this device run commands as you on this computer."
                            }),
                    );
                }
                view = view.child(line);
            }
        }
        view.child(buttons)
    }
}
