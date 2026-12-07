//! A reviewed command terminal bound to one paired conversation.
use super::{Mobile, ReviewedAsk, Screen, button};
use crate::{arcade, terminal::Terminal};
use gpui::{
    AnyElement, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, Pixels, Styled as _, Window, div, px,
};
use ox_desk_core::{
    asks::Ask, host_protocol::Scope, runtime::Runtime, terminal_command::reviewed_sudo,
};
use ox_host_web::terminal_protocol::OpenTerminal;

pub(super) struct InlineTerminal {
    pairing: String,
    scope: Scope,
    thread: String,
    terminal: Entity<Terminal>,
}

impl Mobile {
    pub(super) fn inline_terminal_is_current(&self) -> bool {
        self.inline_terminal.as_ref().is_some_and(|inline| {
            self.screen == Screen::Conversation
                && self.scope.as_ref() == Some(&inline.scope)
                && self.owner() == Some(inline.thread.as_str())
                && self
                    .client
                    .as_ref()
                    .is_some_and(|client| client.local_pairing_id() == inline.pairing)
        })
    }

    fn terminal_review_for(&self, ask: &Ask) -> Option<ReviewedAsk> {
        if self.screen != Screen::Conversation
            || self.inline_terminal_is_current()
            || self.scope.as_ref()?.route.runtime != Runtime::Codex
            || self.owner()? != ask.thread.as_deref()?
            || !ask.questions.is_empty()
            || self.client.is_none()
        {
            return None;
        }
        let command = ask.command.as_ref()?;
        if !command.cwd.as_ref()?.is_absolute() || reviewed_sudo(&command.command).is_none() {
            return None;
        }
        self.reviewed_ask(&ask.id)
    }

    pub(super) fn interactive_terminal_button(
        &self,
        ask: &Ask,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        let review = self.terminal_review_for(ask)?;
        Some(
            button("review-approval-in-terminal", "Review in terminal")
                .min_h(px(arcade::TOUCH_TARGET))
                .on_click(cx.listener(move |app, _, window, cx| {
                    app.open_inline_terminal(&review, window, cx);
                }))
                .into_any_element(),
        )
    }

    fn open_inline_terminal(
        &mut self,
        review: &ReviewedAsk,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.review_is_current(review, cx)
            || self
                .visible_approval()
                .and_then(|ask| self.terminal_review_for(ask))
                .as_ref()
                != Some(review)
        {
            return;
        }
        let (Some(client), Some(scope), Some(thread)) = (
            self.client.clone(),
            self.scope.clone(),
            self.owner().map(str::to_owned),
        ) else {
            return;
        };
        Self::dismiss_keyboard(window, cx);
        let request = OpenTerminal::ReviewedApproval {
            scope: scope.clone(),
            thread: thread.clone(),
            ask: review.id.clone(),
            token: review.token.clone(),
        };
        let pairing = client.local_pairing_id().to_owned();
        let host = self
            .directory
            .host_name
            .as_deref()
            .filter(|name| !name.trim().is_empty())
            .unwrap_or(&self.origin)
            .to_owned();
        let terminal = cx.new(|cx| Terminal::reviewed_approval(client, request, host, window, cx));
        self.inline_terminal = Some(InlineTerminal {
            pairing,
            scope,
            thread,
            terminal,
        });
        cx.notify();
    }

    pub(super) fn dismiss_inline_terminal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.inline_terminal = None;
        Self::dismiss_keyboard(window, cx);
        cx.notify();
    }

    pub(super) fn inline_command_terminal(
        &self,
        window: &Window,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        let inline = self
            .inline_terminal
            .as_ref()
            .filter(|_| self.inline_terminal_is_current())?;
        let height: Pixels = px((window.viewport_size().height.as_f32() * 0.58).clamp(210., 470.));
        Some(
            div()
                .id("inline-command-terminal")
                .flex()
                .flex_col()
                .gap_2()
                .h(height)
                .min_h_0()
                .child(inline.terminal.clone())
                .child(
                    button("return-from-command-terminal", "Close command terminal")
                        .min_h(px(arcade::TOUCH_TARGET))
                        .on_click(cx.listener(|app, _, window, cx| {
                            app.dismiss_inline_terminal(window, cx);
                        })),
                )
                .into_any_element(),
        )
    }
}
