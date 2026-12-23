//! Settings opt-in for native Android approval and session alerts.
//!
//! The local preference and the signed host enrollment are separate. A record
//! is bound to the exact local pairing id and carries a lifecycle generation;
//! every asynchronous completion and platform callback is checked against
//! both, so a late event cannot enroll this phone with another host.
//!
//! Permission, register and unregister requests also carry a monotonic
//! operation id across the Java boundary, and the completion echoes it back.
//! Pairing and generation alone cannot tell a late completion from a new
//! request after the user toggled off and on again; the operation can. The
//! SDK's untagged `onRegistered` callback is only a refresh hint.
//!
//! No Firebase registration, permission prompt or host request runs at
//! import time. `Turn on` is the only path that asks Android for the
//! notification permission, and registration follows only after that opt-in.
//! The session-alert switch changes the host's dedicated per-phone setting and
//! can be enabled after a signed capability read confirms support. A paused
//! opt-in stays visible so it can be disabled.
//! The Android event pump sends only enrollment controls here. A notification
//! reference is handled by the paired approval navigation in the mobile view.

use super::{Mobile, alert_choices, button};
use crate::approval_routing::{self, PairingHint};
use crate::{
    alert_settings::{
        self, Event as AlertEvent, Preferences,
        android::{SessionAlerts, session_alerts},
    },
    android_alerts::{self, Attempt, HostStatus, Intent, Revocation},
    android_fcm::{self, Event, NotificationPermission, RegistrationId},
    arcade::{self, Palette, Tone},
};
use gpui::{
    AppContext as _, Context, IntoElement, ParentElement as _, Styled as _, Task, Window, div,
    prelude::FluentBuilder, px, rgb,
};
use gpui_component::{Disableable as _, switch::Switch};
use ox_host_web::client::{self, PairedClient};
use serde_json::json;
use std::{
    io,
    sync::atomic::{AtomicU64, Ordering},
    time::Duration,
};

/// Process-wide owner for the one in-flight host enrollment request.
///
/// It outlives any single [`Alerts`] value, so a completion from a request
/// that belonged to a replaced settings state cannot release the busy flag of
/// a newer request.
static NEXT_ENROLLMENT: AtomicU64 = AtomicU64::new(0);

fn supports_approval_buttons() -> bool {
    // Android 12 added authentication for notification actions. Keep this
    // in step with the guard around creating buttons in OXApprovalNotification.
    android_activity::AndroidApp::sdk_version() >= 31
}

fn next_enrollment() -> u64 {
    loop {
        let enrollment = NEXT_ENROLLMENT
            .fetch_add(1, Ordering::Relaxed)
            .wrapping_add(1);
        if enrollment != 0 {
            return enrollment;
        }
    }
}

/// Process-wide owner for the one in-flight session-alert preference request.
/// Like [`NEXT_ENROLLMENT`], it outlives a replaced settings state, so a late
/// read or write cannot land in the state that replaced the one that sent it.
static NEXT_SESSION_ALERTS: AtomicU64 = AtomicU64::new(0);

fn next_session_alerts() -> u64 {
    loop {
        let request = NEXT_SESSION_ALERTS
            .fetch_add(1, Ordering::Relaxed)
            .wrapping_add(1);
        if request != 0 {
            return request;
        }
    }
}

/// One signed native-push action. The routing token is never formatted or
/// logged; it exists only inside the request body.
enum EnrollmentCommand {
    Status,
    Enable { token: String, actions: bool },
    Disable,
    SetActions(bool),
}

impl EnrollmentCommand {
    fn request(&self) -> serde_json::Value {
        match self {
            Self::Status => json!({"action": "native_push_status"}),
            Self::Enable { token, actions } => {
                let mut request = json!({
                    "action": "native_push_enable",
                    "provider": "fcm",
                    "routing_token": token,
                });
                if *actions {
                    request["approval_actions"] = json!(true);
                }
                request
            }
            Self::Disable => json!({"action": "native_push_disable"}),
            Self::SetActions(enabled) => json!({
                "action": "native_push_fcm_action_mode",
                "enabled": enabled,
            }),
        }
    }

    fn is_enable(&self) -> bool {
        matches!(self, Self::Enable { .. })
    }

    fn is_disable(&self) -> bool {
        matches!(self, Self::Disable)
    }

    async fn run(self, client: PairedClient) -> io::Result<HostReply> {
        let runtime = client::runtime()?;
        if matches!(self, Self::Status) {
            return parse_status(runtime.block_on(approval_routing::read_status(&client))?);
        }
        let mut reply = parse_status(runtime.block_on(client.settings(self.request()))?)?;
        if reply.status == HostStatus::NotConfigured
            && let Self::Enable {
                token,
                actions: true,
            } = &self
        {
            // The host declined the action mode before writing. Restore tray
            // enrollment if the relay was replaced during a token refresh.
            let tray = Self::Enable {
                token: token.clone(),
                actions: false,
            };
            reply = parse_status(runtime.block_on(client.settings(tray.request()))?)?;
        }
        if self.is_enable()
            && reply.status == HostStatus::Enabled
            && let Ok(reply) = runtime.block_on(approval_routing::read_status(&client))
        {
            return parse_status(reply);
        }
        Ok(reply)
    }
}

