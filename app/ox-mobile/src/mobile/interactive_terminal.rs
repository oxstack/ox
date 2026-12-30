//! A reviewed command terminal bound to one paired conversation.
use super::{Mobile, ReviewedAsk, Screen, button};
use crate::{arcade, terminal::Terminal};
use gpui::{
    AnyElement, AppContext as _, Context, InteractiveElement as _, IntoElement, ParentElement as _,
    Pixels, Styled as _, Window, div, prelude::FluentBuilder as _, px,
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
        self.inline_terminal_key().is_some_and(|key| {
            self.composer_over_inline_terminal.as_ref() != Some(&key)
                && self.inline_terminals.contains_key(&key)
        })
    }

    pub(super) fn inline_terminal_focused(&self, window: &Window, cx: &gpui::App) -> bool {
        self.inline_terminal_key()
            .filter(|key| self.composer_over_inline_terminal.as_ref() != Some(key))
            .and_then(|key| self.inline_terminals.get(&key))
            .is_some_and(|terminal| terminal.read(cx).is_terminal_focused(window))
    }

    /// The terminal shown in the open conversation, unless something covers it.
    pub(super) fn visible_terminal(&self) -> Option<gpui::Entity<Terminal>> {
        let key = self.inline_terminal_key()?;
        (self.visible_inline_terminal.as_ref() == Some(&key))
            .then(|| self.inline_terminals.get(&key).cloned())
            .flatten()
    }

    pub(super) fn inline_shell_is_current(&self, cx: &gpui::App) -> bool {
        self.inline_terminal_key()
            .and_then(|key| self.inline_terminals.get(&key))
            .is_some_and(|terminal| terminal.read(cx).is_shell())
    }

    pub(super) fn hide_inline_terminal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(key) = self.visible_inline_terminal.take()
            && let Some(terminal) = self.inline_terminals.get(&key)
        {
            terminal.update(cx, |terminal, cx| terminal.set_visible(false, window, cx));
        }
    }

    pub(super) fn sync_inline_terminal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let conversation_key = self.inline_terminal_key();
        if self.composer_over_inline_terminal != conversation_key {
            self.composer_over_inline_terminal = None;
        }
        let current = conversation_key.clone().filter(|key| {
            self.file_preview.current().is_none()
                && self.composer_over_inline_terminal.as_ref() != Some(key)
                && self.inline_terminals.contains_key(key)
        });
        if current == self.visible_inline_terminal {
            return;
        }
        self.hide_inline_terminal(window, cx);
        // Reclaim ended/failed inline terminals from conversations the user left,
        // keeping the current conversation's terminal intact when temporarily
        // hidden behind the composer or a file preview.
        self.inline_terminals.retain(|key, terminal| {
            conversation_key.as_ref() == Some(key) || !terminal.read(cx).is_ended()
        });
        if let Some(key) = &current
            && let Some(terminal) = self.inline_terminals.get(key)
        {
            terminal.update(cx, |terminal, cx| terminal.set_visible(true, window, cx));
        }
        self.visible_inline_terminal = current;
    }

    fn terminal_review_for(&self, ask: &Ask) -> Option<ReviewedAsk> {
        let key = self.inline_terminal_key()?;
        if self.inline_terminals.contains_key(&key)
            || key.thread != ask.thread.as_deref()?
            || !ask.questions.is_empty()
        {
            return None;
        }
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

    /// The directory the open conversation's agent works in.
    fn conversation_directory(&self) -> Option<std::path::PathBuf> {
        let thread = self.owner()?;
        self.store()
            .and_then(|store| store.catalog_row(thread))
            .map(|row| row.cwd.clone())
            .or_else(|| Some(self.scope.as_ref()?.project.clone()))
    }

    /// The Tools sheet row that opens a shell inside the conversation.
    pub(super) fn conversation_shell_row(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let key = self.inline_terminal_key()?;
        let directory = self.conversation_directory()?;
        Some(
            button("conversation-terminal", "Terminal in this conversation")
                .w_full()
                .accessibility_label("Open a terminal in this conversation's directory")
                .on_click(cx.listener(move |app, _, window, cx| {
                    if app.inline_terminal_key().as_ref() == Some(&key) {
                        app.conversation_tools_open = false;
                        app.open_inline_shell(directory.clone(), None, window, cx);
                    }
                }))
                .into_any_element(),
        )
    }

    /// Open a shell in the conversation, in `directory`. `insert` waits at
    /// the prompt for the user's Enter. A shell that is already open takes it.
    pub(super) fn open_inline_shell(
        &mut self,
        directory: std::path::PathBuf,
        insert: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (Some(client), Some(key)) = (self.client.clone(), self.inline_terminal_key()) else {
            return;
        };
        self.file_preview.close();
        self.composer_over_inline_terminal = None;
        if let Some(current) = self.inline_terminals.get(&key).cloned() {
            if current.read(cx).is_open_shell() {
                if let Some(text) = &insert {
                    current.update(cx, |terminal, cx| terminal.insert(text, cx));
                }
                self.sync_inline_terminal(window, cx);
                cx.notify();
                return;
            }
            if !current.read(cx).is_shell() {
                self.failure(
                    std::io::Error::other("Close the command review before opening a terminal."),
                    cx,
                );
                return;
            }
        }
        self.hide_inline_terminal(window, cx);
        Self::dismiss_keyboard(window, cx);
        let host = self
            .directory
            .host_name
            .as_deref()
            .filter(|name| !name.trim().is_empty())
            .unwrap_or(&self.origin);
        let context = format!("{host} · {}", directory.display());
        let terminal =
            cx.new(|cx| Terminal::inline_shell(client, directory, context, insert, window, cx));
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
        if let Some(terminal) = self.inline_terminals.remove(key) {
            // The host keeps a project shell until it is told to end it.
            terminal.update(cx, |terminal, _| {
                if terminal.is_shell() {
                    terminal.end();
                }
            });
        }
        self.composer_over_inline_terminal = None;
        Self::dismiss_keyboard(window, cx);
        cx.notify();
    }

    fn toggle_inline_composer(
        &mut self,
        key: &InlineTerminalKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.inline_terminal_key().as_ref() != Some(key)
            || !self.inline_terminals.contains_key(key)
        {
            return;
        }
        Self::dismiss_keyboard(window, cx);
        self.composer_over_inline_terminal =
            (self.composer_over_inline_terminal.as_ref() != Some(key)).then(|| key.clone());
        self.sync_inline_terminal(window, cx);
        cx.notify();
    }

    pub(super) fn inline_command_terminal(
        &self,
        window: &Window,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        let key = self.inline_terminal_key()?;
        let terminal = self.inline_terminals.get(&key)?;
        let showing_composer = self.composer_over_inline_terminal.as_ref() == Some(&key);
        let above_keyboard = self.height_above_keyboard(window);
        let typing = above_keyboard < px(560.) && terminal.read(cx).is_typing(window);
        let height: Pixels = px(crate::terminal_touch::inline_height(
            above_keyboard.as_f32(),
            typing,
        ));
        let add_key = key.clone();
        let source = terminal.clone();
        let toggle_key = key.clone();
        let actions = div()
            .flex()
            .flex_wrap()
            .gap_2()
            .when(!showing_composer, |row| {
                row.child(
                    button("terminal-add", "Add to composer")
                        .min_h(px(arcade::TOUCH_TARGET))
                        .on_click(cx.listener(move |app, _, w, cx| {
                            if let Some(excerpt) = source.read(cx).composer_excerpt() {
                                app.add_context(
                                    ox_desk_core::mentions::ComposerContext::TerminalExcerpt {
                                        command: None,
                                        excerpt,
                                        exit_code: None,
                                    },
                                    cx,
                                );
                                app.toggle_inline_composer(&add_key, w, cx);
                            } else {
                                app.error = Some(
                                    "Select output or show the last two shell prompts.".into(),
                                );
                                cx.notify();
                            }
                        })),
                )
            })
            .child(
                button(
                    "toggle-command-terminal-composer",
                    if showing_composer {
                        "Show terminal"
                    } else {
                        "Show composer"
                    },
                )
                .min_h(px(arcade::TOUCH_TARGET))
                .on_click(cx.listener(move |app, _, window, cx| {
                    app.toggle_inline_composer(&toggle_key, window, cx);
                })),
            )
            .child(
                button(
                    "return-from-command-terminal",
                    if terminal.read(cx).is_shell() {
                        "Close terminal"
                    } else {
                        "Close command terminal"
                    },
                )
                .min_h(px(arcade::TOUCH_TARGET))
                .on_click(cx.listener(move |app, _, window, cx| {
                    app.dismiss_inline_terminal(&key, window, cx);
                })),
            );
        let card = div()
            .id("inline-command-terminal")
            .flex()
            .flex_col()
            .gap_2();
        let card = if showing_composer {
            card
        } else {
            card.h(height).min_h_0().child(terminal.clone())
        };
        // The keyboard leaves room for the prompt or for these, not for both.
        Some(
            card.when(!typing, |card| card.child(actions))
                .into_any_element(),
        )
    }
}
