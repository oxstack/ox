use super::rail::SearchField;
use crate::appearance::Step;
use crate::{
    appearance::Palette,
    kit::button,
    platform::remote::{self, Operation, Report},
};
use gpui::{prelude::*, *};
use gpui_component::input::{Input, InputState};
use ox_host_web::{
    Grants, Role,
    admin::{Device, DeviceClass, Pairing, PendingPair},
    relay::{Choice as RelayChoice, Edit as RelayEdit, Status as RelayStatus},
};
use std::{
    path::PathBuf,
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

/// What the page says about the connection, once, under its title.
const TRANSPORT: &str = "Traffic is end-to-end encrypted to this host's key. It goes directly when possible, otherwise through a relay that cannot read it.";

struct OwnRelayForm {
    url: Entity<InputState>,
    gate: Entity<InputState>,
    token: Entity<InputState>,
}

pub(super) struct Remote {
    link: crate::platform::HostLink,
    report: Option<Report>,
    message: Option<String>,
    busy: bool,
    /// Completed status operations; lets a window test wait for the one it started.
    finished: u64,
    qr: Option<Arc<Image>>,
    session: Option<(String, String)>,
    expiry: Option<Task<()>>,
    invitation_expired: bool,
    /// Device whose terminal grant awaits a second click.
    confirm_grant: Option<String>,
    owner: WeakEntity<super::Preferences>,
    /// The setting Settings' filter found here, and whether it still has to
    /// be scrolled to.
    pub(super) search: Option<(SearchField, ScrollAnchor, bool)>,
    /// Who the next invitation is for, and what a device invitation adds.
    audience: Audience,
    terminal: bool,
    /// What a host invitation's link may do: at least one of the two.
    host_workers: bool,
    host_commands: bool,
    rename: Option<(String, Entity<InputState>)>,
    own_relay: Option<OwnRelayForm>,
}
impl EventEmitter<ox_desk_core::error_report::ErrorReport> for Remote {}
impl Remote {
    pub fn new(
        _project: PathBuf,
        link: crate::platform::HostLink,
        owner: WeakEntity<super::Preferences>,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut view = Self {
            link,
            owner,
            report: None,
            message: None,
            busy: false,
            finished: 0,
            qr: None,
            session: None,
            expiry: None,
            invitation_expired: false,
            confirm_grant: None,
            search: None,
            audience: Audience::Device,
            terminal: false,
            host_workers: true,
            host_commands: false,
            rename: None,
            own_relay: None,
        };
        view.submit(Operation::Status, cx);
        view
    }
    fn self_has_terminal(&self) -> bool {
        if self.link.remote().is_none() {
            return true;
        }
        let Some(report) = &self.report else {
            return false;
        };
        let Some(self_id) = report.self_id.as_deref() else {
            return false;
        };
        report
            .access
            .host
            .devices
            .iter()
            .find(|d| d.id == self_id)
            .is_some_and(|d| d.terminal)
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
    /// A session link opens on a phone, so it is always a device invitation.
    fn audience(&self) -> Audience {
        if self.session.is_some() {
            Audience::Device
        } else {
            self.audience
        }
    }
    fn grants(&self) -> Option<Grants> {
        let can_grant = self.self_has_terminal();
        self.audience().grants(
            self.terminal && can_grant,
            self.host_workers,
            self.host_commands && can_grant,
        )
    }
    fn submit(&mut self, op: Operation, cx: &mut Context<Self>) {
        let renamed = matches!(op, Operation::RenameDevice(..));
        let saved_relay = matches!(op, Operation::RelayEdit(..));
        let remote_host = self.link.remote().cloned();
        self.perform(
            move || match remote_host {
                Some(host) => remote::run_remote(&host, op),
                None => remote::run(op),
            },
            renamed,
            saved_relay,
            cx,
        );
    }
    fn perform(
        &mut self,
        work: impl FnOnce() -> Result<Report, String> + Send + 'static,
        renamed: bool,
        saved_relay: bool,
        cx: &mut Context<Self>,
    ) {
        if self.busy {
            return;
        }
        self.busy = true;
        self.message = None;
        self.invitation_expired = false;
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
                        if renamed {
                            s.rename = None;
                        }
                        if saved_relay {
                            s.own_relay = None;
                        }
                        if let Some(pair) = &mut r.access.host.pairing {
                            pair.prefer_sharing_link();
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
                                    s.invitation_expired = true;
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
    fn note(p: Palette, text: impl Into<SharedString>) -> Div {
        div()
            .text_size(p.text(Step::Label))
            .text_color(rgb(p.muted))
            .child(text.into())
    }
    fn section(p: Palette, title: &'static str) -> Div {
        super::layout::section(p, title)
    }
    fn target(&self, p: Palette, field: SearchField, control: Div) -> impl IntoElement + use<> {
        let anchor = self
            .search
            .as_ref()
            .filter(|(target, _, _)| *target == field)
            .map(|(_, anchor, _)| anchor.clone());
        super::layout::search_target(p, anchor, control)
    }
    /// The invitation controls: what it grants, and the button that makes it.
    fn invitation(&self, p: Palette, pair: Option<&Pairing>, cx: &Context<Self>) -> Div {
        let can_grant_terminal = self.self_has_terminal();
        let audience = self.audience();
        let shown = self.qr.as_ref().zip(pair);
        let choices = self.session.is_none().then(|| {
            let mut choices = crate::kit::row().flex_wrap().gap_1();
            for (id, choice) in [
                ("remote-audience-device", Audience::Device),
                ("remote-audience-host", Audience::Host),
            ] {
                choices = choices.child(crate::kit::choice_button(
                    p,
                    id,
                    choice.label(),
                    audience == choice,
                    !self.busy,
                    cx.listener(move |s, _, _, cx| {
                        s.audience = choice;
                        cx.notify();
                    }),
                ));
            }
            choices
        });
        let optional = (audience == Audience::Device && can_grant_terminal).then(|| {
            super::layout::field(
                p,
                "Optional",
                crate::kit::row().child(crate::kit::choice_button(
                    p,
                    "remote-grant-terminal",
                    if self.terminal {
                        "Terminal access · On"
                    } else {
                        "Terminal access · Off"
                    },
                    self.terminal,
                    !self.busy,
                    cx.listener(|s, _, _, cx| {
                        s.terminal = !s.terminal;
                        cx.notify();
                    }),
                )),
            )
        });
        // A host link may start workers here, run commands here, or both.
        let link = (audience == Audience::Host).then(|| {
            let choices = crate::kit::row()
                .flex_wrap()
                .gap_1()
                .child(crate::kit::choice_button(
                    p,
                    "remote-host-workers",
                    if self.host_workers {
                        "Start workers · On"
                    } else {
                        "Start workers · Off"
                    },
                    self.host_workers,
                    !self.busy,
                    cx.listener(|s, _, _, cx| {
                        s.host_workers = !s.host_workers;
                        cx.notify();
                    }),
                ))
                .child(crate::kit::choice_button(
                    p,
                    "remote-host-commands",
                    if self.host_commands && can_grant_terminal {
                        "Run commands · On"
                    } else {
                        "Run commands · Off"
                    },
                    self.host_commands && can_grant_terminal,
                    !self.busy && can_grant_terminal,
                    cx.listener(|s, _, _, cx| {
                        s.host_commands = !s.host_commands;
                        cx.notify();
                    }),
                ));
            super::layout::field(p, "Its agents may", choices)
        });
        let grants = self.grants();
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(super::layout::section(p, "Pair a device or host"))
            .children(
                choices.map(|choices| super::layout::field(p, "This invitation is for", choices)),
            )
            .child(Self::note(p, audience.includes()))
            .children(optional)
            .children(link)
            .children(
                (audience == Audience::Host)
                    .then(|| Self::note(p, commands_note(grants, can_grant_terminal))),
            )
            .child(Self::note(p, audience.terminal_note(can_grant_terminal)))
            .child(button(
                p,
                "remote-pair",
                match (&self.session, &shown) {
                    (_, Some(_)) => "New invitation",
                    (Some(_), None) => "Pair phone and open session",
                    (None, None) => audience.action(),
                },
                true,
                !self.busy && grants.is_some(),
                cx.listener(|s, _, _, cx| {
                    if let Some(grants) = s.grants() {
                        s.submit(Operation::Pair(grants), cx)
                    }
                }),
            ))
            .when_some(shown, |form, (image, pair)| {
                form.child(self.pairing_code(p, image, pair))
            })
            .when(self.invitation_expired, |form| {
                form.child(Self::note(
                    p,
                    "Invitation expired. Create another to pair a device.",
                ))
            })
    }
    fn pairing_code(&self, p: Palette, image: &Arc<Image>, pair: &Pairing) -> Div {
        let url = pair.url.clone();
        let qr = crate::platform::layout_probe::mark_element(
            div()
                .relative()
                .size(px(224.))
                .flex_shrink_0()
                .child(img(image.clone()).size_full().bg(white())),
            &"remote-pairing-qr".into(),
            &"Pairing QR code".into(),
            true,
        );
        let details = crate::kit::col()
            .flex_1()
            .min_w(px(154.))
            .items_start()
            .gap_2()
            .child(if self.session.is_some() {
                "Scan in OX on your phone to pair and open this session."
            } else {
                "Scan in OX on your phone, or paste the invitation link in Settings → Hosts → Pair a host on another desktop."
            })
            .when_some(pair.short_code.as_ref().filter(|_| self.session.is_none()), |col, code| {
                col.child(format!("Desktop pairing code · {code}"))
            })
            .child(Self::note(p, granted(pair.grants)))
            .child(Self::note(p, "It expires in five minutes. Each role can use it once."))
            .child(button(
                p,
                "remote-copy-link",
                "Copy invitation link",
                false,
                true,
                move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(url.clone())),
            ));
        crate::kit::row()
            .flex_wrap()
            .items_start()
            .gap_3()
            .child(qr)
            .child(details)
    }
    fn login_service(
        &self,
        p: Palette,
        service: &ox_host_web::host_service::Status,
        cx: &Context<Self>,
    ) -> Div {
        let enabled = !self.busy
            && self
                .owner
                .read_with(cx, |owner, cx| {
                    owner.hosts.read(cx).can_open_local_startup()
                })
                .unwrap_or(false);
        let owner = self.owner.clone();
        super::layout::field(
            p,
            "Start at login",
            crate::kit::row()
                .flex_wrap()
                .gap_2()
                .child(Self::note(p, if service.installed { "On" } else { "Off" }))
                .child(button(
                    p,
                    "remote-open-startup",
                    "Manage background host",
                    false,
                    enabled,
                    move |_, window, cx| {
                        let _ = owner.update(cx, |owner, cx| {
                            owner
                                .hosts
                                .update(cx, |hosts, cx| hosts.open_local_startup(cx));
                            owner.open_search_field(super::rail::SearchField::Startup, window, cx);
                        });
                    },
                )),
        )
    }
    /// Which relay the host uses, and whether the OX gate admits it.
    fn relay(&self, p: Palette, status: &RelayStatus, cx: &Context<Self>) -> Div {
        let chosen = status.chosen();
        let current_url = status.url.clone().unwrap_or_default();
        let current_gate = status.gate.clone().unwrap_or_default();
        let mut choices = crate::kit::row().flex_wrap().gap_1();
        for (index, choice) in RelayChoice::ALL.into_iter().enumerate() {
            let selected =
                choice == chosen || (choice == RelayChoice::Own && self.own_relay.is_some());
            let url_seed = current_url.clone();
            let gate_seed = current_gate.clone();
            choices = choices.child(crate::kit::choice_button(
                p,
                ("remote-relay", index),
                choice.label(),
                selected,
                !self.busy,
                cx.listener(move |s, _, window, cx| {
                    if choice == RelayChoice::Own {
                        if s.own_relay.is_none() {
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
                            s.own_relay = Some(OwnRelayForm { url, gate, token });
                            cx.notify();
                        }
                        return;
                    }
                    s.own_relay = None;
                    if s.report
                        .as_ref()
                        .and_then(|report| report.access.host.relay.as_ref())
                        .is_some_and(|status| status.chosen() != choice)
                    {
                        s.submit(Operation::Relay(choice), cx);
                    } else {
                        cx.notify();
                    }
                }),
            ));
        }
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs() as i64);
        let mut section = div()
            .flex()
            .flex_col()
            .gap_2()
            .child(super::layout::field(p, "Relay", choices))
            .child(Self::note(
                p,
                "Used only when a device cannot reach this computer directly.",
            ))
            .child(Self::note(p, status.summary(now)));
        if let Some(form) = &self.own_relay {
            let url = form.url.clone();
            let gate = form.gate.clone();
            let token = form.token.clone();
            section = section.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .p_3()
                    .bg(rgb(p.panel))
                    .border_1()
                    .border_color(rgb(p.line))
                    .child(Self::note(
                        p,
                        "Own relay URL, gate origin (optional), and operator token:",
                    ))
                    .child(Input::new(&url).disabled(self.busy))
                    .child(Input::new(&gate).disabled(self.busy))
                    .child(Input::new(&token).disabled(self.busy))
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap_2()
                            .child(button(
                                p,
                                "remote-relay-save",
                                "Save own relay",
                                false,
                                !self.busy,
                                cx.listener(move |s, _, _, cx| {
                                    let url_val = url.read(cx).value().trim().to_owned();
                                    let gate_val = gate.read(cx).value().trim().to_owned();
                                    let token_val = token.read(cx).value().trim().to_owned();
                                    if url_val.is_empty() || token_val.is_empty() {
                                        s.message = Some(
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
                                    s.submit(
                                        Operation::RelayEdit(RelayEdit::Set {
                                            url: url_val,
                                            gate: gate_resolved,
                                            token: token_val,
                                        }),
                                        cx,
                                    );
                                }),
                            ))
                            .child(button(
                                p,
                                "remote-relay-cancel",
                                "Cancel",
                                false,
                                !self.busy,
                                cx.listener(|s, _, _, cx| {
                                    s.own_relay = None;
                                    cx.notify();
                                }),
                            )),
                    ),
            );
        }
        if let Some(error) = &status.error {
            section = section.child(crate::kit::banner_tone_dismiss(
                p,
                "relay-status-error",
                "relay-status-error-dismiss",
                p.error,
                format!("The gate did not answer: {error}"),
                cx.listener(|s, _, _, cx| {
                    if let Some(relay) = s
                        .report
                        .as_mut()
                        .and_then(|report| report.access.host.relay.as_mut())
                    {
                        relay.error = None;
                    }
                    cx.notify();
                }),
            ));
        }
        section
    }
    fn pending(&self, p: Palette, index: usize, pending: &PendingPair, cx: &Context<Self>) -> Div {
        let state = if pending.approved {
            "accepted, waiting for the device"
        } else {
            "waiting for your answer"
        };
        let role = match pending.role {
            Role::Device => kind(pending.class),
            Role::Worker => "Worker host",
        };
        let mut row = div()
            .flex()
            .flex_wrap()
            .gap_2()
            .items_center()
            .child(format!("{} · {role} · {state}", pending.label));
        // Accepting registered the device; there is nothing left to decline.
        if !pending.approved {
            let accept = pending.id.clone();
            let accept_terminal = pending.id.clone();
            let deny = pending.id.clone();
            row = row.child(button(
                p,
                ("pending-accept", index),
                "Accept",
                false,
                !self.busy,
                cx.listener(move |s, _, _, cx| {
                    s.submit(
                        Operation::ApprovePending {
                            id: accept.clone(),
                            terminal: false,
                        },
                        cx,
                    )
                }),
            ));
            if pending.role == Role::Device && self.self_has_terminal() {
                row = row.child(button(
                    p,
                    ("pending-accept-terminal", index),
                    "Accept + terminal",
                    false,
                    !self.busy,
                    cx.listener(move |s, _, _, cx| {
                        s.submit(
                            Operation::ApprovePending {
                                id: accept_terminal.clone(),
                                terminal: true,
                            },
                            cx,
                        )
                    }),
                ));
            }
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
        row
    }
    fn device(&self, p: Palette, device: &Device, cx: &Context<Self>) -> Div {
        let id = device.id.clone();
        let label = device.label.clone();
        let mut line = div()
            .flex()
            .flex_col()
            .gap_1()
            .child(device.title())
            .child(Self::note(p, device.details(ox_host_web::devices::now())));
        if let Some((_, input)) = self.rename.as_ref().filter(|(id, _)| id == &device.id) {
            let input = input.clone();
            return line.child(Input::new(&input).disabled(self.busy)).child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .child(button(
                        p,
                        "save-device-name",
                        "Save name",
                        false,
                        !self.busy,
                        cx.listener(move |s, _, _, cx| {
                            let name = input.read(cx).value().to_string();
                            s.submit(Operation::RenameDevice(id.clone(), name), cx);
                        }),
                    ))
                    .child(button(
                        p,
                        "cancel-device-name",
                        "Cancel",
                        false,
                        !self.busy,
                        cx.listener(|s, _, _, cx| {
                            s.rename = None;
                            cx.notify();
                        }),
                    )),
            );
        }
        let revoke = id.clone();
        let mut row = div()
            .flex()
            .flex_wrap()
            .gap_2()
            .items_center()
            .child(button(
                p,
                format!("rename-{}", device.id),
                "Rename",
                false,
                !self.busy,
                cx.listener(move |s, _, window, cx| {
                    let input =
                        cx.new(|cx| InputState::new(window, cx).default_value(label.clone()));
                    input.read(cx).focus_handle(cx).focus(window, cx);
                    s.rename = Some((id.clone(), input));
                    cx.notify();
                }),
            ))
            .child(crate::kit::danger_button(
                p,
                format!("revoke-{}", device.id),
                "Revoke",
                !self.busy,
                cx.listener(move |s, _, _, cx| s.submit(Operation::Revoke(revoke.clone()), cx)),
            ));
        if device.class != DeviceClass::Host && self.self_has_terminal() {
            let grant = device.id.clone();
            let enable = !device.terminal;
            let confirming = enable && self.confirm_grant.as_deref() == Some(device.id.as_str());
            let label = if !enable {
                "Disable terminal access"
            } else if confirming {
                "Yes, allow commands as me"
            } else {
                "Allow terminal access"
            };
            row = row.child(if enable {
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
                            s.confirm_grant = Some(grant.clone());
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
            });
            line = line.child(row);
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
            return line;
        }
        line.child(row)
    }
}
/// How a paired device or a pending request is listed.
fn kind(class: DeviceClass) -> &'static str {
    match class {
        DeviceClass::Phone => "Phone",
        DeviceClass::Desktop => "Desktop",
        DeviceClass::Host => "Worker host",
    }
}
/// Preset choices for operator pairing inactivity expiry.
const PAIRING_EXPIRY_PRESETS: [(Option<u32>, &str); 3] = [
    (Some(30), "30 days"),
    (Some(90), "90 days"),
    (None, "Never"),
];

fn pairing_expiry_summary(days: Option<u32>) -> String {
    match days {
        Some(days)
            if !PAIRING_EXPIRY_PRESETS
                .iter()
                .any(|(preset, _)| *preset == Some(days)) =>
        {
            format!(
                "Currently {days} days. Unused phone and desktop pairings expire after inactivity; worker host links are unaffected."
            )
        }
        Some(days) => format!(
            "Unused phone and desktop pairings expire after {days} days of inactivity. Worker links are unaffected."
        ),
        None => "Phone and desktop pairings stay active until you revoke them.".into(),
    }
}

/// Who an invitation is for. The two kinds of holder get different things,
/// so the form asks this before it offers anything optional.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Audience {
    /// A person's desktop or phone.
    Device,
    /// Another OX host, and the desktop on that machine.
    Host,
}
impl Audience {
    fn label(self) -> &'static str {
        match self {
            Self::Device => "A desktop or phone",
            Self::Host => "Another OX host",
        }
    }
    fn action(self) -> &'static str {
        match self {
            Self::Device => "Pair a device",
            Self::Host => "Invite a host",
        }
    }
    /// What every invitation for this audience carries.
    fn includes(self) -> &'static str {
        match self {
            Self::Device => "Always included: open and run sessions on this computer.",
            Self::Host => {
                "Always included: the desktop on that machine opens sessions on this computer. Choose what agents on that host may do here: start workers, run commands, or both."
            }
        }
    }
    fn terminal_note(self, can_grant_terminal: bool) -> &'static str {
        match self {
            Self::Device if can_grant_terminal => {
                "Terminal access lets the device run commands as you on this computer."
            }
            Self::Device => {
                "This device does not hold terminal access on this host, so it cannot grant terminal access to new invitations."
            }
            Self::Host => {
                "A host never receives terminal access. To give that machine's desktop a terminal, allow it under Paired devices after it pairs."
            }
        }
    }
    /// Terminal access belongs to a device invitation only; workers and
    /// commands to a host invitation only, which needs at least one of them.
    fn grants(self, terminal: bool, workers: bool, commands: bool) -> Option<Grants> {
        match self {
            Self::Device => Some(Grants {
                terminal,
                ..Grants::DEVICE
            }),
            Self::Host => ox_host_web::admin::host_invitation(workers, commands),
        }
    }
}

