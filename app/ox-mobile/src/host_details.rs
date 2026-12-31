//! Host details for the phone.
//!
//! The screen reads and edits the same signed `host_profile` setting as the
//! web settings page and OX Desktop. The host owns the file: it normalizes the
//! name and labels, refuses an edit whose `before` snapshot is stale, and
//! answers every request with the values it now holds. The phone keeps a draft
//! only until Save; a successful reply replaces it with the host's own values.
use crate::{
    arcade::{self, Palette, Tone},
    keyboard_on_tap,
    mobile::{Mobile, button, scroll},
};
use gpui::{
    AppContext as _, Context, Entity, Focusable as _, IntoElement, ParentElement as _, Styled as _,
    Subscription, Task, Window, div, prelude::FluentBuilder as _, px, rgb,
};
use gpui_component::{
    Disableable as _,
    input::{Input, InputState},
    switch::Switch,
};
use ox_host_web::{
    client::{self, PairedClient},
    host_profile::{Edit, HostProfile},
};
use std::io;

mod policy;
pub(crate) use policy::{cache_compaction_settings_card, suggest_cache_ttl_compaction};
pub(crate) mod service;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Request {
    Read,
    Save,
}

pub(crate) struct Details {
    policy: policy::State,
    pub(crate) service: service::State,
    /// The host profile this form was filled from. A save sends it as
    /// `Edit::before`, so an edit made on another device is refused by the
    /// host instead of overwriting it.
    before: Option<HostProfile>,
    /// Whether a profile has been read. The form stays visible after a
    /// conflict, with the entry the user typed, while Save waits for a fresh
    /// read.
    loaded: bool,
    name: Entity<InputState>,
    labels: Entity<InputState>,
    pending: Option<Request>,
    load_error: Option<String>,
    save_error: Option<String>,
    notice: Option<String>,
    /// Bumped when the paired host or this screen changes, so a reply that
    /// belongs to the previous one is dropped instead of shown.
    generation: u64,
    request: Option<Task<()>>,
    confirm_terminal: Option<bool>,
    confirm_generation: u64,
    confirm_terminal_busy: bool,
    confirm_terminal_error: Option<String>,
    confirm_terminal_request: Option<Task<()>>,
}

impl Details {
    pub(crate) fn new(window: &mut Window, cx: &mut Context<Mobile>) -> Self {
        let name = cx.new(|cx| InputState::new(window, cx).placeholder("Host display name"));
        let labels =
            cx.new(|cx| InputState::new(window, cx).placeholder("Labels, separated by commas"));
        Self {
            policy: policy::State::default(),
            service: service::State::default(),
            before: None,
            loaded: false,
            name,
            labels,
            pending: None,
            load_error: None,
            save_error: None,
            notice: None,
            generation: 0,
            request: None,
            confirm_terminal: None,
            confirm_generation: 0,
            confirm_terminal_busy: false,
            confirm_terminal_error: None,
            confirm_terminal_request: None,
        }
    }

    /// Keep the software keyboard in step with the two fields.
    pub(crate) fn subscriptions(
        &self,
        window: &mut Window,
        cx: &mut Context<Mobile>,
    ) -> Vec<Subscription> {
        vec![
            cx.subscribe_in(&self.name, window, |_, _, event, window, cx| {
                crate::mobile::keyboard(event, window, cx)
            }),
            cx.subscribe_in(&self.labels, window, |_, _, event, window, cx| {
                crate::mobile::keyboard(event, window, cx)
            }),
        ]
    }

    /// Stop waiting for a reply. The next read starts from the host again.
    pub(crate) fn cancel(&mut self) {
        self.request = None;
        self.pending = None;
        self.generation = self.generation.wrapping_add(1);
    }

    /// Leave Agents & sessions. The host's last values stay for its row on
    /// Settings; a late reply is dropped.
    pub(crate) fn leave_sessions(&mut self) {
        self.policy.leave();
        self.confirm_terminal_request = None;
        self.confirm_terminal_busy = false;
        self.confirm_terminal_error = None;
        self.confirm_generation = self.confirm_generation.wrapping_add(1);
    }

