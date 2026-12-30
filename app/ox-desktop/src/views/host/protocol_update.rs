use super::*;
use crate::{
    kit,
    protocol_update::{Mismatch, Recovery},
    protocol_update_task::UpdateView,
};
use ox_host_web::host_updates::{Command, Status};

impl UpdateView for Host {
    fn recovery(&mut self) -> &mut Recovery {
        &mut self.protocol_update
    }
    fn binding(&self) -> String {
        self.link.remote().map(|h| h.id.clone()).unwrap_or_default()
    }
    fn request_update(
        &self,
        command: Command,
    ) -> impl FnOnce() -> std::io::Result<Status> + Send + 'static {
        let host = self.link.remote().cloned();
        move || crate::preferences::update_command(host.as_ref(), command)
    }
    fn reconnect_host(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.retry_protocol_discovery(cx);
        for (index, pane) in self.panes.iter().enumerate() {
            if index == self.active
                || pane
                    .read(cx)
                    .visible_error()
                    .and_then(Mismatch::parse)
                    .is_some()
            {
                pane.update(cx, |pane, cx| pane.reconnect(window, cx));
            }
        }
    }
}

impl Host {
    pub(super) fn retry_protocol_discovery(&mut self, cx: &mut Context<Self>) {
        self.protocol_update.retry(&mut self.message);
        self.protocol_update.retry(&mut self.discovery.error);
        self.start_discovery(cx);
    }

    pub(super) fn protocol_card(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let pane = self.panes[self.active].read(cx);
        let mismatch = [
            pane.visible_error(),
            self.discovery.error.as_deref(),
            self.message.as_deref(),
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
        if state.dismissed || self.preferences.is_some() {
            return None;
        }
        let p = Palette::get(cx);
        let color = match state.label() {
            "SAVED" => p.success,
            "CHECK HOST" => p.error,
            _ => p.warning,
        };
        let name = self
            .link
            .remote()
            .map(|h| h.name.clone())
            .unwrap_or_else(|| "This computer".into());
        let mut actions = row().flex_wrap().gap(px(SPACE_S));
        for (id, label, command) in state.actions() {
            actions = actions.child(button(
                p,
                id,
                label,
                matches!(command, Command::UpdateNow),
                state.enabled(),
                cx.listener(move |s, _, w, cx| {
                    s.run_update(command, w, cx);
                    cx.notify();
                }),
            ));
        }
        actions = actions.child(button(
            p,
            "protocol-close",
            "Close",
            false,
            true,
            cx.listener(|s, _, _, cx| {
                s.protocol_update.dismissed = true;
                cx.notify();
            }),
        ));
        Some(
            kit::page_column()
                .max_w(px(800.))
                .pb_0()
                .flex_shrink_0()
                .child(
                    kit::inline_sheet(p, "protocol-update")
                        .p(px(SPACE_M))
                        .gap(px(SPACE_S))
                        .child(
                            row()
                                .flex_wrap()
                                .gap(px(SPACE_S))
                                .child(activity::ox(p, 0, 2.))
                                .child(div().font_weight(FontWeight::SEMIBOLD).child(name))
                                .child(kit::micro_label(p, state.label()).text_color(rgb(color))),
                        )
                        .child(issue.explanation(
                            "Rerun the OX installer with --desktop, then reopen OX Desktop.",
                        ))
                        .when_some(state.status.as_ref(), |card, status| {
                            card.child(small(
                                p,
                                format!("OX {}  /  {}", status.installed, status.message),
                            ))
                        })
                        .when_some(state.error.clone(), |card, error| {
                            card.child(small(p, error).text_color(rgb(p.error)))
                        })
                        .child(actions),
                )
                .into_any_element(),
        )
    }
}
