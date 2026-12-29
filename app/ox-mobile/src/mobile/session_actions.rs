//! The session action sheet for the open thread: rename, fork and archive.
//!
//! The sheet reuses the shared `Store` actions and the host's own capability
//! answer: a button is enabled and its effect is explained only when the host
//! would accept it. The host applies every change and publishes it back; the
//! phone never writes a title, a catalog entry or a draft on its own.
use super::{Mobile, Screen, button, keyboard};
use crate::{
    arcade::{self, Palette, Tone},
    code_copy, keyboard_on_tap, session_link,
};
use gpui::{
    AnyElement, AppContext as _, ClickEvent, Context, ElementId, Entity, Focusable as _,
    InteractiveElement as _, IntoElement, ParentElement as _, StatefulInteractiveElement as _,
    Styled as _, Subscription, Window, div, prelude::FluentBuilder as _, px, rgb,
};
use gpui_component::{
    Disableable as _,
    button::ButtonVariants as _,
    input::{Input, InputEvent, InputState},
};
use ox_desk_core::{
    actions::Action,
    store::{Connection, Store},
};

/// Which step of the sheet is open.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Step {
    Menu,
    Rename,
}

/// Every explicit Close meets the Apple HIG touch target.
pub(super) const CLOSE_HEIGHT: f32 = arcade::TOUCH_TARGET;

/// What the phone has asked the host to do and has not seen answered yet.
#[derive(Clone, PartialEq, Eq)]
enum Pending {
    Rename { thread: String, name: String },
    GenerateTitle { thread: String, before: String },
    Fork { source: String },
    Archive { thread: String },
}

struct Open {
    thread: String,
    step: Step,
    input: Option<Entity<InputState>>,
    /// Why the last rename attempt stayed on the phone.
    problem: Option<String>,
}

/// How long a confirmation such as "Renamed" stays before it clears itself.
pub(super) const CONFIRMATION_FOR: std::time::Duration = std::time::Duration::from_secs(4);

/// Sheet state that outlives one frame, kept apart from the conversation.
#[derive(Default)]
pub(crate) struct SessionActions {
    open: Option<Open>,
    pending: Option<Pending>,
    /// The scope's notice when the request went out. A notice that appears
    /// later is the host's answer; one that was already showing is not.
    pending_notice: Option<String>,
    feedback: Option<String>,
    /// Counts feedback lines, so a timer clears only the line it was set for.
    feedback_stamp: u64,
    _rename_draft: Option<Subscription>,
}

/// One action as the host's capabilities describe it.
#[derive(Clone, Copy)]
struct ActionState {
    enabled: bool,
    reason: &'static str,
}

/// What this session offers right now. The same conditions the host uses for
/// its `rename`, `generate_title`, `fork` and `archive` capabilities
/// (`store::projection`).
struct Availability {
    any: bool,
    can_generate: bool,
    rename: ActionState,
    generate_title: ActionState,
    fork: ActionState,
    archive: ActionState,
}

impl Availability {
    fn of(store: &Store, thread: &str) -> Self {
        let ready = store.state() == &Connection::Ready;
        let manage = store.can_manage_thread(thread);
        let metadata = manage && store.can_edit_thread_metadata();
        let can_generate = manage && store.can_generate_title(thread);
        let native_live = store.is_native_live(thread);
        let offline = "Reconnect to this host to change this session.";
        Self {
            any: manage || metadata || can_generate,
            can_generate,
            rename: ActionState {
                enabled: ready && metadata,
                reason: if !ready {
                    offline
                } else if metadata {
                    ""
                } else {
                    "This runtime controls its session names."
                },
            },
            generate_title: ActionState {
                enabled: ready && can_generate,
                reason: if !ready {
                    offline
                } else if can_generate {
                    ""
                } else {
                    "Available for unnamed verified sessions after the first message."
                },
            },
            fork: ActionState {
                enabled: ready && manage,
                reason: if !ready {
                    offline
                } else {
                    "This session cannot be forked from this phone."
                },
            },
            archive: ActionState {
                enabled: ready && metadata && !native_live,
                reason: if !ready {
                    offline
                } else if metadata && native_live {
                    "Another client is running this session. Archive it there."
                } else if metadata {
                    ""
                } else {
                    "This runtime does not offer archive."
                },
            },
        }
    }
}