/// What a host invitation's link may do here, or why it cannot be made.
fn commands_note(grants: Option<Grants>, can_grant: bool) -> &'static str {
    match grants {
        None => "Choose at least one: start workers or run commands.",
        Some(grants) if grants.commands => {
            "Run commands lets agents on that host open shells here and run commands as you, with no further prompt, like a saved SSH key. This computer records every command, and you can turn it off or revoke the link under Hosts at any time."
        }
        Some(_) if !can_grant => {
            "Only a device with terminal access on this host can let another host run commands here."
        }
        Some(_) => {
            "Workers only: that host cannot run commands here. Turn on Run commands to allow it."
        }
    }
}

/// What an invitation lets its holder become, in words.
fn granted(grants: Grants) -> String {
    let mut parts = Vec::new();
    if grants.device {
        parts.push(if grants.terminal {
            "a device with terminal access"
        } else {
            "a device"
        });
    }
    match (grants.worker, grants.commands) {
        (true, true) => parts.push("a host that starts workers and runs commands"),
        (true, false) => parts.push("a worker host"),
        (false, true) => parts.push("a host that runs commands"),
        (false, false) => {}
    }
    format!("This invitation adds {}.", parts.join(" and "))
}
impl Render for Remote {
    fn render(&mut self, w: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::get(cx);
        let mut view = div()
            .flex()
            .flex_col()
            .gap_3()
            .child(Self::note(p, TRANSPORT));
        if let Some(msg) = self.message.as_ref() {
            view = view.child(crate::kit::error_banner_dismiss(
                p,
                ("remote-access-error", "Copy error"),
                msg,
                ("Desktop → Settings → Remote access", None),
                |_, report, _, cx| cx.emit(report),
                "remote-access-error-dismiss",
                cx.listener(|s, _, _, cx| {
                    s.message = None;
                    cx.notify();
                }),
                cx,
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
        let Some(report) = &self.report else {
            return view.child(self.action(p, "remote-refresh", "Refresh", Operation::Status, cx));
        };
        let host = &report.access.host;
        if !host.legacy_tailscale.is_empty() {
            view = view
                .child(Self::section(p, "Legacy Tailscale pairings"))
                .child(Self::note(p, ox_host_web::LEGACY_TAILSCALE_HELP));
            for old in &host.legacy_tailscale {
                let id = old.id.clone();
                view = view.child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap_2()
                        .items_center()
                        .child(format!("{} · {}", old.label, old.class.label()))
                        .child(Self::note(p, old.dropped(ox_host_web::devices::now())))
                        .when(!id.is_empty(), |row| {
                            row.child(crate::kit::danger_button(
                                p,
                                format!("dismiss-legacy-{id}"),
                                "Remove",
                                !self.busy,
                                cx.listener(move |s, _, _, cx| {
                                    s.submit(Operation::DismissLegacyPairing(id.clone()), cx)
                                }),
                            ))
                        }),
                );
            }
        }
        let address = host.iroh.clone().filter(|_| host.enabled);
        let mut toggle = crate::kit::row()
            .flex_wrap()
            .gap_2()
            .child(if host.enabled { "On" } else { "Off" });
        if self.link.remote().is_none() {
            toggle = if host.enabled {
                toggle.child(self.action(
                    p,
                    "remote-disable",
                    "Disable remote access",
                    Operation::Iroh(false),
                    cx,
                ))
            } else {
                toggle.child(self.action(
                    p,
                    "remote-enable",
                    "Enable remote access",
                    Operation::Iroh(true),
                    cx,
                ))
            };
        }
        toggle = toggle.child(self.action(p, "remote-refresh", "Refresh", Operation::Status, cx));
        view = view.child(super::layout::field(p, "Access by host key", toggle));
        if let Some((_, anchor, scroll)) = &mut self.search
            && std::mem::take(scroll)
        {
            anchor.scroll_to(w, cx);
        }
        // An invitation turns remote access on, so it is offered either way.
        view = view.child(self.target(
            p,
            SearchField::PairPhone,
            self.invitation(p, host.pairing.as_ref(), cx),
        ));
        if let Some(origin) = &address
            && let Some((_, target)) = &self.session
            && let Ok(url) = ox_host_web::phone_link::session_url(origin, target)
        {
            view = view.child(button(
                p,
                "remote-copy-session-link",
                "Copy session link for a paired phone",
                false,
                true,
                move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(url.clone())),
            ));
        }
        if address.is_some() {
            let now = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| d.as_secs() as i64);
            view = view.child(Self::section(p, "Pair by address"));
            match host.window.as_ref().filter(|w| w.expires_at > now) {
                Some(window) => {
                    let minutes = (window.expires_at - now + 59) / 60;
                    view = view
                        .child(format!(
                            "Waiting · {minutes} min left · {} connected. On the other device, enter this host's address under Pair a host.",
                            window.paired
                        ))
                        .child(self.action(
                            p,
                            "remote-window-close",
                            "Stop waiting",
                            Operation::CloseWindow,
                            cx,
                        ));
                }
                None => {
                    view = view
                        .child(Self::note(
                            p,
                            "Lets another device ask to join with only this host's address. Each request appears here for you to accept. It lasts five minutes.",
                        ))
                        .child(self.action(
                            p,
                            "remote-window-open",
                            "Wait for another device",
                            Operation::OpenWindow,
                            cx,
                        ));
                }
            }
            for (index, pending) in host.pending.iter().enumerate() {
                view = view.child(self.pending(p, index, pending, cx));
            }
        }
        if !host.devices.is_empty() {
            let mut devices = crate::kit::col()
                .gap_3()
                .child(Self::section(p, SearchField::PairedDevices.label()));
            for device in &host.devices {
                devices = devices.child(self.device(p, device, cx));
            }
            view = view.child(self.target(p, SearchField::PairedDevices, devices));
        }
        view = view.child(Self::section(p, "Connection details"));
        if let Some(origin) = address.clone() {
            let copy = origin.clone();
            view = view.child(super::layout::field(
                p,
                "Address",
                crate::kit::row()
                    .flex_wrap()
                    .gap_2()
                    .child(
                        div()
                            .text_size(p.text(Step::Label))
                            .text_color(rgb(p.muted))
                            .child(origin.clone()),
                    )
                    .child(button(
                        p,
                        "remote-copy-address",
                        "Copy address",
                        false,
                        true,
                        move |_, _, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(copy.clone()))
                        },
                    )),
            ));
        }
        if let Some(service) = &host.host_service {
            view = view.child(self.login_service(p, service, cx));
        }
        // A host of an older release reports no relay.
        if let Some(relay) = &host.relay {
            view = view.child(self.target(p, SearchField::Relay, self.relay(p, relay, cx)));
        }
        let expiry_days = host.pairing_expiry_days;
        let mut expiry_row = crate::kit::row().flex_wrap().gap_1();
        for (index, (preset, label)) in PAIRING_EXPIRY_PRESETS.into_iter().enumerate() {
            expiry_row = expiry_row.child(crate::kit::choice_button(
                p,
                ("remote-pairing-expiry", index),
                label,
                expiry_days == preset,
                !self.busy,
                cx.listener(move |s, _, _, cx| {
                    if s.report
                        .as_ref()
                        .is_some_and(|r| r.access.host.pairing_expiry_days != preset)
                    {
                        s.submit(Operation::PairingExpiry(preset), cx);
                    }
                }),
            ));
        }
        view = view.child(
            self.target(
                p,
                SearchField::PairingExpiry,
                super::layout::field(
                    p,
                    SearchField::PairingExpiry.label(),
                    crate::kit::col()
                        .gap_1()
                        .child(expiry_row)
                        .child(Self::note(p, pairing_expiry_summary(expiry_days))),
                ),
            ),
        );
        let confirm_enabled = host.confirm_terminal_start;
        view = view.child(
            super::layout::field(p, "Remote terminals", crate::kit::col()
                .gap_1()
                .child(
                    crate::kit::row()
                        .flex_wrap()
                        .gap_1()
                        .child(crate::kit::choice_button(
                            p,
                            "remote-confirm-terminal-off",
                            "Start immediately (default)",
                            !confirm_enabled,
                            !self.busy,
                            cx.listener(|s, _, _, cx| {
                                if s.report
                                    .as_ref()
                                    .is_some_and(|r| r.access.host.confirm_terminal_start)
                                {
                                    s.submit(Operation::ConfirmTerminalStart(false), cx);
                                }
                            }),
                        ))
                        .child(crate::kit::choice_button(
                            p,
                            "remote-confirm-terminal-on",
                            "Review command first",
                            confirm_enabled,
                            !self.busy,
                            cx.listener(|s, _, _, cx| {
                                if s.report
                                    .as_ref()
                                    .is_some_and(|r| !r.access.host.confirm_terminal_start)
                                {
                                    s.submit(Operation::ConfirmTerminalStart(true), cx);
                                }
                            }),
                        )),
                )
                .child(Self::note(
                    p,
                    "Paired devices with terminal access start shells, session terminals, and sign-in terminals immediately unless you turn on command review.",
                ))),
        );
        view
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn an_invitation_says_what_it_grants() {
        assert_eq!(granted(Grants::DEVICE), "This invitation adds a device.");
        assert_eq!(
            granted(Grants {
                device: true,
                terminal: true,
                worker: true,
                commands: false,
            }),
            "This invitation adds a device with terminal access and a worker host."
        );
        assert_eq!(
            granted(ox_host_web::admin::host_invitation(false, true).unwrap()),
            "This invitation adds a device and a host that runs commands."
        );
    }

    #[::core::prelude::v1::test]
    fn the_audience_decides_which_grants_an_invitation_can_carry() {
        assert_eq!(
            Audience::Device.grants(false, true, true),
            Some(Grants::DEVICE)
        );
        let device = Audience::Device.grants(true, true, true).unwrap();
        assert!(device.terminal && !device.worker && !device.commands);
        // A host invitation never carries a terminal, and carries workers,
        // commands or both: never neither.
        for terminal in [false, true] {
            let host = Audience::Host.grants(terminal, true, false).unwrap();
            assert_eq!(host, ox_host_web::access::WORKER_HOST);
            let commands = Audience::Host.grants(terminal, false, true).unwrap();
            assert!(commands.commands && commands.device && !commands.worker);
            assert!(!commands.terminal);
            let both = Audience::Host.grants(terminal, true, true).unwrap();
            assert!(both.worker && both.commands && !both.terminal);
            assert_eq!(Audience::Host.grants(terminal, false, false), None);
        }
        assert!(commands_note(None, true).contains("at least one"));
        assert!(
            commands_note(Audience::Host.grants(false, true, true), true)
                .contains("records every command")
        );
        assert!(
            commands_note(Audience::Host.grants(false, true, false), false)
                .contains("terminal access")
        );
    }

    #[::core::prelude::v1::test]
    fn pairing_expiry_summary_describes_preset_custom_and_never() {
        assert!(pairing_expiry_summary(Some(30)).contains("30 days"));
        assert!(pairing_expiry_summary(Some(14)).contains("Currently 14 days"));
        assert!(pairing_expiry_summary(None).contains("until you revoke them"));
    }
}
