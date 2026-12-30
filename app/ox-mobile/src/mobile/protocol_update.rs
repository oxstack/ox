use super::{Connection, Mobile, Screen, Store, arcade, button, column, link_recovery, updates};
use crate::arcade::{Palette, Tone};
use crate::{
    protocol_update::{Mismatch, Recovery},
    protocol_update_task::UpdateView,
};
use gpui::{
    AnyElement, Context, InteractiveElement as _, IntoElement, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, Window, div, prelude::FluentBuilder as _, rgb,
};
use gpui_component::Disableable as _;
use ox_host_web::host_updates::{Command, Status};

impl UpdateView for Mobile {
    fn recovery(&mut self) -> &mut Recovery {
        &mut self.protocol_update
    }
    fn binding(&self) -> String {
        self.pairing_epoch.to_string()
    }
    fn request_update(
        &self,
        command: Command,
    ) -> impl FnOnce() -> std::io::Result<Status> + Send + 'static {
        let client = self.client.clone();
        move || {
            let client = client.ok_or_else(|| std::io::Error::other("Reconnect to the host."))?;
            ox_host_web::client::runtime()?.block_on(updates::send(client, command))
        }
    }
    fn reconnect_host(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.refresh_projects(window, cx);
        self.retry_catalog(window, cx);
        if link_recovery::shows_session(self.screen)
            && let Some(scope) = self.scope.clone()
        {
            self.connect_scope(scope, window, cx);
        }
    }
}

impl Mobile {
    pub(super) fn protocol_card(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        self.client.as_ref()?;
        let closed = match self.store().map(Store::state) {
            Some(Connection::Closed(message)) => Some(message.as_str()),
            _ => None,
        };
        let mismatch = [
            self.error.as_deref(),
            self.catalog.disconnect_reason(),
            closed,
        ]
        .into_iter()
        .flatten()
        .find_map(Mismatch::parse);
        let check = self.protocol_update.observe(mismatch);
        if check
            || (self.protocol_update.updating
                && !self.protocol_update.busy
                && window.is_window_active())
        {
            self.run_update(Command::Status, window, cx);
        }
        let state = &self.protocol_update;
        let issue = state.mismatch?;
        if state.dismissed {
            return None;
        }
        let p = Palette::get(cx);
        let mut actions = div().flex().flex_wrap().gap_2();
        for (id, label, command) in state.actions() {
            let control = button(id, label)
                .disabled(!state.enabled())
                .on_click(cx.listener(move |s, _, w, cx| {
                    arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                    s.run_update(command, w, cx);
                    cx.notify();
                }));
            let control =
                if matches!(command, Command::UpdateNow) && self.screen == Screen::Projects {
                    if state.enabled() {
                        arcade::primary_keycap(control, p)
                    } else {
                        arcade::disabled_keycap(control, p)
                    }
                } else {
                    control
                };
            actions = actions.child(control);
        }
        actions = actions.child(button("protocol-close", "Close").on_click(cx.listener(
            |s, _, _, cx| {
                s.protocol_update.dismissed = true;
                cx.notify();
            },
        )));
        let instructions = if cfg!(target_os = "android") {
            "Update OX Mobile in Google Play or install the latest APK, then reopen it."
        } else {
            "Update OX Mobile in the App Store or TestFlight, then reopen it."
        };
        let heading = div()
            .flex()
            .items_center()
            .flex_wrap()
            .gap_2()
            .child(arcade::ox(p, 0, 2.))
            .child(
                div()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .child(self.home_host_name()),
            )
            .child(arcade::status_pill(p, Tone::Warning, state.label(), cx));
        let card = arcade::card(p)
            .child(heading)
            .child(issue.explanation(instructions))
            .when_some(state.status.as_ref(), |card, status| {
                card.child(
                    div()
                        .text_color(rgb(p.muted))
                        .child(format!("OX {}  /  {}", status.installed, status.message)),
                )
            })
            .when_some(state.error.clone(), |card, error| {
                card.child(div().text_color(rgb(p.error)).child(error))
            })
            .child(actions);
        Some(
            column()
                .id("protocol-card-scroll")
                .max_h(window.viewport_size().height * 0.55)
                .overflow_y_scroll()
                .child(card)
                .into_any_element(),
        )
    }
}