impl SessionActions {
    pub(crate) fn thread(&self) -> Option<&str> {
        self.open.as_ref().map(|open| open.thread.as_str())
    }
    fn step(&self) -> Option<Step> {
        self.open.as_ref().map(|open| open.step)
    }
    pub(crate) fn feedback(&self) -> Option<&str> {
        self.feedback.as_deref()
    }
    pub(crate) fn clear_feedback(&mut self) {
        self.feedback = None;
    }
    fn say(&mut self, text: String) -> u64 {
        self.feedback = Some(text);
        self.feedback_stamp += 1;
        self.feedback_stamp
    }
    /// Clear a confirmation that has been on screen long enough to read.
    pub(crate) fn fade_feedback(&mut self, stamp: u64) {
        if self.feedback_stamp == stamp {
            self.feedback = None;
        }
    }
    /// Leaving a screen closes the sheet and drops the last confirmation.
    pub(crate) fn navigate(&mut self) {
        self.close();
        // A change waits for one confirmation; leaving the thread it belongs
        // to means a later selection is not that confirmation.
        self.pending = None;
        self.pending_notice = None;
        self.feedback = None;
    }
    pub(crate) fn archive_requested(&self) -> bool {
        matches!(self.pending, Some(Pending::Archive { .. }))
    }
    /// The open thread left the catalog; say whether this phone asked for it.
    /// Returns a stamp for [`Self::fade_feedback`] when it did. An archive from
    /// elsewhere explains why the screen changed, so it stays until dismissed.
    pub(crate) fn archived(&mut self, requested: bool) -> Option<u64> {
        self.pending = None;
        self.pending_notice = None;
        if requested {
            Some(self.say("Archived this session. Its transcript stays on the host.".into()))
        } else {
            self.say("This session was archived.".into());
            None
        }
    }
    pub(crate) fn close(&mut self) {
        self.open = None;
        self._rename_draft = None;
    }
    fn open_menu(&mut self, thread: String, keep_pending: bool) {
        // Re-entry is the escape hatch from a request the host never answered.
        // An opening thread is the one in-flight request with its own state.
        if !keep_pending {
            self.pending = None;
            self.pending_notice = None;
        }
        self.feedback = None;
        self._rename_draft = None;
        self.open = Some(Open {
            thread,
            step: Step::Menu,
            input: None,
            problem: None,
        });
    }
    fn start_rename(&mut self, input: Entity<InputState>, subscription: Subscription) {
        if let Some(open) = self.open.as_mut() {
            open.step = Step::Rename;
            open.input = Some(input);
            open.problem = None;
        }
        self._rename_draft = Some(subscription);
    }
    fn rename_input(&self) -> Option<(String, Entity<InputState>)> {
        let open = self.open.as_ref()?;
        if open.step != Step::Rename {
            return None;
        }
        Some((open.thread.clone(), open.input.clone()?))
    }
    fn problem(&self) -> Option<&str> {
        self.open.as_ref()?.problem.as_deref()
    }
    fn clear_problem(&mut self) {
        if let Some(open) = self.open.as_mut() {
            open.problem = None;
        }
    }
    fn reject_rename(&mut self, problem: impl Into<String>) {
        if let Some(open) = self.open.as_mut() {
            open.problem = Some(problem.into());
        }
    }
    fn wait_for(&mut self, pending: Pending, notice: Option<String>) {
        self.pending = Some(pending);
        self.pending_notice = notice;
    }
    fn cancel_pending(&mut self) {
        self.pending = None;
        self.pending_notice = None;
    }
    pub(super) fn has_pending(&self) -> bool {
        self.pending.is_some()
    }
    /// Read what the host published back and turn it into one inline line.
    /// The host stays authoritative; this only confirms what it changed.
    /// Returns the stamp of a new confirmation, for [`Self::fade_feedback`].
    pub(crate) fn reconcile(&mut self, store: &Store) -> Option<u64> {
        self.pending.as_ref()?;
        let confirmed = match &self.pending {
            Some(Pending::Rename { thread, name })
                if store
                    .catalog_row(thread)
                    .is_some_and(|row| row.title() == name.as_str()) =>
            {
                Some(format!("Renamed this session to “{name}”."))
            }
            Some(Pending::GenerateTitle { thread, before }) => store
                .catalog_row(thread)
                .map(|row| row.title())
                .filter(|title| !title.is_empty() && *title != before.as_str())
                .map(|title| format!("Generated title “{title}”.")),
            Some(Pending::Fork { source }) if store.selected().is_some_and(|id| id != source) => {
                Some("Forked into a new session.".to_owned())
            }
            Some(Pending::Archive { thread }) if store.archived_threads().contains(thread) => {
                Some("Archived this session. Its transcript stays on the host.".to_owned())
            }
            _ => None,
        };
        if let Some(feedback) = confirmed {
            self.pending = None;
            self.pending_notice = None;
            return Some(self.say(feedback));
        }
        if store.state() != &Connection::Ready {
            // A closed or reconnecting route ends the wait; the sheet already
            // says to reconnect, and the next look may try again.
            self.pending = None;
            self.pending_notice = None;
        } else if matches!(self.pending, Some(Pending::Fork { .. })) && !store.opening_thread() {
            // The replica clears the opening request without selecting a fork,
            // so the host refused it or answered with an error.
            self.pending = None;
            self.pending_notice = None;
        } else if store.notice() != self.pending_notice.as_deref() {
            // A notice that appeared after the request is the host's answer; it
            // is already on screen. A notice from before it is not.
            self.pending = None;
            self.pending_notice = None;
        }
        None
    }
}