struct HostReply {
    status: HostStatus,
    hint: Option<PairingHint>,
    actions: Option<bool>,
}

fn parse_status(reply: serde_json::Value) -> io::Result<HostReply> {
    let status = match reply["status"].as_str() {
        Some("not_configured") => HostStatus::NotConfigured,
        Some("disabled") => HostStatus::Disabled,
        Some("pending") => HostStatus::Pending,
        Some("enabled") => HostStatus::Enabled,
        _ => {
            return Err(io::Error::other(
                "The host returned an unknown approval alert status.",
            ));
        }
    };
    let actions = if matches!(status, HostStatus::Enabled | HostStatus::Pending) {
        reply["fcm_approval_actions"].as_bool()
    } else {
        None
    };
    Ok(HostReply {
        status,
        hint: approval_routing::status_hint(&reply),
        actions,
    })
}

#[derive(Default)]
pub(super) struct Alerts {
    binding: Option<String>,
    generation: u64,
    on: bool,
    /// `None` before the first signed status read, or after it failed.
    host: Option<HostStatus>,
    host_checked: bool,
    /// The host's FCM mode. Pending replies carry the requested mode.
    actions: Option<bool>,
    permission: Option<NotificationPermission>,
    token: Option<RegistrationId>,
    /// A Firebase installation id was registered and submitted for this
    /// pairing. It prevents a successful enable from starting registration
    /// again on the next sync.
    registered: bool,
    registering: bool,
    permission_attempt: Option<Attempt>,
    registration_attempt: Option<Attempt>,
    revocation: Revocation,
    /// Owns the single in-flight host request and its busy flag.
    enrollment: u64,
    busy: bool,
    /// The host's optional typed session-alert opt-in. `Unknown` and
    /// `Unsupported` both hide the control; only `Unknown` is retried.
    session_alerts: SessionAlerts,
    session_alerts_request: u64,
    session_alerts_busy: bool,
    session_alerts_error: Option<&'static str>,
    session_alerts_task: Option<Task<()>>,
    /// A manual check asked for a fresh capability read. It is kept until the
    /// read can start, so a write already in flight is never replaced.
    session_alerts_refresh: bool,
    /// The host's record of which kinds this phone wants, once read.
    preferences: Option<Preferences>,
    preferences_busy: bool,
    preferences_task: Option<Task<()>>,
    error: Option<&'static str>,
    checks_remaining: u8,
    task: Option<Task<()>>,
    poll: Option<Task<()>>,
    disable_retry: Option<Task<()>>,
}

impl Alerts {
    fn for_confirmed_tap(identity: &str, intent: Intent) -> Option<Self> {
        intent.on.then(|| Self {
            binding: Some(identity.into()),
            generation: android_alerts::next_generation(intent.generation),
            on: true,
            host: Some(HostStatus::Enabled),
            host_checked: true,
            ..Self::default()
        })
    }

    fn configured(&self) -> bool {
        matches!(
            self.host,
            Some(HostStatus::Disabled | HostStatus::Pending | HostStatus::Enabled)
        )
    }

    fn can_disable(&self) -> bool {
        self.on || matches!(self.host, Some(HostStatus::Pending | HostStatus::Enabled))
    }

    fn status(&self) -> &'static str {
        if let Some(error) = self.error {
            return error;
        }
        if self.busy || self.registering || !self.host_checked {
            return "Checking notifications…";
        }
        if self.on && self.permission == Some(NotificationPermission::Denied) {
            return "Allow notifications for OX Mobile in Android Settings.";
        }
        match self.host {
            Some(HostStatus::NotConfigured) => {
                "Push alerts are off on this host. Turn them on under Host push service."
            }
            None => "This host does not offer notifications. Update OX on the host.",
            Some(HostStatus::Enabled) if !self.on => {
                "Off on this phone. Check again to update the host."
            }
            Some(HostStatus::Enabled)
                if self.on
                    && self
                        .permission
                        .is_some_and(NotificationPermission::allows_alerts) =>
            {
                "On"
            }
            Some(HostStatus::Enabled) => "Enabled on the host. Check this phone's settings.",
            Some(HostStatus::Pending) => "Waiting for confirmation from the host relay.",
            Some(HostStatus::Disabled) if self.on && self.registered => {
                "This host stopped sending notifications. Turn them off and on again to fix it."
            }
            Some(HostStatus::Disabled) if self.on => "Turning on…",
            _ => "Off",
        }
    }
}

impl Mobile {
    pub(super) fn approval_alerts_enabled(&self) -> bool {
        self.alerts.on
    }

