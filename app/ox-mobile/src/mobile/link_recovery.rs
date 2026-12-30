//! The open session's link: when to try a lost one again, and what the phone
//! says meanwhile. The timing rules are in [`crate::reconnect`].
use super::{
    App, Connection, Context, Entity, Mobile, SIGN_IN_TO_RUNTIME, Screen, SessionOpen, StopState,
    Store, Window, arcade, button, column, div, projects_view::now_millis, px, rgb,
};
use crate::{
    arcade::{Palette, Tone},
    reconnect,
};
use gpui::{AnyElement, IntoElement, ParentElement as _, Styled as _, prelude::FluentBuilder as _};
use gpui_component::{Disableable as _, button::Button};
use ox_desk_core::usage::overview::ago;
use std::{io, time::Instant};

/// Screens that show, or act on, the open session. Its link is kept alive
/// while one of them is in front.
pub(super) fn shows_session(screen: Screen) -> bool {
    matches!(
        screen,
        Screen::Sessions
            | Screen::Conversation
            | Screen::Handoff
            | Screen::WorkerLaunch
            | Screen::Model
            | Screen::Usage
            | Screen::SessionDetails
            | Screen::TurnReview
            | Screen::FindTranscript
            | Screen::LinkedWorkers
    )
}

impl Mobile {
    /// Start the attempt that is due, or wake up when it is. Rendering calls
    /// this, so every change to the link, the screen or the app's activation
    /// is followed.
    pub(super) fn drive_recovery(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(wait) = self
            .recovery
            .wait(Instant::now())
            .filter(|_| shows_session(self.screen) && window.is_window_active())
        else {
            self.recovery_timer = None;
            return;
        };
        if !wait.is_zero() {
            if self.recovery_timer.is_none() {
                self.recovery_timer = Some(cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(wait).await;
                    let _ = this.update(cx, |app, cx| {
                        app.recovery_timer = None;
                        cx.notify();
                    });
                }));
            }
            return;
        }
        self.recovery_timer = None;
        if !self.busy
            && self.client.is_some()
            && let Some(scope) = self.scope.clone()
        {
            self.recovery.opening();
            self.connect(scope, SessionOpen::Recover, window, cx);
        }
    }

    /// The same for the live list of this host's sessions, on every screen
    /// that follows it.
    pub(super) fn drive_catalog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.client.clone().filter(|_| window.is_window_active()) {
            Some(client) => self.catalog.drive(client, window, cx),
            None => self.catalog.pause_retries(),
        }
    }

    /// An attempt to reopen the session failed. Only an answer that another
    /// attempt cannot change is an error; the card covers the rest.
    pub(super) fn recovery_failed(
        &mut self,
        error: io::Error,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.recovery.failed(error.kind(), Instant::now());
        if self.recovery.refused() {
            self.forget_saved_home();
            self.catalog.refuse();
        } else if !reconnect::transient(error.kind()) {
            self.failure(error, cx);
        }
        #[cfg(any(target_os = "ios", all(target_os = "android", feature = "android-fcm")))]
        self.pump_tap(_window, cx);
        cx.notify();
    }

    fn reconnect_now(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        arcade::haptics::trigger(arcade::haptics::Haptic::Light);
        self.protocol_update.retry(&mut self.error);
        self.dismissed_connection_error = None;
        self.dismissed_sign_in = false;
        self.interrupt_tap();
        if self.recovery.detached() {
            self.recovery.activated(Instant::now());
            self.drive_recovery(window, cx);
        } else if let Some(scope) = self.scope.clone() {
            self.connect_scope(scope, window, cx);
        }
        cx.notify();
    }

    /// The link's state on a screen opened from the session, where the
    /// session's own card is not in view.
    pub(super) fn child_connection(
        &self,
        entity: &Entity<Self>,
        window: &Window,
        cx: &App,
    ) -> Option<AnyElement> {
        (shows_session(self.screen)
            && !matches!(self.screen, Screen::Sessions | Screen::Conversation)
            && (self.recovery.offline() || self.recovery.refused()))
        .then(|| self.connection(entity, window, cx))
    }

    pub(super) fn connection(
        &self,
        entity: &Entity<Self>,
        window: &Window,
        cx: &App,
    ) -> AnyElement {
        if self.recovery.refused() {
            let primary = matches!(self.screen, Screen::Sessions | Screen::Conversation);
            return self.refused_card(entity, primary, window, cx);
        }
        if self.recovery.offline() {
            return self.offline_card(entity, window, cx);
        }
        let palette = Palette::get(cx);
        let banner = match self.store().map(Store::state) {
            Some(Connection::Connecting) => {
                return arcade::banner(
                    palette,
                    Tone::Accent,
                    "CONNECTING",
                    "Connecting to the host…",
                    cx,
                )
                .into_any_element();
            }
            Some(Connection::Ready) => return self.lost_stop(cx),
            Some(Connection::SignInRequired) => (!self.dismissed_sign_in).then(|| {
                arcade::banner_dismiss(
                    palette,
                    Tone::Warning,
                    "SIGN IN",
                    SIGN_IN_TO_RUNTIME,
                    "dismiss-connection-sign-in",
                    window.listener_for(entity, |app, _, _, cx| {
                        app.dismissed_sign_in = true;
                        cx.notify();
                    }),
                    cx,
                )
            }),
            Some(Connection::Closed(reason)) => (crate::protocol_update::Mismatch::parse(reason)
                .is_none()
                && self.dismissed_connection_error.as_deref() != Some(reason.as_str()))
            .then(|| {
                let dismissed = reason.clone();
                arcade::banner_dismiss(
                    palette,
                    Tone::Error,
                    "DISCONNECTED",
                    reason.clone(),
                    "dismiss-connection-closed",
                    window.listener_for(entity, move |app, _, _, cx| {
                        app.dismissed_connection_error = Some(dismissed.clone());
                        cx.notify();
                    }),
                    cx,
                )
            }),
            None => return div().into_any_element(),
        };
        column()
            .flex_shrink_0()
            .children(banner)
            .child(self.reconnect_button(entity, window))
            .when(
                self.screen == Screen::Conversation
                    && self.terminal_project().is_some()
                    && self.client.is_some()
                    && !self.recovery.detached(),
                |view| {
                    view.child(
                        button("connection-terminal", "Open project terminal")
                            .w_full()
                            .min_h(px(arcade::TOUCH_TARGET))
                            .disabled(self.busy)
                            .on_click(window.listener_for(entity, |app, _, window, cx| {
                                app.open_project_terminal(window, cx);
                            })),
                    )
                },
            )
            .into_any_element()
    }

    fn reconnect_button(&self, entity: &Entity<Self>, window: &Window) -> impl IntoElement {
        button(
            "reconnect",
            if self.busy {
                "Reconnecting…"
            } else {
                "Reconnect"
            },
        )
        .w_full()
        .disabled(self.busy)
        .on_click(window.listener_for(entity, |app, _, window, cx| {
            app.reconnect_now(window, cx);
        }))
    }

    /// Being away from the host is ordinary, so it is not an error.
    fn offline_card(&self, entity: &Entity<Self>, window: &Window, cx: &App) -> AnyElement {
        let palette = Palette::get(cx);
        let store = self.store();
        let owner = self.owner();
        let seen = self.host_seen.map(|seen| ago((now_millis() - seen) / 1000));
        let running = self.screen != Screen::Sessions
            && owner
                .zip(store)
                .is_some_and(|(id, store)| store.was_running(id));
        let unconfirmed: Vec<_> = store
            .filter(|_| self.screen == Screen::Conversation)
            .map(Store::unconfirmed_sends)
            .unwrap_or_default()
            .into_iter()
            .filter(|send| send.thread.as_deref() == owner)
            .collect();
        column()
            .flex_shrink_0()
            .child(arcade::banner(
                palette,
                Tone::Muted,
                "OFFLINE",
                reconnect::offline_text(&self.home_host_name(), seen.as_deref(), running),
                cx,
            ))
            .children(unconfirmed.into_iter().map(|send| {
                arcade::card(palette)
                    .flex_shrink_0()
                    .child(arcade::eyebrow(
                        palette,
                        Tone::Muted,
                        "NOT CONFIRMED YET",
                        cx,
                    ))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_color(rgb(palette.fg))
                            .child(send.text),
                    )
            }))
            .child(self.reconnect_button(entity, window))
            .into_any_element()
    }

    /// The open session's own actions give way to **Pair again** once the host
    /// has refused this phone, so the view keeps one primary action.
    pub(super) fn primary_action(&self, button: Button, palette: Palette) -> Button {
        if self.recovery.refused() {
            button.h(px(arcade::PRIMARY_HEIGHT))
        } else {
            arcade::primary_keycap(button, palette)
        }
    }

    /// `primary` is off on a screen that has a primary action of its own.
    pub(crate) fn refused_card(
        &self,
        entity: &Entity<Self>,
        primary: bool,
        window: &Window,
        cx: &App,
    ) -> AnyElement {
        let palette = Palette::get(cx);
        let pair = button("pair-again", "Pair again");
        let pair = if primary {
            arcade::primary_keycap(pair, palette)
        } else {
            pair.min_h(px(arcade::TOUCH_TARGET))
        };
        column()
            .flex_shrink_0()
            .child(arcade::banner(
                palette,
                Tone::Warning,
                "NOT PAIRED",
                reconnect::refused_text(&self.home_host_name()),
                cx,
            ))
            .child(
                pair.w_full()
                    .disabled(self.busy)
                    .on_click(window.listener_for(entity, |app, _, window, cx| {
                        arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                        app.interrupt_tap();
                        app.add_host(window, cx);
                    })),
            )
            .into_any_element()
    }

    /// A Stop that went down with its connection, while its turn still runs.
    fn lost_stop(&self, cx: &App) -> AnyElement {
        let lost = self.screen == Screen::Conversation
            && self
                .owner()
                .and_then(|id| self.store()?.stop_state(id))
                .is_some_and(|stop| stop == StopState::Lost);
        if !lost {
            return div().into_any_element();
        }
        arcade::banner(
            Palette::get(cx),
            Tone::Warning,
            "STILL RUNNING",
            "The connection dropped before the host confirmed Stop. This turn is still running.",
            cx,
        )
        .into_any_element()
    }
}