impl Mobile {
    /// The three thread edits for the unified Tools sheet: Rename, Fork and
    /// Archive, with the host's own availability beside each.
    pub(crate) fn session_edit_rows(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.screen != Screen::Conversation {
            return None;
        }
        let thread = self.owner()?.to_owned();
        let store = self.store()?;
        if store.selected() != Some(thread.as_str()) {
            return None;
        }
        let availability = Availability::of(store, &thread);
        let session_link_url = self
            .scope
            .as_ref()
            .and_then(|scope| session_link::format(&self.origin, scope, &thread));
        if !availability.any && session_link_url.is_none() {
            return None;
        }
        let waiting = self.session_actions.has_pending();
        let p = Palette::get(cx);
        let rename_thread = thread.clone();
        let generate_thread = thread.clone();
        let fork_thread = thread.clone();
        let archive_thread = thread.clone();
        let copy_row = session_link_url.map(|url| {
            let copy_key =
                code_copy::scoped_key(&self.origin, &thread, "", "session-link", None, &url);
            let label = match code_copy::state(&copy_key) {
                code_copy::CopyState::Idle => "Copy session link",
                code_copy::CopyState::Copied => "Copied session link ✓",
                code_copy::CopyState::Failed => "Copy failed",
            };
            button("tools-session-copy-link", label)
                .w_full()
                .on_click(cx.listener(move |_, _, _, cx| {
                    code_copy::copy_text(copy_key.clone(), &url, cx);
                }))
        });
        Some(
            super::column()
                .gap_1()
                .when(waiting, |rows| rows.child(Self::waiting_control(p, cx)))
                .when(availability.any, |rows| {
                    rows.child(action_row(
                        "tools-session-rename",
                        "Rename",
                        availability.rename,
                        waiting,
                        false,
                        p,
                        cx.listener(move |app, _, window, cx| {
                            if app.owner() != Some(rename_thread.as_str()) {
                                return;
                            }
                            arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                            app.conversation_tools_open = false;
                            app.session_actions.open_menu(rename_thread.clone(), false);
                            app.begin_rename(window, cx);
                            cx.notify();
                        }),
                    ))
                    .when(availability.can_generate, |rows| {
                        rows.child(action_row(
                            "tools-session-generate-title",
                            "Generate title",
                            availability.generate_title,
                            waiting,
                            false,
                            p,
                            cx.listener(move |app, _, window, cx| {
                                if app.owner() != Some(generate_thread.as_str()) {
                                    return;
                                }
                                arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                                app.conversation_tools_open = false;
                                app.session_actions
                                    .open_menu(generate_thread.clone(), false);
                                app.generate_title_session(window, cx);
                            }),
                        ))
                    })
                    .child(action_row(
                        "tools-session-fork",
                        "Fork",
                        availability.fork,
                        waiting,
                        false,
                        p,
                        cx.listener(move |app, _, window, cx| {
                            if app.owner() != Some(fork_thread.as_str()) {
                                return;
                            }
                            arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                            app.conversation_tools_open = false;
                            app.session_actions.open_menu(fork_thread.clone(), false);
                            app.fork_session(window, cx);
                        }),
                    ))
                    .child(action_row(
                        "tools-session-archive",
                        "Archive",
                        availability.archive,
                        waiting,
                        true,
                        p,
                        cx.listener(move |app, _, window, cx| {
                            if app.owner() != Some(archive_thread.as_str()) {
                                return;
                            }
                            app.conversation_tools_open = false;
                            app.session_actions.open_menu(archive_thread.clone(), false);
                            app.archive_session(window, cx);
                        }),
                    ))
                })
                .when_some(copy_row, |rows, control| rows.child(control))
                .into_any_element(),
        )
    }