    pub(super) fn android_alerts_controls(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::get(cx);
        let alerts = &self.alerts;
        let (pill_tone, pill_label) = if alerts.error.is_some() {
            (Tone::Error, "ERROR")
        } else if alerts.busy || alerts.registering || !alerts.host_checked {
            (Tone::Accent, "CHECKING")
        } else if alerts.on && alerts.permission == Some(NotificationPermission::Denied) {
            (Tone::Warning, "DENIED")
        } else {
            match alerts.host {
                Some(HostStatus::Enabled)
                    if alerts.on
                        && alerts
                            .permission
                            .is_some_and(NotificationPermission::allows_alerts) =>
                {
                    (Tone::Success, "ON")
                }
                Some(HostStatus::Pending) => (Tone::Warning, "PENDING"),
                Some(HostStatus::Enabled) => (Tone::Warning, "CHECK PHONE"),
                Some(HostStatus::Disabled) if alerts.on && alerts.registered => {
                    (Tone::Warning, "RE-ENROLL")
                }
                Some(HostStatus::Disabled) if alerts.on => (Tone::Accent, "ENABLING"),
                Some(HostStatus::NotConfigured) => (Tone::Muted, "UNCONFIGURED"),
                _ => (Tone::Muted, "OFF"),
            }
        };
        let toggle = if alerts.can_disable() {
            button("turn-off-android-approval-alerts", "Turn off").on_click(cx.listener(
                |app, _, window, cx| {
                    app.set_android_alerts(false, window, cx);
                },
            ))
        } else {
            arcade::primary_keycap(button("turn-on-android-approval-alerts", "Turn on"), p)
                .disabled(!alerts.configured() || alerts.busy)
                .on_click(cx.listener(|app, _, window, cx| {
                    app.set_android_alerts(true, window, cx);
                }))
        };
        let status_text = alerts.status();
        let needs_banner = alerts.error.is_some()
            || (alerts.on && alerts.permission == Some(NotificationPermission::Denied));
        let show_session_alerts = alerts.on
            && alerts.host == Some(HostStatus::Enabled)
            && alerts
                .permission
                .is_some_and(NotificationPermission::allows_alerts)
            && alerts.session_alerts.shows_control();
        arcade::card(p)
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(arcade::eyebrow(p, Tone::Accent, "NOTIFICATIONS", cx))
                    .child(arcade::status_pill(p, pill_tone, pill_label, cx)),
            )
            .child(div().text_sm().text_color(rgb(p.muted)).child(
                if alerts.session_alerts.shows_control() {
                    "Get a notification when this host needs you or a session ends."
                } else {
                    "Get a notification when this host needs you."
                },
            ))
            .when(needs_banner, |card| {
                if alerts.error.is_some() {
                    card.child(arcade::banner_dismiss(
                        p,
                        pill_tone,
                        "ALERT ERROR",
                        status_text,
                        "dismiss-android-alert-error",
                        cx.listener(|app, _, _, cx| {
                            app.alerts.error = None;
                            cx.notify();
                        }),
                        cx,
                    ))
                } else {
                    card.child(arcade::banner(
                        p,
                        pill_tone,
                        "ANDROID PERMISSION",
                        status_text,
                        cx,
                    ))
                }
            })
            .when(!needs_banner, |card| {
                card.child(div().text_sm().text_color(rgb(p.fg)).child(status_text))
            })
            .when_some(
                alerts.actions.filter(|enabled| {
                    alerts.on
                        && alerts.host == Some(HostStatus::Enabled)
                        && (*enabled || supports_approval_buttons())
                }),
                |card, enabled| {
                    card.child(
                        div()
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .min_h(px(arcade::TOUCH_TARGET))
                                    .child(
                                        Switch::new("toggle-android-approval-buttons")
                                            .label("Allow and Deny buttons")
                                            .checked(enabled)
                                            .disabled(alerts.busy)
                                            .on_change(cx.listener(
                                                move |app, _: &bool, window, cx| {
                                                    if !app.alerts.busy
                                                        && app.alerts.on
                                                        && app.alerts.host
                                                            == Some(HostStatus::Enabled)
                                                        && app.alerts.actions == Some(enabled)
                                                    {
                                                        app.alerts.checks_remaining = 4;
                                                        app.enroll_android(
                                                            EnrollmentCommand::SetActions(!enabled),
                                                            window,
                                                            cx,
                                                        );
                                                    }
                                                },
                                            )),
                                    ),
                            )
                            .child(div().text_xs().text_color(rgb(p.muted)).child(
                                "Allow or deny from a notification after unlocking your phone.",
                            )),
                    )
                },
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .child(toggle)
                    .when(
                        alerts.on
                            && alerts.permission == Some(NotificationPermission::NotRequested),
                        |row| {
                            row.child(
                                arcade::primary_keycap(
                                    button("allow-android-notifications", "Allow notifications"),
                                    p,
                                )
                                .on_click(cx.listener(
                                    |app, _, window, cx| {
                                        app.request_android_permission(window, cx);
                                    },
                                )),
                            )
                        },
                    )
                    .child(
                        button("check-android-approval-alert-status", "Check again")
                            .disabled(alerts.busy)
                            .on_click(cx.listener(|app, _, window, cx| {
                                app.check_android_alerts(window, cx);
                            })),
                    ),
            )
            .when_some(
                alerts
                    .preferences
                    .filter(|_| alerts.on && alerts.host == Some(HostStatus::Enabled)),
                |card, preferences| {
                    card.child(arcade::section_rule(p, "NOTIFY ME ABOUT", cx))
                        .child(alert_choices::row(
                            preferences,
                            AlertEvent::offered(alerts.session_alerts.is_on()),
                            alerts.preferences_busy,
                            |app, change, window, cx| {
                                app.android_alert_preferences(Some(change), window, cx);
                            },
                            cx,
                        ))
                },
            )
            .when(show_session_alerts, |card| {
                let on = alerts.session_alerts.is_on();
                let busy = alerts.session_alerts_busy || alerts.busy;
                card.child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .min_h(px(arcade::TOUCH_TARGET))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .flex_1()
                                .min_w_0()
                                .child(
                                    div()
                                        .text_sm()
                                        .text_color(rgb(p.fg))
                                        .child("Session alerts"),
                                )
                                .child(div().text_xs().text_color(rgb(p.muted)).child(
                                    if alerts.session_alerts == SessionAlerts::Paused {
                                        "Paused until this host can deliver alerts."
                                    } else {
                                        "Also when a session finishes, fails or reaches its goal."
                                    },
                                )),
                        )
                        .child(
                            Switch::new("android-session-alerts")
                                .accessibility_label("Session alerts")
                                .checked(on)
                                .disabled(busy)
                                .on_change(cx.listener(|app, on: &bool, window, cx| {
                                    arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                                    app.set_session_alerts(*on, window, cx);
                                })),
                        ),
                )
            })
            .when_some(alerts.session_alerts_error, |card, error| {
                card.child(arcade::banner_dismiss(
                    p,
                    Tone::Error,
                    "ALERT ERROR",
                    error,
                    "dismiss-android-session-alerts-error",
                    cx.listener(|app, _, _, cx| {
                        app.alerts.session_alerts_error = None;
                        cx.notify();
                    }),
                    cx,
                ))
            })
    }

    /// Read which kinds this phone gets, or change one. Every alert follows
    /// this record on the host, whichever provider delivers it.
    fn android_alert_preferences(
        &mut self,
        change: Option<(AlertEvent, bool)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let binding = client.local_pairing_id().to_owned();
        if self.alerts.binding.as_deref() != Some(binding.as_str()) || self.alerts.preferences_busy
        {
            return;
        }
        self.alerts.preferences_busy = true;
        let task = cx.background_spawn(async move { alert_settings::preferences(&client, change) });
        self.alerts.preferences_task = Some(cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |app, _, cx| {
                if app.alerts.binding.as_deref() != Some(binding.as_str())
                    || app
                        .client
                        .as_ref()
                        .is_none_or(|client| client.local_pairing_id() != binding)
                {
                    return;
                }
                app.alerts.preferences_busy = false;
                match result {
                    Ok(preferences) => app.alerts.preferences = Some(preferences),
                    // A failed read leaves the kinds hidden; a failed change
                    // leaves them as they were and says so.
                    Err(_) if change.is_some() => {
                        app.alerts.error = Some("Could not change this host's alert preferences.");
                    }
                    Err(_) => {}
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    /// Bind the saved preference to the current pairing and ask the host for
    /// its own status. This reads the permission without prompting.
    pub(super) fn bind_android_alerts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.alerts = Alerts::default();
        let Some(client) = self.client.clone() else {
            return;
        };
        let pairing = client.local_pairing_id().to_owned();
        let mut alerts = Alerts {
            binding: Some(pairing.clone()),
            ..Alerts::default()
        };
        match Intent::load(&pairing) {
            Ok(Some(intent)) => {
                // Advance the lifecycle even when the saved preference is
                // reused, so a task from an earlier bind cannot complete into
                // this one.
                alerts.generation = android_alerts::next_generation(intent.generation);
                alerts.on = intent.on;
                alerts.permission = Some(android_fcm::notification_permission());
            }
            Ok(None) => {}
            Err(_) => {
                alerts.error = Some("Could not read approval alert settings on this phone.");
            }
        }
        if !alerts.on {
            // A saved opt-out still owes the host a revocation, including
            // one whose earlier retry budget expired in a prior session.
            alerts.revocation.begin();
        }
        self.alerts = alerts;
        if self.alerts.error.is_none() {
            self.check_android_alerts(window, cx);
        }
    }

    pub(super) fn bind_tapped_alerts(&mut self, identity: &str) {
        if self
            .client
            .as_ref()
            .is_none_or(|client| client.local_pairing_id() != identity)
            || (self.alerts.binding.as_deref() == Some(identity) && self.alerts.on)
        {
            return;
        }
        if let Ok(Some(intent)) = Intent::load(identity)
            && let Some(mut alerts) = Alerts::for_confirmed_tap(identity, intent)
        {
            alerts.permission = Some(android_fcm::notification_permission());
            self.alerts = alerts;
        }
    }

    /// Invalidate every pending alert task before a pairing is removed.
    pub(super) fn clear_android_alerts(&mut self) {
        self.alerts = Alerts::default();
    }

    pub(super) fn android_alert_events(
        &mut self,
        events: Vec<Event>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        for event in events {
            match event {
                Event::NotificationPermission {
                    operation,
                    permission,
                } => {
                    if !self.accept_permission_attempt(operation) {
                        continue;
                    }
                    self.alerts.permission = Some(permission);
                    if permission == NotificationPermission::Unknown {
                        self.alerts.error =
                            Some("Could not check Android notification permission.");
                    } else {
                        // An allowed permission continues enrollment; a
                        // denial makes an already-enabled host stop delivery.
                        self.sync_android_alerts(window, cx);
                    }
                }
                Event::Registered { operation, id } => {
                    if !self.accept_registration_attempt(operation) || !self.alerts.on {
                        continue;
                    }
                    self.alerts.registering = false;
                    self.alerts.registered = true;
                    self.alerts.token = Some(id);
                    self.alerts.error = None;
                    self.sync_android_alerts(window, cx);
                }
                Event::RegistrationFailed { operation, .. } => {
                    if self.accept_registration_attempt(operation) {
                        self.alerts.registering = false;
                        if self.alerts.on {
                            self.alerts.error =
                                Some("This Android build could not register for approval alerts.");
                        }
                    } else if self.alert_installation_cleanup.finish(operation) {
                        // The local opt-out stands even when the Firebase
                        // unregistration failed. It no longer blocks the
                        // current intent, so continue it.
                        self.sync_android_alerts(window, cx);
                    }
                }
                Event::Unregistered { operation } => {
                    if !self.alert_installation_cleanup.finish(operation) {
                        continue;
                    }
                    // The local unregistration finished. Continue whatever
                    // the current intent is: register for a new opt-in, or
                    // retry the host revocation for an opt-out.
                    self.sync_android_alerts(window, cx);
                }
                // The SDK's untagged callback is a refresh hint only (including
                // FCM token rotation). It carries no operation, so it can never
                // be accepted as an enrollment completion; instead clear our
                // cached registration flag and trigger a status refresh so
                // `sync_android_alerts` fetches and sends the rotated token.
                Event::RegistrationHint => {
                    if self.alerts.on
                        && !self.alerts.busy
                        && self.alerts.registration_attempt.is_none()
                        && !self.alert_installation_cleanup.pending()
                    {
                        self.alerts.registered = false;
                        self.alerts.token = None;
                        self.check_android_alerts(window, cx);
                    }
                }
                // Taps never reach this pump, but ignoring them here keeps
                // the settings path from acting on an alert.
                Event::ApprovalRef(_) | Event::SessionAlert(_) => {}
            }
        }
        cx.notify();
    }

    fn set_android_alerts(&mut self, on: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            return;
        };
        if on && !self.alerts.configured() {
            return;
        }
        let pairing = client.local_pairing_id().to_owned();
        let generation = android_alerts::next_generation(self.alerts.generation);
        if (Intent { generation, on }).save(&pairing).is_err() {
            self.alerts.error = Some("Could not save approval alert settings on this phone.");
            cx.notify();
            return;
        }
        self.alerts.binding = Some(pairing.clone());
        if !on {
            self.interrupt_tap();
        }
        self.save_alert_routing_hint(None);
        self.alerts.generation = generation;
        self.alerts.on = on;
        self.alerts.error = None;
        self.alerts.token = None;
        self.alerts.registered = false;
        self.alerts.registering = false;
        self.alerts.permission_attempt = None;
        self.alerts.registration_attempt = None;
        self.alerts.checks_remaining = 0;
        self.alerts.poll = None;
        self.alerts.disable_retry = None;
        self.alerts.session_alerts = SessionAlerts::default();
        self.alerts.session_alerts_request = 0;
        self.alerts.session_alerts_busy = false;
        self.alerts.session_alerts_error = None;
        self.alerts.session_alerts_task = None;
        self.alerts.session_alerts_refresh = false;
        if on {
            // The new opt-in replaces any host revocation that was still
            // owed. An in-flight local unregistration is deliberately kept:
            // registration waits for it below.
            self.alerts.revocation.settled();
            self.prompt_or_sync_android(window, cx);
        } else {
            self.alerts.revocation.begin();
            // Firebase unregister applies to every host on this phone.
            // The signed disable below always applies to this pairing.
            if Intent::may_unregister(&pairing) {
                let operation = android_fcm::next_operation();
                if self.alert_installation_cleanup.begin(operation) {
                    android_fcm::unregister(operation);
                }
            }
            self.sync_android_alerts(window, cx);
        }
        cx.notify();
    }

    pub(super) fn check_android_alerts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(client) = self.client.as_ref() else {
            return;
        };
        if self.alerts.binding.as_deref() != Some(client.local_pairing_id()) {
            return;
        }
        // A manual check refreshes the session-alert capability too. If a
        // preference write is in flight, the read waits for it instead of
        // replacing its completion.
        self.alerts.session_alerts_refresh = true;
        if self.alerts.busy {
            self.refresh_android_permission();
            return;
        }
        self.alerts.error = None;
        self.refresh_android_permission();
        if self.alerts.on {
            self.alerts.checks_remaining = 4;
        }
        self.enroll_android(EnrollmentCommand::Status, window, cx);
    }

    /// Read the host's session-alert capability when a check asked for it, or
    /// when this lifecycle has not read it yet. A read already in flight is
    /// never replaced, so a manual check cannot discard an in-flight write.
    fn refresh_session_alerts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.alerts.session_alerts_refresh && !self.alerts.session_alerts.needs_read() {
            return;
        }
        self.read_session_alerts(window, cx);
    }

    /// Read whether this host can deliver typed session alerts and its stored
    /// opt-in. A known opt-in can still be turned off after support changes.
    fn read_session_alerts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let binding = client.local_pairing_id().to_owned();
        if self.alerts.binding.as_deref() != Some(binding.as_str())
            || self.alerts.busy
            || self.alerts.session_alerts_busy
            || !self.alerts.on
            || self.alerts.host != Some(HostStatus::Enabled)
        {
            return;
        }
        self.alerts.session_alerts_refresh = false;
        let generation = self.alerts.generation;
        let request = next_session_alerts();
        self.alerts.session_alerts_request = request;
        self.alerts.session_alerts_busy = true;
        self.alerts.session_alerts_error = None;
        let task = cx.background_spawn(async move { session_alerts(&client, None) });
        self.alerts.session_alerts_task = Some(cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |app, _, cx| {
                if app.alerts.session_alerts_request != request
                    || app.alerts.generation != generation
                {
                    return;
                }
                if app
                    .client
                    .as_ref()
                    .is_none_or(|client| client.local_pairing_id() != binding)
                {
                    return;
                }
                app.alerts.session_alerts_busy = false;
                app.alerts.session_alerts = match result {
                    Ok(reply) => SessionAlerts::from_read(reply),
                    Err(_) => app.alerts.session_alerts.after_failed_read(),
                };
                cx.notify();
            });
        }));
        cx.notify();
    }

    /// Change only the host's per-phone session-alert opt-in. The local
    /// enrollment, permission and per-event choices are untouched.
    fn set_session_alerts(&mut self, on: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let binding = client.local_pairing_id().to_owned();
        if self.alerts.binding.as_deref() != Some(binding.as_str())
            || self.alerts.busy
            || self.alerts.session_alerts_busy
            || !self.alerts.on
            || self.alerts.host != Some(HostStatus::Enabled)
            || !self.alerts.session_alerts.can_change_to(on)
        {
            return;
        }
        let generation = self.alerts.generation;
        let request = next_session_alerts();
        self.alerts.session_alerts_request = request;
        self.alerts.session_alerts_busy = true;
        self.alerts.session_alerts_error = None;
        let task = cx.background_spawn(async move { session_alerts(&client, Some(on)) });
        self.alerts.session_alerts_task = Some(cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |app, window, cx| {
                if app.alerts.session_alerts_request != request
                    || app.alerts.generation != generation
                {
                    return;
                }
                if app
                    .client
                    .as_ref()
                    .is_none_or(|client| client.local_pairing_id() != binding)
                {
                    return;
                }
                app.alerts.session_alerts_busy = false;
                match result {
                    Ok(reply) => {
                        app.alerts.session_alerts = SessionAlerts::from_read(reply);
                        if on && !reply.support {
                            app.alerts.session_alerts_error =
                                Some("This host cannot deliver session alerts right now.");
                        } else if reply.enabled != on {
                            app.alerts.session_alerts_error =
                                Some("Could not change session alerts for this host.");
                        }
                    }
                    Err(_) => {
                        app.alerts.session_alerts_error =
                            Some("Could not change session alerts for this host.");
                    }
                }
                app.refresh_session_alerts(window, cx);
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn refresh_android_permission(&mut self) {
        // A check abandons a registration whose callback never arrived. The
        // next sync starts a new register call with a new operation id, so a
        // late completion for the abandoned one can no longer match.
        self.alerts.registering = false;
        self.alerts.registration_attempt = None;
        if self.alerts.on {
            self.alerts.permission = Some(android_fcm::notification_permission());
        }
    }

    /// The only path that shows the Android permission prompt. It is reached
    /// from the explicit opt-in button and from the follow-up allow button.
    fn prompt_or_sync_android(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let permission = android_fcm::notification_permission();
        self.alerts.permission = Some(permission);
        match permission {
            NotificationPermission::NotRequired | NotificationPermission::Granted => {
                self.sync_android_alerts(window, cx);
            }
            NotificationPermission::NotRequested => {
                self.request_android_permission(window, cx);
            }
            NotificationPermission::Denied => {
                // Keep the local opt-in visible so the user can allow the
                // permission later, but stop host delivery now.
                self.sync_android_alerts(window, cx);
            }
            NotificationPermission::Unknown => {
                self.alerts.error = Some("Could not check Android notification permission.");
            }
        }
        cx.notify();
    }

    fn request_android_permission(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        let Some(client) = self.client.as_ref() else {
            return;
        };
        // One prompt is enough. A second request would replace the attempt
        // the first prompt still has to complete, and Java would report only
        // the second as Unknown.
        if self.alerts.permission_attempt.is_some() {
            return;
        }
        let operation = android_fcm::next_operation();
        self.alerts.permission_attempt = Some(Attempt::new(
            client.local_pairing_id().to_owned(),
            self.alerts.generation,
            operation,
        ));
        android_fcm::request_notification_permission(operation);
        cx.notify();
    }

    fn accept_permission_attempt(&mut self, operation: u64) -> bool {
        let Some(client) = self.client.as_ref() else {
            return false;
        };
        let binding = client.local_pairing_id().to_owned();
        let generation = self.alerts.generation;
        match self.alerts.permission_attempt.as_ref() {
            Some(attempt) if attempt.matches(&binding, generation, operation) => {
                self.alerts.permission_attempt = None;
                true
            }
            _ => false,
        }
    }

    fn accept_registration_attempt(&mut self, operation: u64) -> bool {
        if !self.alerts.on {
            return false;
        }
        let Some(client) = self.client.as_ref() else {
            return false;
        };
        let binding = client.local_pairing_id().to_owned();
        let generation = self.alerts.generation;
        match self.alerts.registration_attempt.as_ref() {
            Some(attempt) if attempt.matches(&binding, generation, operation) => {
                self.alerts.registration_attempt = None;
                true
            }
            _ => false,
        }
    }

    fn sync_android_alerts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.alerts.busy
            || self.client.as_ref().is_none_or(|client| {
                self.alerts.binding.as_deref() != Some(client.local_pairing_id())
            })
        {
            return;
        }
        if !self.alerts.on {
            if matches!(
                self.alerts.host,
                Some(HostStatus::Disabled | HostStatus::NotConfigured)
            ) {
                // Nothing is enrolled on the host, so the local opt-out no
                // longer owes it a revocation.
                self.alerts.revocation.settled();
            } else {
                // Send the revocation even before the first status read: the
                // local opt-out already stands, and an explicit turn-off must
                // not wait for a status call that may be what failed.
                self.enroll_android(EnrollmentCommand::Disable, window, cx);
            }
            return;
        }
        if self.alerts.permission == Some(NotificationPermission::Denied) {
            if self.alerts.host != Some(HostStatus::Disabled) {
                self.enroll_android(EnrollmentCommand::Disable, window, cx);
            }
            return;
        }
        if !self.alerts.configured()
            || !self
                .alerts
                .permission
                .is_some_and(NotificationPermission::allows_alerts)
        {
            return;
        }
        if self.alerts.host == Some(HostStatus::Pending) {
            return;
        }
        if let Some(token) = self.alerts.token.clone() {
            self.alerts.checks_remaining = 4;
            self.enroll_android(
                EnrollmentCommand::Enable {
                    token: token.as_str().to_owned(),
                    actions: self.alerts.actions == Some(true) && supports_approval_buttons(),
                },
                window,
                cx,
            );
        } else if !self.alerts.registered
            && !self.alerts.registering
            && self.alerts.registration_attempt.is_none()
            && !self.alert_installation_cleanup.pending()
        {
            let Some(binding) = self
                .client
                .as_ref()
                .map(|client| client.local_pairing_id().to_owned())
            else {
                return;
            };
            let operation = android_fcm::next_operation();
            self.alerts.registering = true;
            self.alerts.registration_attempt =
                Some(Attempt::new(binding, self.alerts.generation, operation));
            android_fcm::register(operation);
        }
    }

    fn enroll_android(
        &mut self,
        command: EnrollmentCommand,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if matches!(command, EnrollmentCommand::SetActions(true)) && !supports_approval_buttons() {
            return;
        }
        let Some(client) = self.client.clone() else {
            return;
        };
        let binding = client.local_pairing_id().to_owned();
        let generation = self.alerts.generation;
        let enabling = command.is_enable();
        let disabling = command.is_disable();
        let setting_actions = matches!(command, EnrollmentCommand::SetActions(_));
        let enrollment = next_enrollment();
        self.alerts.enrollment = enrollment;
        self.alerts.busy = true;
        let task = cx.background_spawn(async move { command.run(client).await });
        self.alerts.task = Some(cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |app, window, cx| {
                // Only the request that owns the busy flag may release it.
                // The settings state may have been replaced entirely while
                // this request was in flight, and its replacement owns a
                // different enrollment.
                if app.alerts.enrollment != enrollment {
                    return;
                }
                // The single in-flight request always releases the busy flag,
                // even when the pairing or generation it belonged to has
                // since been replaced. Otherwise a toggle during a slow host
                // call would leave every later sync blocked behind a
                // completion that no longer applies.
                app.alerts.busy = false;
                if app
                    .client
                    .as_ref()
                    .is_none_or(|client| client.local_pairing_id() != binding)
                {
                    cx.notify();
                    return;
                }
                if app.alerts.generation != generation {
                    app.alerts.host = HostStatus::after_superseded_request(
                        app.alerts.host,
                        enabling,
                        app.alerts.on,
                    );
                    app.sync_android_alerts(window, cx);
                    cx.notify();
                    return;
                }
                match result {
                    Ok(HostReply {
                        status,
                        hint,
                        actions,
                    }) => {
                        if status != HostStatus::Pending {
                            app.save_alert_routing_hint(
                                hint.filter(|_| app.approval_alerts_enabled()),
                            );
                        }
                        app.alerts.host = Some(status);
                        app.alerts.actions = actions;
                        app.alerts.host_checked = true;
                        app.alerts.error = None;
                        if enabling && app.alerts.on {
                            app.alerts.token = None;
                        }
                        if disabling && !app.alerts.on {
                            app.alerts.revocation.settled();
                        }
                        if status == HostStatus::Pending && app.alerts.on {
                            app.poll_pending_android_alerts(window, cx);
                        }
                        app.sync_android_alerts(window, cx);
                        if status == HostStatus::Enabled
                            && !app.alerts.busy
                            && app.alerts.on
                            && app
                                .alerts
                                .permission
                                .is_some_and(NotificationPermission::allows_alerts)
                        {
                            app.refresh_session_alerts(window, cx);
                            if app.alerts.preferences.is_none() {
                                app.android_alert_preferences(None, window, cx);
                            }
                        }
                    }
                    Err(error) => {
                        if error.kind() == io::ErrorKind::PermissionDenied {
                            app.save_alert_routing_hint(None);
                        }
                        app.alerts.host_checked = true;
                        app.alerts.error = Some(if setting_actions {
                            if error.kind() == io::ErrorKind::Unsupported {
                                "This host's push relay does not support approval buttons."
                            } else {
                                "Could not change approval buttons for this host."
                            }
                        } else {
                            "Could not reach this host's approval alert settings."
                        });
                        if !app.alerts.on && app.alerts.revocation.is_pending() {
                            // The local opt-out is already in effect. Retry
                            // the host revocation independently instead of
                            // leaving the host enabled until the next bind.
                            // This also covers a failed status read: the
                            // retry sync sends the revocation itself when
                            // the first status call could not be reached.
                            app.retry_android_disable(window, cx);
                        }
                    }
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    /// Schedule one bounded retry of a host revocation whose call failed.
    fn retry_android_disable(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.alerts.on || !self.alerts.revocation.is_pending() {
            return;
        }
        if !self.alerts.revocation.failed() {
            return;
        }
        let pause = cx.background_executor().timer(Duration::from_secs(2));
        self.alerts.disable_retry = Some(cx.spawn_in(window, async move |this, cx| {
            pause.await;
            let _ = this.update_in(cx, |app, window, cx| {
                if !app.alerts.on && !app.alerts.busy && app.alerts.revocation.is_pending() {
                    app.sync_android_alerts(window, cx);
                }
            });
        }));
    }

    fn poll_pending_android_alerts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.alerts.on || self.alerts.checks_remaining == 0 {
            return;
        }
        let pause = cx.background_executor().timer(Duration::from_secs(2));
        self.alerts.poll = Some(cx.spawn_in(window, async move |this, cx| {
            pause.await;
            let _ = this.update_in(cx, |app, window, cx| {
                if app.alerts.on
                    && !app.alerts.busy
                    && app.alerts.host == Some(HostStatus::Pending)
                    && app.alerts.checks_remaining > 0
                {
                    app.alerts.checks_remaining -= 1;
                    app.enroll_android(EnrollmentCommand::Status, window, cx);
                }
            });
        }));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_negotiated_fcm_enrollment_claims_the_action_mode() {
        let ordinary = EnrollmentCommand::Enable {
            token: "test".into(),
            actions: false,
        };
        assert!(ordinary.request().get("approval_actions").is_none());
        let opted_in = EnrollmentCommand::Enable {
            token: "test".into(),
            actions: true,
        };
        assert_eq!(opted_in.request()["approval_actions"], true);
        assert_eq!(
            EnrollmentCommand::SetActions(false).request(),
            json!({
                "action": "native_push_fcm_action_mode", "enabled": false,
            })
        );
        for (status, mode, expected) in [
            ("enabled", json!(null), None),
            ("enabled", json!(false), Some(false)),
            ("enabled", json!(true), Some(true)),
            ("pending", json!(true), Some(true)),
            ("disabled", json!(true), None),
            ("enabled", json!("true"), None),
        ] {
            let reply =
                parse_status(json!({"status": status, "fcm_approval_actions": mode})).unwrap();
            assert_eq!(reply.actions, expected);
        }
    }

    #[test]
    fn confirmed_tap_binds_the_saved_android_intent_without_reconciling() {
        let mut intent = Intent {
            generation: 12,
            on: false,
        };
        assert!(Alerts::for_confirmed_tap("destination", intent).is_none());
        intent.on = true;
        let alerts = Alerts::for_confirmed_tap("destination", intent).unwrap();
        assert_eq!(alerts.binding.as_deref(), Some("destination"));
        assert_eq!(alerts.generation, 13);
        assert!(alerts.on && alerts.host_checked);
        assert!(alerts.host == Some(HostStatus::Enabled));
        assert!(alerts.registration_attempt.is_none() && alerts.permission_attempt.is_none());
        assert!(!alerts.busy && !alerts.revocation.is_pending());
    }
}
