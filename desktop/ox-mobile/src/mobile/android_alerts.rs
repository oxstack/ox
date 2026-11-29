//! Settings opt-in for native Android approval alerts.
//!
//! The local preference and the signed host enrollment are separate. A record
//! is bound to the exact local pairing id and carries a lifecycle generation;
//! every asynchronous completion and platform callback is checked against
//! both, so a late event cannot enroll this phone with another host.
//!
//! No Firebase registration, permission prompt or host request runs at
//! import time. `Turn on` is the only path that asks Android for the
//! notification permission, and registration follows only after that opt-in.
//! Approval taps never enter this state: the event pump drains control events
//! and leaves refs queued for their own handler.

use super::{Mobile, button, column};
use crate::{
    android_alerts::{self, Attempt, HostStatus, Intent},
    android_fcm::{self, Event, NotificationPermission, RegistrationId},
};
use gpui::{
    AppContext as _, Context, IntoElement, ParentElement as _, Styled as _, Task, Window, div,
    prelude::FluentBuilder,
};
use gpui_component::Disableable as _;
use ox_host_web::client::{self, PairedClient};
use serde_json::json;
use std::{io, time::Duration};

/// One signed native-push action. The routing token is never formatted or
/// logged; it exists only inside the request body.
enum EnrollmentCommand {
    Status,
    Enable(String),
    Disable,
}

impl EnrollmentCommand {
    fn request(&self) -> serde_json::Value {
        match self {
            Self::Status => json!({"action": "native_push_status"}),
            Self::Enable(token) => json!({
                "action": "native_push_enable",
                "provider": "fcm",
                "routing_token": token,
            }),
            Self::Disable => json!({"action": "native_push_disable"}),
        }
    }

    fn is_enable(&self) -> bool {
        matches!(self, Self::Enable(_))
    }

    fn is_disable(&self) -> bool {
        matches!(self, Self::Disable)
    }

    async fn run(self, client: PairedClient) -> io::Result<HostStatus> {
        let reply = client::runtime()?.block_on(client.settings(self.request()))?;
        match reply["status"].as_str() {
            Some("not_configured") => Ok(HostStatus::NotConfigured),
            Some("disabled") => Ok(HostStatus::Disabled),
            Some("pending") => Ok(HostStatus::Pending),
            Some("enabled") => Ok(HostStatus::Enabled),
            _ => Err(io::Error::other(
                "The host returned an unknown approval alert status.",
            )),
        }
    }
}

#[derive(Default)]
pub(super) struct Alerts {
    binding: Option<String>,
    generation: u64,
    on: bool,
    /// `None` before the first signed status read, or after it failed.
    host: Option<HostStatus>,
    host_checked: bool,
    permission: Option<NotificationPermission>,
    token: Option<RegistrationId>,
    /// A Firebase installation id was registered and submitted for this
    /// pairing. It prevents a successful enable from starting registration
    /// again on the next sync.
    registered: bool,
    registering: bool,
    permission_attempt: Option<Attempt>,
    registration_attempt: Option<Attempt>,
    disable_requested: bool,
    busy: bool,
    error: Option<&'static str>,
    checks_remaining: u8,
    task: Option<Task<()>>,
    poll: Option<Task<()>>,
}

impl Alerts {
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
            return "Checking approval alerts…";
        }
        if self.on && self.permission == Some(NotificationPermission::Denied) {
            return "Allow notifications for OX Mobile in Android Settings.";
        }
        match self.host {
            Some(HostStatus::NotConfigured) => "This host has not configured push alerts.",
            None => "This host does not offer approval alerts.",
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
                "Delivery is off on the host. Turn off, then turn on to enroll again."
            }
            Some(HostStatus::Disabled) if self.on => "Turning on…",
            _ => "Off",
        }
    }
}

