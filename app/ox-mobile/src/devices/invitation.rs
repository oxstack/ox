use super::{Mobile, button, column, section};
use crate::{
    arcade::{self, Palette, Tone},
    device_invitation::{Owner, PairingCode},
    turn_review,
};
#[cfg(target_os = "android")]
use gpui::ClipboardItem;
use gpui::{
    AppContext as _, Context, IntoElement, ParentElement as _, Styled as _, Task, Window, div, rgb,
};
use gpui_component::{Disableable as _, Selectable as _, switch::Switch};
use ox_host_web::client::{self, PairedClient};
use std::time::{Duration, Instant, SystemTime};

#[derive(Default)]
pub(super) struct State {
    generation: u64,
    request: Option<Task<()>>,
    expiry: Option<Task<()>>,
    code: Option<PairingCode>,
    notice: Option<&'static str>,
    /// Who the next invitation is for: another OX host, or a desktop or phone.
    host: bool,
    /// What a device invitation adds. A host never receives terminal access.
    terminal: bool,
    /// What a host code's link may do: workers (on unless turned off),
    /// commands (off unless turned on), at least one.
    workers_off: bool,
    commands: bool,
}

impl State {
    pub(super) fn leave(&mut self) {
        *self = Self {
            generation: self.generation.wrapping_add(1),
            ..Self::default()
        };
    }
}

fn is_current(owner: &Owner, app: &Mobile) -> bool {
    owner.owns(
        app.devices.invitation.generation,
        app.devices.visible,
        app.client.as_ref().map(PairedClient::local_pairing_id),
        &app.origin,
    )
}

async fn issue(
    client: PairedClient,
    origin: String,
    asked: crate::device_invitation::Asked,
) -> Option<PairingCode> {
    let reply = client
        .settings(crate::device_invitation::pair_device_request(asked))
        .await
        .ok()?;
    PairingCode::from_reply(
        serde_json::from_value(reply).ok()?,
        &origin,
        SystemTime::now(),
        Instant::now(),
    )
}

fn create(app: &mut Mobile, owner: Owner, window: &mut Window, cx: &mut Context<Mobile>) {
    if !is_current(&owner, app) || app.devices.busy {
        return;
    }
    let state = &mut app.devices.invitation;
    let Some(client) = app
        .client
        .clone()
        .filter(|_| state.request.is_none() && state.code.is_none())
    else {
        return;
    };
    let origin = owner.origin.clone();
    let this_has_terminal = app
        .devices
        .snapshot
        .as_ref()
        .is_some_and(super::Reply::this_has_terminal);
    let Some(asked) = crate::device_invitation::asked(
        state.host,
        state.terminal,
        !state.workers_off,
        state.commands,
        this_has_terminal,
    ) else {
        state.notice = Some("Choose at least one: start workers or run commands.");
        cx.notify();
        return;
    };
    state.notice = None;
    let request = cx.background_spawn(async move {
        client::runtime()
            .ok()?
            .block_on(issue(client, origin, asked))
    });
    state.request = Some(cx.spawn_in(window, async move |view, cx| {
        let code = request.await;
        let _ = view.update_in(cx, |app, window, cx| {
            if !is_current(&owner, app) {
                return;
            }
            let state = &mut app.devices.invitation;
            state.request = None;
            if let Some(code) = code {
                state.code = Some(code);
                state.expiry = Some(cx.spawn_in(window, async move |view, cx| {
                    loop {
                        let Ok(Some(pause)) = view.update_in(cx, |app, _, cx| {
                            if !is_current(&owner, app) {
                                return None;
                            }
                            let state = &mut app.devices.invitation;
                            let remaining = state
                                .code
                                .as_ref()
                                .and_then(|code| code.remaining(Instant::now()));
                            if remaining.is_none() {
                                state.code = None;
                                state.notice = Some("Pairing code expired.");
                            }
                            cx.notify();
                            remaining.map(|remaining| remaining.min(Duration::from_secs(15)))
                        }) else {
                            break;
                        };
                        cx.background_executor().timer(pause).await;
                    }
                }));
            } else if state.terminal && !state.host {
                state.notice = Some(
                    "Could not create a pairing code on this host. Only a device with terminal access can pass it on.",
                );
            } else if state.commands && state.host {
                state.notice = Some(
                    "Could not create a pairing code on this host. Letting a host run commands needs an updated OX on this host and terminal access on this phone.",
                );
            } else {
                state.notice = Some("Could not create a pairing code on this host.");
            }
            cx.notify();
        });
    }));
    cx.notify();
}

