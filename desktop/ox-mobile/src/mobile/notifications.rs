//! Setup for alerts from the currently paired host: the phone's opt-in, the
//! kinds of alert it wants, and the offer shown until it has chosen.

use super::{Mobile, Screen, button};
use crate::{
    alert_settings::{self, Change, Event, Preferences},
    arcade::{self, Palette, Tone},
    push::{
        self, AuthorizationOptions, AuthorizationStatus, DeviceToken, PushEvent,
        RegistrationOutcome,
        settings::{EnrollmentCommand, HostStatus, Intent},
    },
};
use gpui::{
    AnyElement, AppContext as _, Context, IntoElement, ParentElement as _, Styled as _, Task,
    Window, div, prelude::FluentBuilder, px, rgb,
};
use gpui_component::{Disableable as _, Selectable as _};
use std::time::Duration;

#[derive(Default)]
pub(super) struct Notifications {
    binding: Option<String>,
    routing_generation: u64,
    intent: Option<Intent>,
    host: Option<HostStatus>,
    authorization: Option<AuthorizationStatus>,
    token: Option<DeviceToken>,
    registering: bool,
    checked_permission: bool,
    permission_refresh_pending: bool,
    disable_requested: bool,
    busy: bool,
    error: Option<&'static str>,
    task: Option<Task<()>>,
    poll: Option<Task<()>>,
    checks_remaining: u8,
    /// The host's record of which kinds this phone wants, once read.
    preferences: Option<Preferences>,
    /// One preferences request at a time: a second edit waits for the first
    /// answer, which is what its control shows.
    preferences_busy: bool,
    preferences_task: Option<Task<()>>,
    host_push_task: Option<Task<()>>,
}

impl Notifications {
    fn for_confirmed_tap(identity: &str, opted_in: bool) -> Option<Self> {
        opted_in.then(|| Self {
            binding: Some(identity.into()),
            intent: Some(Intent::On),
            host: Some(HostStatus::Enabled),
            ..Self::default()
        })
    }

    fn configured(&self) -> bool {
        matches!(
            self.host,
            Some(HostStatus::Disabled | HostStatus::Pending | HostStatus::Enabled)
        )
    }

    fn on(&self) -> bool {
        self.intent == Some(Intent::On)
    }

    fn can_disable(&self) -> bool {
        self.on() || matches!(self.host, Some(HostStatus::Pending | HostStatus::Enabled))
    }

    fn status(&self) -> &'static str {
        if let Some(error) = self.error {
            return error;
        }
        if self.on() && self.authorization == Some(AuthorizationStatus::Denied) {
            return "Allow notifications for OX Mobile in iOS Settings.";
        }
        if self.busy || self.registering {
            return "Checking approval alerts…";
        }
        match self.host {
            Some(HostStatus::NotConfigured) => "Push alerts are off on this host.",
            Some(HostStatus::Enabled) if self.intent == Some(Intent::Off) => {
                "Off on this phone. Check again to update the host."
            }
            Some(HostStatus::Enabled)
                if self.on()
                    && self
                        .authorization
                        .is_some_and(AuthorizationStatus::is_authorized) =>
            {
                "On"
            }
            Some(HostStatus::Enabled) => "Enabled on the host. Check this phone's settings.",
            Some(HostStatus::Pending) => "Waiting for confirmation from the host relay.",
            _ => "Off",
        }
    }
}

impl Mobile {
    pub(super) fn approval_alerts_enabled(&self) -> bool {
        self.notifications.on()
    }