    /// How new sessions start and when idle ones end, for the Settings row.
    pub(crate) fn sessions_summary(&self) -> String {
        self.policy.summary().unwrap_or_else(|| {
            if self.policy.reading() {
                "…".to_owned()
            } else {
                "How agents start, ask and end".to_owned()
            }
        })
    }

    /// Stop waiting for a background-host reply when leaving Settings and Host details,
    /// keeping the cached status so re-entering Settings does not flicker.
    pub(crate) fn leave_service(&mut self) {
        self.service.leave();
    }

    /// Forget everything shown for the previous host, including its draft.
    pub(crate) fn reset(&mut self, window: &mut Window, cx: &mut Context<Mobile>) {
        self.cancel();
        self.leave_sessions();
        self.policy.reset();
        self.service.reset();
        self.before = None;
        self.loaded = false;
        self.load_error = None;
        self.save_error = None;
        self.notice = None;
        self.confirm_terminal = None;
        self.fill(&HostProfile::default(), window, cx);
    }

    fn fill(&mut self, profile: &HostProfile, window: &mut Window, cx: &mut Context<Mobile>) {
        let name = profile.name.clone();
        let labels = profile.labels.join(", ");
        self.name
            .update(cx, |input, cx| input.set_value(name, window, cx));
        self.labels
            .update(cx, |input, cx| input.set_value(labels, window, cx));
    }
}

async fn read(client: PairedClient) -> io::Result<HostProfile> {
    let reply = client
        .settings(serde_json::json!({"action": "host_profile"}))
        .await?;
    serde_json::from_value(reply).map_err(io::Error::other)
}

async fn save_edit(client: PairedClient, edit: Edit) -> io::Result<HostProfile> {
    let reply = client
        .settings(serde_json::json!({"action": "host_profile", "edit": edit}))
        .await?;
    serde_json::from_value(reply).map_err(io::Error::other)
}

/// The labels as one comma-separated field writes them. The host's
/// normalization sorts and deduplicates the result.
fn labels(text: &str) -> Vec<String> {
    text.split(',')
        .map(str::trim)
        .filter(|label| !label.is_empty())
        .map(str::to_owned)
        .collect()
}

async fn confirm_terminal_request(client: PairedClient, enabled: Option<bool>) -> io::Result<bool> {
    let body = match enabled {
        Some(enabled) => serde_json::json!({
            "action": "confirm_terminal_start",
            "enabled": enabled,
        }),
        None => serde_json::json!({"action": "confirm_terminal_start"}),
    };
    let reply = client.settings(body).await?;
    reply["confirm_terminal_start"]
        .as_bool()
        .ok_or_else(|| io::Error::other("Update the host to configure terminal confirmation."))
}

fn sync_confirm_terminal(
    app: &mut Mobile,
    enabled: Option<bool>,
    window: &mut Window,
    cx: &mut Context<Mobile>,
) {
    let Some(client) = app
        .client
        .clone()
        .filter(|_| !app.details.confirm_terminal_busy)
    else {
        return;
    };
    app.details.confirm_terminal_busy = true;
    app.details.confirm_terminal_error = None;
    let origin = app.origin.clone();
    let generation = app.details.confirm_generation;
    let task = cx.background_spawn(async move {
        client::runtime()?.block_on(confirm_terminal_request(client, enabled))
    });
    app.details.confirm_terminal_request = Some(cx.spawn_in(window, async move |view, cx| {
        let result = task.await;
        let _ = view.update_in(cx, |app, _, cx| {
            if app.origin != origin || app.details.confirm_generation != generation {
                return;
            }
            app.details.confirm_terminal_busy = false;
            match result {
                Ok(value) => app.details.confirm_terminal = Some(value),
                Err(error) => app.details.confirm_terminal_error = Some(error.to_string()),
            }
            cx.notify();
        });
    }));
    cx.notify();
}

/// Read how new sessions start for the Settings row, keeping the values shown.
pub(crate) fn refresh_sessions_summary(
    app: &mut Mobile,
    window: &mut Window,
    cx: &mut Context<Mobile>,
) {
    policy::read(app, window, cx);
}

/// Read everything Agents & sessions shows.
pub(crate) fn refresh_sessions(app: &mut Mobile, window: &mut Window, cx: &mut Context<Mobile>) {
    policy::read(app, window, cx);
    sync_confirm_terminal(app, None, window, cx);
}