impl Mobile {
    pub(super) fn android_alerts_controls(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let alerts = &self.alerts;
        let toggle = if alerts.can_disable() {
            button("turn-off-android-approval-alerts", "Turn off").on_click(cx.listener(
                |app, _, window, cx| {
                    app.set_android_alerts(false, window, cx);
                },
            ))
        } else {
            button("turn-on-android-approval-alerts", "Turn on")
                .disabled(!alerts.configured() || alerts.busy)
                .on_click(cx.listener(|app, _, window, cx| {
                    app.set_android_alerts(true, window, cx);
                }))
        };
        column()
            .gap_1()
            .child(
                div()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .child("Approval alerts"),
            )
            .child("Get a notification when this host needs your approval.")
            .child(div().text_sm().child(alerts.status()))
            .child(toggle)
            .when(
                alerts.on && alerts.permission == Some(NotificationPermission::NotRequested),
                |view| {
                    view.child(
                        button("allow-android-notifications", "Allow notifications").on_click(
                            cx.listener(|app, _, window, cx| {
                                app.request_android_permission(window, cx);
                            }),
                        ),
                    )
                },
            )
            .child(
                button("check-android-approval-alert-status", "Check again")
                    .disabled(alerts.busy)
                    .on_click(cx.listener(|app, _, window, cx| {
                        app.check_android_alerts(window, cx);
                    })),
            )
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
            Ok(None) => {
                // A record for another pairing is stale. Removing it keeps a
                // later re-pairing from seeing an older opt-in.
                let _ = Intent::clear();
            }
            Err(_) => {
                alerts.error = Some("Could not read approval alert settings on this phone.");
            }
        }
        self.alerts = alerts;
        if self.alerts.error.is_none() {
            self.check_android_alerts(window, cx);
        }
    }

    /// Invalidate every pending alert task before a pairing is removed.
    pub(super) fn clear_android_alerts(&mut self) {
        let _ = Intent::clear();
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
                Event::NotificationPermission(permission) => {
                    if !self.accept_permission_attempt() {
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
                Event::Registered(token) => {
                    let accepted = self.accept_registration_attempt();
                    self.alerts.registering = false;
                    if !accepted || !self.alerts.on {
                        continue;
                    }
                    self.alerts.registered = true;
                    self.alerts.token = Some(token);
                    self.sync_android_alerts(window, cx);
                }
                Event::RegistrationFailed(_) => {
                    if self.alerts.registration_attempt.take().is_some() {
                        self.alerts.registering = false;
                        if self.alerts.on {
                            self.alerts.error =
                                Some("This Android build could not register for approval alerts.");
                        }
                    }
                }
                // An opt-out starts this; it never changes the new intent.
                Event::Unregistered => {}
                // Taps never reach this pump, but ignoring one here keeps the
                // settings path from acting on an approval.
                Event::ApprovalRef(_) => {}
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
        self.alerts.binding = Some(pairing);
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
        if on {
            self.prompt_or_sync_android(window, cx);
        } else {
            self.alerts.disable_requested = true;
            // Stop the local Firebase registration as well as host delivery.
            // A failure here is irrelevant to the new opt-out.
            android_fcm::unregister();
            self.sync_android_alerts(window, cx);
        }
        cx.notify();
    }

    fn check_android_alerts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(client) = self.client.as_ref() else {
            return;
        };
        if self.alerts.binding.as_deref() != Some(client.local_pairing_id()) {
            return;
        }
        if self.alerts.busy {
            self.refresh_android_permission();
            return;
        }
        self.alerts.error = None;
        self.refresh_android_permission();
        self.enroll_android(EnrollmentCommand::Status, window, cx);
    }

    fn refresh_android_permission(&mut self) {
        // A check retries a registration whose callback never arrived. The
        // next sync starts one after the status reply, and a late callback
        // for the same pairing and generation is still accepted.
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
        self.alerts.permission_attempt = Some(Attempt::new(
            client.local_pairing_id().to_owned(),
            self.alerts.generation,
        ));
        android_fcm::request_notification_permission();
        cx.notify();
    }

    fn accept_permission_attempt(&mut self) -> bool {
        let Some(attempt) = self.alerts.permission_attempt.take() else {
            return false;
        };
        let Some(client) = self.client.as_ref() else {
            return false;
        };
        attempt.matches(client.local_pairing_id(), self.alerts.generation)
    }

    fn accept_registration_attempt(&mut self) -> bool {
        if !self.alerts.on {
            return false;
        }
        let Some(client) = self.client.as_ref() else {
            return false;
        };
        if let Some(attempt) = self.alerts.registration_attempt.take() {
            return attempt.matches(client.local_pairing_id(), self.alerts.generation);
        }
        // No register call is in flight. A later callback can only be a
        // rotation for the handshake this pairing already completed.
        self.alerts.registered
    }

    fn sync_android_alerts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.alerts.busy {
            return;
        }
        if std::mem::take(&mut self.alerts.disable_requested) {
            self.enroll_android(EnrollmentCommand::Disable, window, cx);
            return;
        }
        if !self.alerts.on {
            if self.alerts.configured() && self.alerts.host != Some(HostStatus::Disabled) {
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
        if let Some(token) = self.alerts.token.clone() {
            self.alerts.checks_remaining = 4;
            self.enroll_android(
                EnrollmentCommand::Enable(token.as_str().to_owned()),
                window,
                cx,
            );
        } else if !self.alerts.registered
            && !self.alerts.registering
            && self.alerts.registration_attempt.is_none()
        {
            let Some(binding) = self
                .client
                .as_ref()
                .map(|client| client.local_pairing_id().to_owned())
            else {
                return;
            };
            self.alerts.registering = true;
            self.alerts.registration_attempt = Some(Attempt::new(binding, self.alerts.generation));
            android_fcm::register();
        }
    }

    fn enroll_android(
        &mut self,
        command: EnrollmentCommand,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let binding = client.local_pairing_id().to_owned();
        let generation = self.alerts.generation;
        let enabling = command.is_enable();
        let disabling = command.is_disable();
        self.alerts.busy = true;
        let task = cx.background_spawn(async move { command.run(client).await });
        self.alerts.task = Some(cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |app, window, cx| {
                if app
                    .client
                    .as_ref()
                    .is_none_or(|client| client.local_pairing_id() != binding)
                    || app.alerts.generation != generation
                {
                    return;
                }
                app.alerts.busy = false;
                match result {
                    Ok(status) => {
                        app.alerts.host = Some(status);
                        app.alerts.host_checked = true;
                        app.alerts.error = None;
                        if enabling && app.alerts.on {
                            app.alerts.token = None;
                        }
                        if disabling {
                            app.alerts.disable_requested = false;
                        }
                        if status == HostStatus::Pending && app.alerts.on {
                            app.poll_pending_android_alerts(window, cx);
                        }
                        app.sync_android_alerts(window, cx);
                    }
                    Err(_) => {
                        app.alerts.host_checked = true;
                        app.alerts.error =
                            Some("Could not reach this host's approval alert settings.");
                        if disabling && !app.alerts.on {
                            app.alerts.disable_requested = true;
                        }
                    }
                }
                cx.notify();
            });
        }));
        cx.notify();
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