    pub(super) fn notification_controls(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::get(cx);
        let alerts = &self.notifications;
        let (pill_tone, pill_label) = if alerts.error.is_some() {
            (Tone::Error, "ERROR")
        } else if alerts.on() && alerts.authorization == Some(AuthorizationStatus::Denied) {
            (Tone::Warning, "DENIED")
        } else if alerts.busy || alerts.registering {
            (Tone::Accent, "CHECKING")
        } else {
            match alerts.host {
                Some(HostStatus::Enabled)
                    if alerts.on()
                        && alerts
                            .authorization
                            .is_some_and(AuthorizationStatus::is_authorized) =>
                {
                    (Tone::Success, "ON")
                }
                Some(HostStatus::Pending) => (Tone::Warning, "PENDING"),
                Some(HostStatus::Enabled) => (Tone::Warning, "CHECK PHONE"),
                Some(HostStatus::NotConfigured) => (Tone::Muted, "HOST OFF"),
                _ => (Tone::Muted, "OFF"),
            }
        };
        let toggle = if alerts.can_disable() {
            button("turn-off-approval-alerts", "Turn off")
                .on_click(cx.listener(|app, _, window, cx| app.set_alerts(Intent::Off, window, cx)))
        } else {
            arcade::primary_keycap(button("turn-on-approval-alerts", "Turn on"), p)
                .disabled(!alerts.configured() || alerts.busy)
                .on_click(cx.listener(|app, _, window, cx| app.set_alerts(Intent::On, window, cx)))
        };
        let status_text = alerts.status();
        let needs_banner = alerts.error.is_some()
            || (alerts.on() && alerts.authorization == Some(AuthorizationStatus::Denied));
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
            .child(
                div()
                    .text_sm()
                    .text_color(rgb(p.muted))
                    .child("Get a notification when this host needs you or a session ends."),
            )
            .when(needs_banner, |card| {
                card.child(arcade::banner(
                    p,
                    pill_tone,
                    if alerts.error.is_some() {
                        "ALERT ERROR"
                    } else {
                        "IOS PERMISSION"
                    },
                    status_text,
                    cx,
                ))
            })
            .when(!needs_banner, |card| {
                card.child(div().text_sm().text_color(rgb(p.fg)).child(status_text))
            })
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(toggle)
                    .when(
                        alerts.on() && alerts.authorization == Some(AuthorizationStatus::Denied),
                        |row| {
                            row.child(
                                button("open-ios-notification-settings", "Open iOS Settings")
                                    .on_click(cx.listener(|_, _, _, _| {
                                        arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                                        push::open_settings();
                                    })),
                            )
                        },
                    )
                    .when(
                        alerts.on()
                            && alerts.authorization == Some(AuthorizationStatus::NotDetermined),
                        |row| {
                            row.child(
                                button("request-alert-permission", "Allow notifications")
                                    .h(px(arcade::PRIMARY_HEIGHT))
                                    .on_click(cx.listener(|app, _, window, cx| {
                                        arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                                        app.set_alerts(Intent::On, window, cx);
                                    })),
                            )
                        },
                    )
                    .when(
                        alerts.host == Some(HostStatus::NotConfigured) && !alerts.busy,
                        |row| {
                            row.child(
                                button("turn-on-host-push", "Turn on for this host").on_click(
                                    cx.listener(|app, _, window, cx| {
                                        arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                                        app.turn_on_host_push(window, cx);
                                    }),
                                ),
                            )
                        },
                    )
                    .child(
                        button("check-approval-alert-status", "Check again")
                            .disabled(alerts.busy)
                            .on_click(cx.listener(|app, _, window, cx| {
                                arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                                app.check_alerts(window, cx);
                            })),
                    ),
            )
            .when_some(
                alerts.preferences.filter(|_| alerts.can_disable()),
                |card, preferences| {
                    card.child(arcade::section_rule(p, "NOTIFY ME ABOUT", cx))
                        .child(
                            // Wraps at large text sizes; each control is a full
                            // touch target and says what it is set to.
                            div()
                                .flex()
                                .flex_wrap()
                                .gap_2()
                                .children(Event::ALL.map(|event| {
                                    let active = preferences.get(event);
                                    let next = !active;
                                    button(event.control_id(), preferences.control_label(event))
                                        .selected(active)
                                        .toggled(active)
                                        .disabled(alerts.preferences_busy)
                                        .on_click(cx.listener(move |app, _, window, cx| {
                                            arcade::haptics::trigger(
                                                arcade::haptics::Haptic::Light,
                                            );
                                            app.alert_preferences(
                                                Some(Change::Event(event, next)),
                                                window,
                                                cx,
                                            )
                                        }))
                                })),
                        )
                },
            )
    }

    /// Offered on the home screen until this phone has said yes or no for
    /// this pairing. Saying no is one tap and is not asked again.
    pub(super) fn alert_offer(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let alerts = &self.notifications;
        if self.screen != Screen::Projects
            || self.client.is_none()
            || alerts.error.is_some()
            || !alert_settings::offer_due(
                alerts.host == Some(HostStatus::Disabled),
                alerts.intent.is_some(),
            )
        {
            return None;
        }
        let p = Palette::get(cx);
        Some(
            arcade::card(p)
                .child(arcade::eyebrow(p, Tone::Accent, "NOTIFICATIONS", cx))
                .child(div().text_sm().text_color(rgb(p.fg)).child(
                    "Get a notification when a session needs your approval, asks a question or ends.",
                ))
                .child(
                    div()
                        .text_sm()
                        .text_color(rgb(p.muted))
                        .child("Choose which ones later in Host settings."),
                )
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap_2()
                        .child(
                            // Home's primary actions are its two start buttons
                            // (DESIGN.md), so this optional offer is secondary.
                            button("offer-turn-on-alerts", "Turn on")
                                .disabled(alerts.busy)
                                .on_click(cx.listener(|app, _, window, cx| {
                                    app.set_alerts(Intent::On, window, cx)
                                })),
                        )
                        .child(button("offer-decline-alerts", "Not now").on_click(
                            cx.listener(|app, _, _, cx| app.decline_alerts(cx)),
                        )),
                )
                .into_any_element(),
        )
    }

    /// Record a no without a host request: the phone was never enrolled.
    fn decline_alerts(&mut self, cx: &mut Context<Self>) {
        let Some(client) = self.client.as_ref() else {
            return;
        };
        if Intent::Off.save(client).is_err() {
            self.notifications.error =
                Some("Could not save approval alert settings on this phone.");
        } else {
            self.notifications.intent = Some(Intent::Off);
        }
        cx.notify();
    }

    /// Read which kinds this phone gets, or change one.
    fn alert_preferences(
        &mut self,
        change: Option<Change>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(client) = self.client.clone() else {
            return;
        };
        if self.notifications.preferences_busy {
            return;
        }
        self.notifications.preferences_busy = true;
        let binding = client.local_pairing_id().to_owned();
        let epoch = self.pairing_epoch;
        let task = cx.background_spawn(async move { alert_settings::preferences(&client, change) });
        self.notifications.preferences_task = Some(cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |app, _, cx| {
                if app.pairing_epoch != epoch
                    || app
                        .client
                        .as_ref()
                        .is_none_or(|client| client.local_pairing_id() != binding)
                {
                    return;
                }
                app.notifications.preferences_busy = false;
                match result {
                    Ok(preferences) => app.notifications.preferences = Some(preferences),
                    // A failed read leaves the kinds hidden; a failed change
                    // leaves them as they were and says so.
                    Err(_) if change.is_some() => {
                        app.notifications.error =
                            Some("Could not change this host's alert preferences.");
                    }
                    Err(_) => {}
                }
                cx.notify();
            });
        }));
    }

    /// Turn the host's push service on from the phone, then read its status.
    fn turn_on_host_push(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            return;
        };
        if self.notifications.busy {
            return;
        }
        let binding = client.local_pairing_id().to_owned();
        let epoch = self.pairing_epoch;
        self.notifications.busy = true;
        self.notifications.error = None;
        let task = cx.background_spawn(async move { alert_settings::turn_on_host_push(&client) });
        self.notifications.host_push_task = Some(cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |app, window, cx| {
                if app.pairing_epoch != epoch
                    || app
                        .client
                        .as_ref()
                        .is_none_or(|client| client.local_pairing_id() != binding)
                {
                    return;
                }
                app.notifications.busy = false;
                match result {
                    Ok(()) => {
                        app.notifications.permission_refresh_pending = false;
                        app.check_alerts(window, cx);
                    }
                    Err(_) => {
                        if std::mem::take(&mut app.notifications.permission_refresh_pending) {
                            app.refresh_alert_permission();
                        }
                        app.notifications.error =
                            Some("Could not turn push alerts on for this host.");
                    }
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    pub(super) fn bind_alerts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.notifications = Notifications::default();
        let Some(client) = self.client.clone() else {
            return;
        };
        self.notifications.binding = Some(client.local_pairing_id().into());
        match Intent::load(&client) {
            Ok(intent) => self.notifications.intent = intent,
            Err(_) => {
                self.notifications.error =
                    Some("Could not read approval alert settings on this phone.");
                return;
            }
        }
        self.check_alerts(window, cx);
    }

    /// A tap has already checked signed enrollment. Keep the saved opt-in
    /// bound so later foreground reads and token changes use this pairing.
    pub(super) fn bind_tapped_alerts(&mut self, identity: &str) {
        if self
            .client
            .as_ref()
            .is_none_or(|client| client.local_pairing_id() != identity)
            || (self.notifications.binding.as_deref() == Some(identity) && self.notifications.on())
        {
            return;
        }
        if let Some(alerts) = Notifications::for_confirmed_tap(
            identity,
            matches!(Intent::enabled(identity), Ok(true)),
        ) {
            self.notifications = alerts;
        }
    }

    fn set_alerts(&mut self, intent: Intent, window: &mut Window, cx: &mut Context<Self>) {
        let Some(client) = self.client.as_ref() else {
            return;
        };
        if intent == Intent::On && !self.notifications.configured() {
            return;
        }
        if intent.save(client).is_err() {
            self.notifications.error =
                Some("Could not save approval alert settings on this phone.");
            cx.notify();
            return;
        }
        self.notifications.intent = Some(intent);
        if intent == Intent::Off {
            self.interrupt_tap();
        }
        self.notifications.routing_generation =
            self.notifications.routing_generation.wrapping_add(1);
        self.save_alert_routing_hint(None);
        self.notifications.error = None;
        self.notifications.token = None;
        self.notifications.registering = false;
        self.notifications.checked_permission = false;
        self.notifications.poll = None;
        self.notifications.checks_remaining = 0;
        if intent == Intent::On {
            push::request_authorization(
                AuthorizationOptions::ALERT.union(AuthorizationOptions::SOUND),
            );
        } else {
            self.notifications.disable_requested = true;
            self.sync_alerts(window, cx);
        }
        cx.notify();
    }

    fn check_alerts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.client.as_ref().is_none_or(|client| {
            self.notifications.binding.as_deref() != Some(client.local_pairing_id())
        }) {
            return;
        }
        if self.notifications.busy {
            if self.notifications.on() {
                self.notifications.authorization = None;
                self.notifications.permission_refresh_pending = true;
            }
            return;
        }
        self.notifications.error = None;
        self.refresh_alert_permission();
        self.enrollment(EnrollmentCommand::Status, window, cx);
        // A read that failed while pairing is tried again with each check.
        if self.notifications.preferences.is_none() {
            self.alert_preferences(None, window, cx);
        }
    }

    fn refresh_alert_permission(&mut self) {
        self.notifications.registering = false;
        self.notifications.checked_permission = false;
        if self.notifications.on() {
            self.notifications.authorization = None;
            push::read_authorization_status();
        }
    }

    pub(super) fn alert_events(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        for event in push::drain_controls() {
            if self.client.is_none() {
                continue;
            }
            match event {
                PushEvent::Activated => self.check_alerts(window, cx),
                PushEvent::Authorization(outcome) if self.notifications.on() => {
                    if outcome.error.is_some() {
                        self.notifications.error =
                            Some("Could not check iOS notification permission.");
                    } else {
                        self.notifications.authorization = Some(outcome.status);
                        self.sync_alerts(window, cx);
                    }
                }
                PushEvent::Registration(RegistrationOutcome::Registered(token)) => {
                    self.got_token(token, window, cx);
                }
                PushEvent::TokenRotation(rotation) => self.got_token(rotation.current, window, cx),
                PushEvent::Registration(RegistrationOutcome::Failed(_))
                    if self.notifications.on() =>
                {
                    self.notifications.registering = false;
                    self.notifications.error =
                        Some("This iPhone could not register for approval alerts.");
                }
                _ => {}
            }
        }
        // A tap is followed only once the pairing and host screens are ready;
        // otherwise it stays in the bounded push inbox.
        self.tapped(window, cx);
        cx.notify();
    }

    fn got_token(&mut self, token: DeviceToken, window: &mut Window, cx: &mut Context<Self>) {
        self.notifications.registering = false;
        if self.notifications.on() {
            match self.notifications.authorization {
                Some(status) if status.is_authorized() => {
                    self.notifications.token = Some(token);
                    self.sync_alerts(window, cx);
                }
                // A token may rotate before the first foreground refresh of
                // a newly bound tap. Read permission before submitting it.
                None if self.notifications.host == Some(HostStatus::Enabled) => {
                    self.notifications.token = Some(token);
                    push::read_authorization_status();
                }
                _ => {}
            }
        }
    }

    fn sync_alerts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let alerts = &mut self.notifications;
        if alerts.busy {
            return;
        }
        if std::mem::take(&mut alerts.disable_requested) {
            self.enrollment(EnrollmentCommand::Disable, window, cx);
            return;
        }
        if !alerts.configured() {
            return;
        }
        if alerts.intent == Some(Intent::Off)
            || alerts.authorization == Some(AuthorizationStatus::Denied)
        {
            if alerts.host != Some(HostStatus::Disabled) {
                self.enrollment(EnrollmentCommand::Disable, window, cx);
            }
            return;
        }
        if !alerts.on()
            || !alerts
                .authorization
                .is_some_and(AuthorizationStatus::is_authorized)
        {
            return;
        }
        if let Some(token) = alerts.token.take() {
            alerts.checks_remaining = 4;
            self.enrollment(EnrollmentCommand::Enable(token), window, cx);
        } else if !alerts.checked_permission {
            alerts.checked_permission = true;
            alerts.registering = true;
            push::register_for_remote_notifications();
        }
    }

    fn poll_pending_alerts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.notifications.on() || self.notifications.checks_remaining == 0 {
            return;
        }
        let pause = cx.background_executor().timer(Duration::from_secs(2));
        self.notifications.poll = Some(cx.spawn_in(window, async move |this, cx| {
            pause.await;
            let _ = this.update_in(cx, |app, window, cx| {
                let alerts = &mut app.notifications;
                if alerts.on() && !alerts.busy && alerts.host == Some(HostStatus::Pending) {
                    alerts.checks_remaining = alerts.checks_remaining.saturating_sub(1);
                    app.enrollment(EnrollmentCommand::Status, window, cx);
                }
            });
        }));
    }

    fn enrollment(
        &mut self,
        command: EnrollmentCommand,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let binding = client.local_pairing_id().to_owned();
        let epoch = self.pairing_epoch;
        let routing_generation = self.notifications.routing_generation;
        let disabling = matches!(command, EnrollmentCommand::Disable);
        self.notifications.busy = true;
        let task = cx.background_spawn(async move { command.run(&client) });
        self.notifications.task = Some(cx.spawn_in(window, async move |this, cx| {
            let status = task.await;
            let _ = this.update_in(cx, |app, window, cx| {
                if app.pairing_epoch != epoch
                    || app
                        .client
                        .as_ref()
                        .is_none_or(|client| client.local_pairing_id() != binding)
                {
                    return;
                }
                app.notifications.busy = false;
                if std::mem::take(&mut app.notifications.permission_refresh_pending) {
                    app.refresh_alert_permission();
                }
                match status {
                    Ok((status, hint)) => {
                        if app.notifications.routing_generation == routing_generation
                            && status != HostStatus::Pending
                        {
                            app.save_alert_routing_hint(
                                hint.filter(|_| app.approval_alerts_enabled()),
                            );
                        }
                        app.notifications.host = Some(status);
                        app.notifications.error = None;
                        if !disabling || app.notifications.disable_requested {
                            app.sync_alerts(window, cx);
                        }
                        if status == HostStatus::Pending && !app.notifications.busy {
                            app.poll_pending_alerts(window, cx);
                        }
                    }
                    Err(error) => {
                        if app.notifications.routing_generation == routing_generation
                            && error.kind() == std::io::ErrorKind::PermissionDenied
                        {
                            app.save_alert_routing_hint(None);
                        }
                        app.notifications.error =
                            Some("Could not reach this host's approval alert settings.");
                        if app.notifications.disable_requested {
                            app.sync_alerts(window, cx);
                        }
                    }
                }
                cx.notify();
            });
        }));
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn confirmed_tap_seeds_only_an_opted_in_alert_controller() {
        assert!(Notifications::for_confirmed_tap("destination", false).is_none());
        let alerts = Notifications::for_confirmed_tap("destination", true).unwrap();
        assert_eq!(alerts.binding.as_deref(), Some("destination"));
        assert!(alerts.on());
        assert!(alerts.host == Some(HostStatus::Enabled));
        assert!(alerts.authorization.is_none());
        assert!(!alerts.registering && !alerts.busy && !alerts.disable_requested);
    }
}