pub(super) fn controls(app: &Mobile, cx: &mut Context<Mobile>) -> impl IntoElement {
    let p = Palette::get(cx);
    let state = &app.devices.invitation;
    let view = column().child(section("One-time pairing code", cx));
    if let Some(code) = &state.code
        && let Some(remaining) = code.remaining(Instant::now())
    {
        let minutes = remaining.as_millis().div_ceil(60_000);
        let expiry = if minutes <= 1 {
            "< 1 MIN".into()
        } else {
            format!("{minutes} MIN LEFT")
        };
        let copy_code = code.code.clone();
        let copy_address = code.address.clone();
        return view.child(
            arcade::card(p)
                .border_color(rgb(p.accent))
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .child(arcade::eyebrow(p, Tone::Accent, "ONE-TIME CODE", cx))
                        .child(arcade::status_pill(p, Tone::Warning, expiry, cx)),
                )
                .child(
                    div()
                        .text_sm()
                        .text_color(rgb(p.muted))
                        .child("On the other device, enter this address and code under Pair a host on a phone or Add host in OX Desktop. The code works once."),
                )
                .child(
                    arcade::mono_well(p, cx)
                        .child(format!("Host address: {}", code.address))
                        .child(format!("Pairing code: {}", code.code)),
                )
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap_2()
                        .child(
                            button("copy-pairing-code", "Copy code").on_click(cx.listener(
                                move |app, _, _, cx| {
                                    copy_to_clipboard(
                                        app,
                                        &copy_code,
                                        "Copied pairing code.",
                                        "Could not copy pairing code.",
                                        cx,
                                    );
                                },
                            )),
                        )
                        .child(button("copy-pairing-address", "Copy address").on_click(
                            cx.listener(move |app, _, _, cx| {
                                copy_to_clipboard(
                                    app,
                                    &copy_address,
                                    "Copied host address.",
                                    "Could not copy host address.",
                                    cx,
                                );
                            }),
                        )),
                ),
        );
    }
    let mut card = arcade::card(p);
    if let Some(notice) = state.notice {
        card = card.child(arcade::banner_dismiss(
            p,
            Tone::Warning,
            "PAIRING CODE",
            notice,
            "dismiss-pairing-code-notice",
            cx.listener(|app, _, _, cx| {
                app.devices.invitation.notice = None;
                cx.notify();
            }),
            cx,
        ));
    }
    if let Some(client) = &app.client {
        let owner = Owner {
            generation: state.generation,
            pairing: client.local_pairing_id().to_owned(),
            origin: app.origin.clone(),
        };
        let locked = app.devices.busy || state.request.is_some();
        let this_has_terminal = app
            .devices
            .snapshot
            .as_ref()
            .is_some_and(super::Reply::this_has_terminal);
        card = card
            .child(arcade::eyebrow(p, Tone::Accent, "THIS CODE IS FOR", cx))
            .child(div().flex().flex_wrap().gap_2().children(
                [("A desktop or phone", false), ("Another OX host", true)]
                    .into_iter()
                    .enumerate()
                    .map(|(index, (label, host))| {
                        button(("pairing-audience", index), label)
                            .selected(state.host == host)
                            .disabled(locked)
                            .on_click(cx.listener(move |app, _, _, cx| {
                                app.devices.invitation.host = host;
                                cx.notify();
                            }))
                    }),
            ))
            .child(div().text_xs().text_color(rgb(p.muted)).child(if state.host {
                "Always included: the desktop on that machine opens sessions on this host. Choose what agents on that host may do here: start workers, run commands, or both."
            } else {
                "Always included: open and run sessions on this host."
            }));
        if state.host {
            let commands = state.commands && this_has_terminal;
            card = card
                .child(
                    div()
                        .flex()
                        .items_center()
                        .min_h(gpui::px(arcade::TOUCH_TARGET))
                        .child(
                            Switch::new("pairing-host-workers")
                                .label("Start workers here")
                                .checked(!state.workers_off)
                                .disabled(locked)
                                .on_change(cx.listener(|app, on: &bool, _, cx| {
                                    app.devices.invitation.workers_off = !*on;
                                    cx.notify();
                                })),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .min_h(gpui::px(arcade::TOUCH_TARGET))
                        .child(
                            Switch::new("pairing-host-commands")
                                .label("Run commands here")
                                .checked(commands)
                                .disabled(locked || !this_has_terminal)
                                .on_change(cx.listener(|app, on: &bool, _, cx| {
                                    app.devices.invitation.commands = *on;
                                    cx.notify();
                                })),
                        ),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(p.muted))
                        .child(crate::device_invitation::host_note(
                            !state.workers_off,
                            commands,
                            this_has_terminal,
                        )),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(p.muted))
                        .child("A host never receives terminal access. To give that machine's desktop a terminal, allow it under Paired devices after it pairs."),
                );
        } else if this_has_terminal {
            card = card.child(
                div()
                    .flex()
                    .items_center()
                    .min_h(gpui::px(arcade::TOUCH_TARGET))
                    .child(
                        Switch::new("pairing-grants-terminal")
                            .label("Optional: allow terminal access on this host")
                            .checked(state.terminal)
                            .disabled(locked)
                            .on_change(cx.listener(|app, on: &bool, _, cx| {
                                app.devices.invitation.terminal = *on;
                                cx.notify();
                            })),
                    ),
            );
        } else {
            card = card.child(
                div()
                    .text_xs()
                    .text_color(rgb(p.muted))
                    .child("This phone does not hold terminal access on this host, so new pairing codes cannot grant terminal access."),
            );
        }
        card = card.child(
            button(
                "create-pairing-code",
                if state.request.is_some() {
                    "Creating pairing code…"
                } else {
                    "Create pairing code"
                },
            )
            .disabled(app.devices.busy || state.request.is_some() || state.code.is_some())
            .on_click(cx.listener(move |app, _, window, cx| {
                create(app, owner.clone(), window, cx);
            })),
        );
    }
    view.child(card)
}

fn copy_to_clipboard(
    app: &mut Mobile,
    text: &str,
    copied_notice: &'static str,
    failed_notice: &'static str,
    cx: &mut Context<Mobile>,
) {
    let ok = turn_review::write_clipboard(text);
    #[cfg(target_os = "android")]
    if ok {
        cx.write_to_clipboard(ClipboardItem::new_string(text.to_owned()));
    }
    if ok {
        arcade::haptics::trigger(arcade::haptics::Haptic::Light);
        app.notice = Some(copied_notice.into());
    } else {
        arcade::haptics::trigger(arcade::haptics::Haptic::Warning);
        app.notice = Some(failed_notice.into());
    }
    cx.notify();
}