pub(crate) fn sessions_screen(app: &Mobile, cx: &mut Context<Mobile>) -> impl IntoElement {
    policy::screen(app, cx)
}

pub(crate) fn refresh(app: &mut Mobile, window: &mut Window, cx: &mut Context<Mobile>) {
    let Some(client) = app.client.clone().filter(|_| app.details.pending.is_none()) else {
        return;
    };
    app.details.pending = Some(Request::Read);
    app.details.before = None;
    app.details.load_error = None;
    app.details.save_error = None;
    app.details.notice = None;
    app.clear_error();
    let origin = app.origin.clone();
    let generation = app.details.generation;
    let task = cx.background_spawn(async move { client::runtime()?.block_on(read(client)) });
    app.details.request = Some(cx.spawn_in(window, async move |view, cx| {
        let result = task.await;
        let _ = view.update_in(cx, |app, window, cx| {
            // The host was re-paired, or the screen was left, while this
            // request was out. Its answer describes something else now.
            if app.origin != origin || app.details.generation != generation {
                return;
            }
            app.details.pending = None;
            match result {
                Ok(profile) => {
                    app.details.before = Some(profile.clone());
                    app.details.loaded = true;
                    app.details.fill(&profile, window, cx);
                }
                Err(error) => app.details.load_error = Some(error.to_string()),
            }
            cx.notify();
        });
    }));
    cx.notify();
}

fn save(app: &mut Mobile, window: &mut Window, cx: &mut Context<Mobile>) {
    let Some(client) = app.client.clone().filter(|_| app.details.pending.is_none()) else {
        return;
    };
    // Save only against the snapshot this form was read from. A conflict or a
    // refresh clears it, and Save waits until the host has been read again.
    let Some(before) = app.details.before.clone() else {
        return;
    };
    let after = HostProfile {
        name: app.details.name.read(cx).value().to_string(),
        labels: labels(&app.details.labels.read(cx).value()),
    }
    .normalized();
    let after = match after {
        Ok(after) => after,
        Err(error) => {
            app.details.save_error = Some(error.to_string());
            cx.notify();
            return;
        }
    };
    app.details.pending = Some(Request::Save);
    app.details.save_error = None;
    app.details.notice = None;
    app.clear_error();
    let origin = app.origin.clone();
    let generation = app.details.generation;
    let edit = Edit { before, after };
    let task =
        cx.background_spawn(async move { client::runtime()?.block_on(save_edit(client, edit)) });
    app.details.request = Some(cx.spawn_in(window, async move |view, cx| {
        let result = task.await;
        let _ = view.update_in(cx, |app, window, cx| {
            if app.origin != origin || app.details.generation != generation {
                return;
            }
            app.details.pending = None;
            match result {
                Ok(profile) => {
                    app.details.before = Some(profile.clone());
                    app.details.loaded = true;
                    app.details.save_error = None;
                    app.details.notice = Some("Host details saved.".into());
                    app.details.fill(&profile, window, cx);
                }
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                    // Another screen changed the host first. Keep what the
                    // user typed, but a refresh must load the new values
                    // before another save can use a snapshot.
                    app.details.before = None;
                    app.details.save_error = Some(
                        "Host details changed. Refresh to load the current values, then save again."
                            .into(),
                    );
                }
                Err(error) => app.details.save_error = Some(error.to_string()),
            }
            cx.notify();
        });
    }));
    cx.notify();
}