    fn waiting_control(palette: Palette, cx: &mut Context<Self>) -> gpui::Div {
        super::column()
            .gap_1()
            .child(arcade::banner(
                palette,
                Tone::Accent,
                "WAITING",
                "Waiting for the host to confirm this action.",
                cx,
            ))
            .child(
                button("session-actions-stop-waiting", "Stop waiting")
                    .on_click(cx.listener(|app, _, _, cx| app.cancel_wait(cx))),
            )
    }

    /// The session terminal row for the Tools sheet's WORKERS & TERMINAL group.
    pub(crate) fn session_terminal_row(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.screen != Screen::Conversation {
            return None;
        }
        let (pairing, scope, thread) = self.session_terminal_target()?;
        let (pairing, scope, thread) = (pairing.to_owned(), scope.clone(), thread.to_owned());
        Some(
            button("session-terminal", "Session terminal")
                .w_full()
                .disabled(self.session_actions.has_pending())
                .on_click(cx.listener(move |app, _, window, cx| {
                    if app.session_terminal_target()
                        == Some((pairing.as_str(), &scope, thread.as_str()))
                        && !app.session_actions.has_pending()
                        && let Some(client) = app.client.clone()
                    {
                        app.conversation_tools_open = false;
                        app.show_session_terminal(
                            client,
                            scope.clone(),
                            thread.clone(),
                            None,
                            window,
                            cx,
                        );
                    }
                }))
                .into_any_element(),
        )
    }

    /// Whether the Tools sheet has any thread action to show.
    pub(crate) fn session_actions_available(&self) -> bool {
        if self.screen != Screen::Conversation {
            return false;
        }
        let (Some(thread), Some(store)) = (self.owner(), self.store()) else {
            return false;
        };
        Availability::of(store, thread).any
            || self.session_terminal_target().is_some()
            || self
                .scope
                .as_ref()
                .and_then(|scope| session_link::format(&self.origin, scope, thread))
                .is_some()
    }

