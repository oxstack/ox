//! The session action sheet for the open thread: rename, fork and archive.
//!
//! The sheet reuses the shared `Store` actions and the host's own capability
//! answer: a button is enabled and its effect is explained only when the host
//! would accept it. The host applies every change and publishes it back; the
//! phone never writes a title, a catalog entry or a draft on its own.
use super::{Mobile, Screen, button, keyboard};
use crate::{
    arcade::{self, Palette, Tone},
    keyboard_on_tap,
};
use gpui::{
    AnyElement, AppContext as _, ClickEvent, Context, ElementId, Entity, Focusable as _,
    IntoElement, ParentElement as _, Styled as _, Subscription, Window, div, rgb,
};
use gpui_component::{
    Disableable as _, Selectable as _,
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

/// What the phone has asked the host to do and has not seen answered yet.
#[derive(Clone, PartialEq, Eq)]
enum Pending {
    Rename { thread: String, name: String },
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

/// Sheet state that outlives one frame, kept apart from the conversation.
#[derive(Default)]
pub(crate) struct SessionActions {
    open: Option<Open>,
    pending: Option<Pending>,
    /// The scope's notice when the request went out. A notice that appears
    /// later is the host's answer; one that was already showing is not.
    pending_notice: Option<String>,
    feedback: Option<String>,
    _rename_draft: Option<Subscription>,
}

/// One action as the host's capabilities describe it.
#[derive(Clone, Copy)]
struct ActionState {
    enabled: bool,
    reason: &'static str,
}

/// What this session offers right now. The same conditions the host uses for
/// its `rename`, `fork` and `archive` capabilities (`store::projection`).
struct Availability {
    any: bool,
    rename: ActionState,
    fork: ActionState,
    archive: ActionState,
}

impl Availability {
    fn of(store: &Store, thread: &str) -> Self {
        let ready = store.state() == &Connection::Ready;
        let manage = store.can_manage_thread(thread);
        let metadata = manage && store.can_edit_thread_metadata();
        let native_live = store.is_native_live(thread);
        let offline = "Reconnect to this host to change this session.";
        Self {
            any: manage || metadata,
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
    pub(crate) fn archived(&mut self, requested: bool) {
        self.pending = None;
        self.pending_notice = None;
        self.feedback = Some(if requested {
            "Archived this session. Its transcript stays on the host.".into()
        } else {
            "This session was archived.".into()
        });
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
    fn show_step(&mut self, step: Step) {
        if let Some(open) = self.open.as_mut() {
            open.step = step;
            open.problem = None;
            if step != Step::Rename {
                open.input = None;
                self._rename_draft = None;
            }
        }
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
    fn has_pending(&self) -> bool {
        self.pending.is_some()
    }
    /// Read what the host published back and turn it into one inline line.
    /// The host stays authoritative; this only confirms what it changed.
    pub(crate) fn reconcile(&mut self, store: &Store) {
        if self.pending.is_none() {
            return;
        }
        let confirmed = match &self.pending {
            Some(Pending::Rename { thread, name })
                if store
                    .catalog_row(thread)
                    .is_some_and(|row| row.title() == name.as_str()) =>
            {
                Some(format!("Renamed this session to “{name}”."))
            }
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
            self.feedback = Some(feedback);
        } else if store.state() != &Connection::Ready {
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
    }
}

impl Mobile {
    /// The conversation header button that opens the sheet.
    pub(crate) fn session_actions_button(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.screen != Screen::Conversation {
            return None;
        }
        let thread = self.owner()?.to_owned();
        let open = self.session_actions.thread() == Some(thread.as_str());
        if !open
            && !Availability::of(self.store()?, &thread).any
            && self.session_terminal_target().is_none()
        {
            return None;
        }
        let label = if open { "Close" } else { "Actions" };
        Some(
            button("session-actions", label)
                .selected(open)
                .on_click(cx.listener(move |app, _, window, cx| {
                    app.toggle_session_actions(thread.clone(), window, cx);
                }))
                .into_any_element(),
        )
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
        let mut card =
            arcade::card(p)
                .border_color(rgb(p.line_strong))
                .child(arcade::section_rule(
                    p,
                    match step {
                        Step::Menu => "SESSION ACTIONS",
                        Step::Rename => "RENAME SESSION",
                    },
                    cx,
                ));
        match step {
            Step::Menu => {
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
                    ));
                if let Some((pairing, scope, thread)) = self.session_terminal_target() {
                    let (pairing, scope, thread) =
                        (pairing.to_owned(), scope.clone(), thread.to_owned());
                    card = card.child(arcade::section_rule(p, "TERMINAL", cx)).child(
                        button("session-terminal", "Open session terminal")
                            .w_full()
                            .disabled(waiting)
                            .on_click(cx.listener(move |app, _, window, cx| {
                                if app.session_terminal_target()
                                    == Some((pairing.as_str(), &scope, thread.as_str()))
                                    && !app.session_actions.has_pending()
                                    && let Some(client) = app.client.clone()
                                {
                                    app.show_terminal(
                                        client,
                                        scope.clone(),
                                        Some(thread.clone()),
                                        window,
                                        cx,
                                    );
                                }
                            })),
                    );
                }
                if waiting {
                    // A user-controlled way out of a request whose answer never
                    // came, without leaving the conversation.
                    card = card
                        .child(arcade::banner(
                            p,
                            Tone::Accent,
                            "WAITING",
                            "Waiting for the host to confirm this action.",
                            cx,
                        ))
                        .child(
                            button("session-actions-stop-waiting", "Stop waiting")
                                .on_click(cx.listener(|app, _, _, cx| app.cancel_wait(cx))),
                        );
                }
            }
            Step::Rename => {
                if let Some((_, input)) = self.session_actions.rename_input() {
                    let empty = input.read(cx).value().trim().is_empty();
                    let ready = availability.rename.enabled && !waiting;
                    card = card
                        .child(keyboard_on_tap(
                            Input::new(&input),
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
                                .child(
                                    button("session-rename-cancel", "Cancel").on_click(
                                        cx.listener(|app, _, _, cx| app.return_to_menu(cx)),
                                    ),
                                ),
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
                    card = card.child(arcade::banner(
                        p,
                        Tone::Error,
                        "RENAME ERROR",
                        problem.to_owned(),
                        cx,
                    ));
                }
            }
        }
        Some(card.into_any_element())
    }

    fn toggle_session_actions(
        &mut self,
        thread: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.session_actions.thread() == Some(thread.as_str()) {
            arcade::haptics::trigger(arcade::haptics::Haptic::Light);
            self.session_actions.close();
        } else {
            window.blur(cx);
            arcade::haptics::trigger(arcade::haptics::Haptic::Light);
            self.conversation_tools_open = false;
            self.access_picker.close();
            // Only an opening thread is a request the replica can still
            // confirm; every other wait is resettable by looking again.
            let keep_pending = matches!(self.session_actions.pending, Some(Pending::Fork { .. }))
                && self.store().is_some_and(Store::opening_thread);
            self.session_actions.open_menu(thread, keep_pending);
        }
        cx.notify();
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
            keyboard(event);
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

    fn return_to_menu(&mut self, cx: &mut Context<Self>) {
        self.session_actions.show_step(Step::Menu);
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