pub(crate) fn screen(app: &Mobile, cx: &mut Context<Mobile>) -> impl IntoElement {
    let palette = Palette::get(cx);
    let pending = app.details.pending;
    let busy = pending.is_some();
    let loaded = app.details.loaded;
    let can_save = loaded && app.details.before.is_some() && !busy;
    let load_error = app.details.load_error.clone();
    let save_error = app.details.save_error.clone();
    let notice = app.details.notice.clone();
    let name_focus = app.details.name.read(cx).focus_handle(cx);
    let labels_focus = app.details.labels.read(cx).focus_handle(cx);
    scroll("host-details")
        .child(
            button(
                "refresh-host-details",
                if pending == Some(Request::Read) {
                    "Refreshing…"
                } else if !loaded && load_error.is_some() {
                    "Try again"
                } else {
                    "Refresh details"
                },
            )
            .disabled(busy)
            .on_click(cx.listener(|app, _, window, cx| refresh(app, window, cx))),
        )
        .when_some(load_error, |view, error| {
            view.child(arcade::banner_dismiss(
                palette,
                Tone::Error,
                "ERROR",
                error,
                "dismiss-host-details-load-error",
                cx.listener(|app, _, _, cx| {
                    app.details.load_error = None;
                    cx.notify();
                }),
                cx,
            ))
        })
        .when(loaded, |view| {
            view.child(arcade::section_rule(palette, "HOST IDENTITY", cx))
                .child(
                    arcade::card(palette)
                        .child(arcade::eyebrow(palette, Tone::Accent, "HOST NAME", cx))
                        .child(keyboard_on_tap(
                            Input::new(&app.details.name)
                                .min_h(px(arcade::TOUCH_TARGET))
                                .disabled(busy),
                            name_focus,
                        ))
                        .child(
                            div()
                                .text_sm()
                                .text_color(rgb(palette.muted))
                                .child("Shown with this host on every paired device."),
                        )
                        .child(arcade::eyebrow(
                            palette,
                            Tone::Accent,
                            "PLACEMENT LABELS",
                            cx,
                        ))
                        .child(keyboard_on_tap(
                            Input::new(&app.details.labels)
                                .min_h(px(arcade::TOUCH_TARGET))
                                .disabled(busy),
                            labels_focus,
                        ))
                        .child(
                            div()
                                .text_sm()
                                .text_color(rgb(palette.muted))
                                .child("Use commas between single-word labels."),
                        )
                        .when_some(save_error, |card, error| {
                            card.child(arcade::banner_dismiss(
                                palette,
                                Tone::Error,
                                "ERROR",
                                error,
                                "dismiss-host-details-save-error",
                                cx.listener(|app, _, _, cx| {
                                    app.details.save_error = None;
                                    cx.notify();
                                }),
                                cx,
                            ))
                        })
                        .child(
                            arcade::primary_keycap(
                                button(
                                    "save-host-details",
                                    if pending == Some(Request::Save) {
                                        "Saving…"
                                    } else {
                                        "Save host details"
                                    },
                                ),
                                palette,
                            )
                            .disabled(!can_save)
                            .on_click(cx.listener(|app, _, window, cx| save(app, window, cx))),
                        )
                        .when_some(notice, |card, notice| {
                            card.child(arcade::banner_dismiss(
                                palette,
                                Tone::Success,
                                "SAVED",
                                notice,
                                "dismiss-host-details-notice",
                                cx.listener(|app, _, _, cx| {
                                    app.details.notice = None;
                                    cx.notify();
                                }),
                                cx,
                            ))
                        }),
                )
        })
}

fn confirm_terminal_card(app: &Mobile, cx: &mut Context<Mobile>) -> gpui::Div {
    let palette = Palette::get(cx);
    let busy = app.details.confirm_terminal_busy;
    let checked = app.details.confirm_terminal.unwrap_or(false);
    let mut card = arcade::card(palette)
        .child(
            div()
                .flex()
                .items_center()
                .min_h(gpui::px(arcade::TOUCH_TARGET))
                .child(
                    Switch::new("confirm-terminal-start")
                        .label("Confirm before starting remote terminals")
                        .checked(checked)
                        .disabled(busy || app.details.confirm_terminal.is_none())
                        .on_change(cx.listener(|app, enabled: &bool, window, cx| {
                            arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                            sync_confirm_terminal(app, Some(*enabled), window, cx);
                        })),
                ),
        )
        .child(
            div()
                .text_xs()
                .text_color(rgb(palette.muted))
                .child("Off by default: paired devices with terminal access start shells, session terminals, and sign-in terminals immediately. Turn on to review the command first."),
        );
    if let Some(error) = &app.details.confirm_terminal_error {
        card = card.child(arcade::banner(
            palette,
            Tone::Error,
            "TERMINAL SETTING",
            error.clone(),
            cx,
        ));
    }
    card
}

fn section(title: &'static str, cx: &mut Context<Mobile>) -> gpui::Div {
    arcade::section_rule(Palette::get(cx), title.to_ascii_uppercase(), cx)
}