    /// The inline sheet, shown only for the thread the conversation shows.
    pub(crate) fn session_actions_sheet(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.screen != Screen::Conversation {
            return None;
        }
        let thread = self.session_actions.thread()?.to_owned();
        let store = self.store()?;
        if self.owner() != Some(thread.as_str()) {
            return None;
        }
        let availability = Availability::of(store, &thread);
        let step = self.session_actions.step().unwrap_or(Step::Menu);
        let waiting = self.session_actions.has_pending();
        let p = Palette::get(cx);
        // The sheet scrolls where the keyboard or landscape leaves it too little.
        let mut card = arcade::card(p)
            .id("session-actions-sheet")
            .flex_shrink_1()
            .min_h_0()
            .overflow_y_scroll()
            .border_color(rgb(p.line_strong))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .min_w_0()
                    .child(div().flex_1().min_w_0().child(arcade::section_rule(
                        p,
                        match step {
                            Step::Menu => "SESSION",
                            Step::Rename => "RENAME SESSION",
                        },
                        cx,
                    )))
                    .child(
                        button("session-actions-close", "Close")
                            .min_h(px(CLOSE_HEIGHT))
                            .on_click(cx.listener(|app, _, _, cx| {
                                arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                                app.session_actions.close();
                                cx.notify();
                            })),
                    ),
            );
        match step {
            Step::Menu => {
                let copy_link = self
                    .scope
                    .as_ref()
                    .and_then(|scope| session_link::format(&self.origin, scope, &thread))
                    .map(|url| {
                        let copy_key = code_copy::scoped_key(
                            &self.origin,
                            &thread,
                            "",
                            "session-link",
                            None,
                            &url,
                        );
                        let label = match code_copy::state(&copy_key) {
                            code_copy::CopyState::Idle => "Copy session link",
                            code_copy::CopyState::Copied => "Copied session link ✓",
                            code_copy::CopyState::Failed => "Copy failed",
                        };
                        button("session-copy-link", label)
                            .w_full()
                            .on_click(cx.listener(move |_, _, _, cx| {
                                code_copy::copy_text(copy_key.clone(), &url, cx);
                            }))
                    });
                card = card
                    .child(action_row(
                        "session-rename",
                        "Rename session",
                        availability.rename,
                        waiting,
                        false,
                        p,
                        cx.listener(|app, _, window, cx| app.begin_rename(window, cx)),
                    ))
                    .when(availability.can_generate, |card| {
                        card.child(action_row(
                            "session-generate-title",
                            "Generate title",
                            availability.generate_title,
                            waiting,
                            false,
                            p,
                            cx.listener(|app, _, window, cx| {
                                app.generate_title_session(window, cx)
                            }),
                        ))
                    })
                    .child(action_row(
                        "session-fork",
                        "Fork session",
                        availability.fork,
                        waiting,
                        false,
                        p,
                        cx.listener(|app, _, window, cx| app.fork_session(window, cx)),
                    ))
                    .child(action_row(
                        "session-archive",
                        "Archive session",
                        availability.archive,
                        waiting,
                        true,
                        p,
                        cx.listener(|app, _, window, cx| app.archive_session(window, cx)),
                    ))
                    .when_some(copy_link, |card, control| card.child(control));
                if let Some((pairing, scope, thread)) = self.session_terminal_target() {
                    let (pairing, scope, thread) =
                        (pairing.to_owned(), scope.clone(), thread.to_owned());
                    card = card
                        .child(arcade::section_rule(p, "WORKERS & TERMINAL", cx))
                        .child(
                            button("session-terminal", "Open session terminal")
                                .w_full()
                                .disabled(waiting)
                                .on_click(cx.listener(move |app, _, window, cx| {
                                    if app.session_terminal_target()
                                        == Some((pairing.as_str(), &scope, thread.as_str()))
                                        && !app.session_actions.has_pending()
                                        && let Some(client) = app.client.clone()
                                    {
                                        app.show_session_terminal(
                                            client,
                                            scope.clone(),
                                            thread.clone(),
                                            None,
                                            window,
                                            cx,
                                        );
                                    }
                                })),
                        );
                }
                if waiting {
                    card = card.child(Self::waiting_control(p, cx));
                }
            }
            Step::Rename => {
                if let Some((_, input)) = self.session_actions.rename_input() {
                    let empty = input.read(cx).value().trim().is_empty();
                    let ready = availability.rename.enabled && !waiting;
                    card = card
                        .child(keyboard_on_tap(
                            Input::new(&input).min_h(px(arcade::TOUCH_TARGET)),
                            input.read(cx).focus_handle(cx),
                        ))
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .gap_2()
                                .child(
                                    arcade::primary_keycap(
                                        button("session-rename-save", "Save name"),
                                        p,
                                    )
                                    .disabled(empty || !ready)
                                    .on_click(
                                        cx.listener(|app, _, window, cx| {
                                            app.save_rename(window, cx)
                                        }),
                                    ),
                                )
                                .child(button("session-rename-cancel", "Cancel").on_click(
                                    cx.listener(|app, _, _, cx| {
                                        arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                                        app.session_actions.close();
                                        cx.notify();
                                    }),
                                )),
                        );
                    if !availability.rename.enabled {
                        card = card.child(arcade::banner(
                            p,
                            Tone::Warning,
                            "UNAVAILABLE",
                            availability.rename.reason,
                            cx,
                        ));
                    } else if waiting {
                        card = card.child(arcade::banner(
                            p,
                            Tone::Accent,
                            "WAITING",
                            "Waiting for the host to apply the last change.",
                            cx,
                        ));
                    }
                }
                if let Some(problem) = self.session_actions.problem() {
                    card = card.child(arcade::banner_dismiss(
                        p,
                        Tone::Error,
                        "RENAME ERROR",
                        problem.to_owned(),
                        "dismiss-session-rename-error",
                        cx.listener(|app, _, _, cx| {
                            app.session_actions.clear_problem();
                            cx.notify();
                        }),
                        cx,
                    ));
                }
            }
        }
        Some(card.into_any_element())
    }

    fn begin_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(thread) = self.session_actions.thread().map(str::to_owned) else {
            return;
        };
        let title = self
            .store()
            .and_then(|store| store.catalog_row(&thread).map(|row| row.title().to_owned()))
            .unwrap_or_default();
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("Session name"));
        input.update(cx, |input, cx| input.set_value(title, window, cx));
        let focus = input.read(cx).focus_handle(cx);
        let subscription = cx.subscribe_in(&input, window, |app, _, event, window, cx| {
            keyboard(event, window, cx);
            match event {
                InputEvent::PressEnter { .. } => app.save_rename(window, cx),
                // The save button follows the value typed on the phone.
                _ => cx.notify(),
            }
        });
        self.session_actions.start_rename(input, subscription);
        window.on_next_frame(move |window, cx| focus.focus(window, cx));
        cx.notify();
    }

    fn save_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((thread, input)) = self.session_actions.rename_input() else {
            return;
        };
        let availability = match self.store() {
            Some(store) => Availability::of(store, &thread),
            None => return,
        };
        // A hardware keyboard's Return reaches this even with Save disabled.
        if self.session_actions.has_pending() {
            self.session_actions
                .reject_rename("Waiting for the host to apply the last change.");
            cx.notify();
            return;
        }
        if !availability.rename.enabled {
            self.session_actions
                .reject_rename(availability.rename.reason);
            cx.notify();
            return;
        }
        let name = input.read(cx).value().trim().to_owned();
        if name.is_empty() {
            self.session_actions.reject_rename("Enter a session name.");
            cx.notify();
            return;
        }
        self.session_actions.close();
        let notice = self.store().and_then(Store::notice).map(str::to_owned);
        self.session_actions.wait_for(
            Pending::Rename {
                thread: thread.clone(),
                name: name.clone(),
            },
            notice,
        );
        if self.action(Action::RenameThread(thread, name), window, cx) {
            arcade::haptics::trigger(arcade::haptics::Haptic::Success);
        } else {
            self.session_actions.cancel_pending();
        }
        cx.notify();
    }

    fn generate_title_session(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(thread) = self.session_actions.thread().map(str::to_owned) else {
            return;
        };
        if self.session_actions.has_pending()
            || !self
                .store()
                .is_some_and(|store| Availability::of(store, &thread).generate_title.enabled)
        {
            return;
        }
        let before = self
            .store()
            .and_then(|store| store.catalog_row(&thread).map(|row| row.title().to_owned()))
            .unwrap_or_default();
        self.session_actions.close();
        let notice = self.store().and_then(Store::notice).map(str::to_owned);
        self.session_actions.wait_for(
            Pending::GenerateTitle {
                thread: thread.clone(),
                before,
            },
            notice,
        );
        if self.action(Action::GenerateTitle(thread), window, cx) {
            arcade::haptics::trigger(arcade::haptics::Haptic::Light);
        } else {
            self.session_actions.cancel_pending();
        }
        cx.notify();
    }

    fn fork_session(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(thread) = self.session_actions.thread().map(str::to_owned) else {
            return;
        };
        self.session_actions.close();
        let notice = self.store().and_then(Store::notice).map(str::to_owned);
        self.session_actions.wait_for(
            Pending::Fork {
                source: thread.clone(),
            },
            notice,
        );
        if self.action(Action::ForkThread(thread), window, cx) {
            arcade::haptics::trigger(arcade::haptics::Haptic::Medium);
        } else {
            self.session_actions.cancel_pending();
        }
        cx.notify();
    }

    fn cancel_wait(&mut self, cx: &mut Context<Self>) {
        self.session_actions.cancel_pending();
        cx.notify();
    }

    fn archive_session(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(thread) = self.session_actions.thread().map(str::to_owned) else {
            return;
        };
        if self.session_actions.has_pending()
            || !self
                .store()
                .is_some_and(|store| Availability::of(store, &thread).archive.enabled)
        {
            return;
        }
        self.session_actions.close();
        let notice = self.store().and_then(Store::notice).map(str::to_owned);
        self.session_actions.wait_for(
            Pending::Archive {
                thread: thread.clone(),
            },
            notice,
        );
        if self.action(Action::ArchiveThread(thread), window, cx) {
            arcade::haptics::trigger(arcade::haptics::Haptic::Warning);
        } else {
            self.session_actions.cancel_pending();
        }
        cx.notify();
    }
}

