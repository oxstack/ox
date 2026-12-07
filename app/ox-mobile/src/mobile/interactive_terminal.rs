//! A reviewed command terminal bound to one paired conversation.
use super::{Mobile, ReviewedAsk, Screen, button};
use crate::{arcade, terminal::Terminal};
use gpui::{
    AnyElement, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, Pixels, Styled as _, Window, div, px,
};
use ox_desk_core::{asks::Ask, host_protocol::Scope};
use ox_host_web::{terminal_command::approved_sudo, terminal_protocol::OpenTerminal};

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub(super) struct InlineTerminalKey {
    pub(super) pairing: String,
    pub(super) credential: String,
    scope: Scope,
    thread: String,
}

impl Mobile {
    fn inline_terminal_key(&self) -> Option<InlineTerminalKey> {
        if self.screen != Screen::Conversation {
            return None;
        }
        Some(InlineTerminalKey {
            pairing: self.pairing.clone()?,
            credential: self.client.as_ref()?.local_pairing_id().to_owned(),
            scope: self.scope.clone()?,
            thread: self.owner()?.to_owned(),
        })
    }

    pub(super) fn inline_terminal_is_current(&self) -> bool {
        self.inline_terminal_key()
            .is_some_and(|key| self.inline_terminals.contains_key(&key))
    }

    pub(super) fn hide_inline_terminal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(key) = self.visible_inline_terminal.take()
            && let Some(terminal) = self.inline_terminals.get(&key)
        {
            terminal.update(cx, |terminal, cx| terminal.set_visible(false, window, cx));
        }
    }

    pub(super) fn sync_inline_terminal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let current = self
            .inline_terminal_key()
            .filter(|key| self.inline_terminals.contains_key(key));
        if current == self.visible_inline_terminal {
            return;
        }
        self.hide_inline_terminal(window, cx);
        if let Some(key) = &current
            && let Some(terminal) = self.inline_terminals.get(key)
        {
            terminal.update(cx, |terminal, cx| terminal.set_visible(true, window, cx));
        }
        self.visible_inline_terminal = current;
    }

    fn terminal_review_for(&self, ask: &Ask) -> Option<ReviewedAsk> {
        if self.screen != Screen::Conversation
            || self.inline_terminal_is_current()
            || self.owner()? != ask.thread.as_deref()?
            || !ask.questions.is_empty()
            || self.client.is_none()
        {
            return None;
        }
        self.inline_terminal_key()?;
        approved_sudo(ask.command.as_ref()?)?;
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
        let (Some(client), Some(key)) = (self.client.clone(), self.inline_terminal_key()) else {
            return;
        };
        self.hide_inline_terminal(window, cx);
        Self::dismiss_keyboard(window, cx);
        let request = OpenTerminal::ReviewedApproval {
            scope: key.scope.clone(),
            thread: key.thread.clone(),
            ask: review.id.clone(),
            token: review.token.clone(),
        };
        let host = self
            .directory
            .host_name
            .as_deref()
            .filter(|name| !name.trim().is_empty())
            .unwrap_or(&self.origin)
            .to_owned();
        let terminal = cx.new(|cx| Terminal::reviewed_approval(client, request, host, window, cx));
        self.inline_terminals.insert(key.clone(), terminal);
        self.visible_inline_terminal = Some(key);
        cx.notify();
    }

    fn dismiss_inline_terminal(
        &mut self,
        key: &InlineTerminalKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.inline_terminal_key().as_ref() != Some(key) {
            return;
        }
        self.hide_inline_terminal(window, cx);
        self.inline_terminals.remove(key);
        Self::dismiss_keyboard(window, cx);
        cx.notify();
    }

    pub(super) fn inline_command_terminal(
        &self,
        window: &Window,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        let key = self.inline_terminal_key()?;
        let terminal = self.inline_terminals.get(&key)?;
        let height: Pixels = px((window.viewport_size().height.as_f32() * 0.58).clamp(210., 470.));
        Some(
            div()
                .id("inline-command-terminal")
                .flex()
                .flex_col()
                .gap_2()
                .h(height)
                .min_h_0()
                .child(terminal.clone())
                .child(
                    button("return-from-command-terminal", "Close command terminal")
                        .min_h(px(arcade::TOUCH_TARGET))
                        .on_click(cx.listener(move |app, _, window, cx| {
                            app.dismiss_inline_terminal(&key, window, cx);
                        })),
                )
                .into_any_element(),
        )
    }
}