/// One action button at the 44pt touch height, with the reason the host would
/// refuse it kept under the button rather than hidden.
fn action_row(
    id: impl Into<ElementId>,
    label: &'static str,
    state: ActionState,
    waiting: bool,
    danger: bool,
    p: Palette,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut gpui::App) + 'static,
) -> gpui::Div {
    let enabled = state.enabled && !waiting;
    let mut control = button(id, label)
        .w_full()
        .on_click(on_click)
        .disabled(!enabled);
    if danger {
        control = control.danger();
    }
    let mut row = super::column().gap_1().child(control);
    if !enabled {
        let reason = if waiting || state.reason.is_empty() {
            "Waiting for the host to apply the last change."
        } else {
            state.reason
        };
        row = row.child(div().text_xs().text_color(rgb(p.muted)).child(reason));
    }
    row
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_explicit_close_meets_the_touch_target() {
        assert!(CLOSE_HEIGHT >= 44.);
        assert_eq!(CLOSE_HEIGHT, arcade::TOUCH_TARGET);
    }

    #[test]
    fn a_closed_sheet_has_no_thread_and_no_pending_request() {
        let mut sheet = SessionActions::default();
        assert!(sheet.thread().is_none());
        sheet.close();
        assert!(sheet.thread().is_none());
        assert!(!sheet.has_pending());
    }

    #[test]
    fn a_confirmation_fades_without_taking_a_newer_line_with_it() {
        let mut sheet = SessionActions::default();
        let renamed = sheet.say("Renamed".into());
        sheet.archived(false);
        sheet.fade_feedback(renamed);
        assert_eq!(sheet.feedback(), Some("This session was archived."));
        let forked = sheet.say("Forked".into());
        sheet.fade_feedback(forked);
        assert_eq!(sheet.feedback(), None);
    }

    #[test]
    fn a_requested_archive_fades_and_one_from_elsewhere_stays() {
        let mut sheet = SessionActions::default();
        let stamp = sheet.archived(true).expect("a requested archive fades");
        sheet.fade_feedback(stamp);
        assert_eq!(sheet.feedback(), None);
        assert_eq!(sheet.archived(false), None);
        assert_eq!(sheet.feedback(), Some("This session was archived."));
    }
}
