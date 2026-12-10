//! The permission picker for the open conversation and for the next one.
//!
//! The host is the only authority for which modes exist. The phone lists the
//! runtime's own `Access::choices` and shows the mode the host last confirmed.
//! The live session uses `SetAccess`; a new conversation uses `SetNextAccess`,
//! and only where the connected host advertised the matching capability.
//! Applying is one explicit action, and the host keeps every server check,
//! worker ceiling and YOLO rule. Standing session YOLO grants for workers and
//! handoffs use `Action::YoloGrant`; the session switch for commands on
//! linked hosts uses `Action::LinkedShellGrant` and its state comes from
//! `Store::linked_shell_grant`.
use super::{Mobile, Screen, button};
use crate::arcade::{self, Palette, Tone};
use gpui::{
    AnyElement, Context, FontWeight, InteractiveElement as _, IntoElement, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, Window, div, prelude::FluentBuilder as _, px,
    relative, rgb,
};
use gpui_component::{Disableable as _, Selectable as _, button::ButtonVariants as _};
use ox_desk_core::{
    actions::Action,
    host_protocol::Scope,
    runtime::{Access, Runtime},
    store::{Connection, Store},
};

/// Which permission scope the sheet is editing.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Target {
    Session,
    Next,
}

impl Target {
    fn label(self) -> &'static str {
        match self {
            Self::Session => "This session",
            Self::Next => "Next conversation",
        }
    }
}

struct Open {
    /// The scope the sheet was opened in. A different subscription closes it.
    scope: Scope,
    /// The conversation the sheet belongs to. `None` is a new conversation.
    thread: Option<String>,
    target: Target,
    /// A mode the phone has highlighted and not applied. `None` follows the host.
    choice: Option<Access>,
    problem: Option<String>,
}

type OpenInfo<'a> = (
    Scope,
    Option<String>,
    Target,
    Option<Access>,
    Option<&'a str>,
);

#[derive(Clone, PartialEq, Eq)]
enum Pending {
    Session { thread: String, mode: Access },
    Next { mode: Access },
}

/// Where the phone is in one permission change.
#[derive(Default)]
pub(crate) struct AccessPicker {
    open: Option<Open>,
    pending: Option<Pending>,
    feedback: Option<String>,
}

/// What the host advertises for one target right now.
#[derive(Clone, Copy)]
struct Capability {
    offered: bool,
    ready: bool,
}

impl Capability {
    fn enabled(self) -> bool {
        self.offered && self.ready
    }
    fn reason(self, target: Target) -> &'static str {
        if !self.ready {
            "Reconnect to this host to change permissions."
        } else if self.offered {
            ""
        } else {
            match target {
                Target::Session => "This host does not offer permission changes for this session.",
                Target::Next => {
                    "This host does not offer permission changes for the next conversation."
                }
            }
        }
    }
}

fn capability(store: &Store, target: Target, thread: Option<&str>) -> Capability {
    Capability {
        offered: match target {
            Target::Session => thread.is_some_and(|id| store.can_change_access(id)),
            Target::Next => store.can_change_next_access(),
        },
        ready: store.state() == &Connection::Ready
            || (target == Target::Session
                && store.state() == &Connection::Connecting
                && thread.is_some_and(|id| store.is_ended(id) && store.can_change_access(id))),
    }
}

fn conversation_target(store: &Store, owner: Option<&str>) -> Option<Target> {
    match owner {
        Some(_) => Some(Target::Session),
        None => store.can_change_next_access().then_some(Target::Next),
    }
}

fn current(store: &Store, target: Target, thread: Option<&str>) -> Option<Access> {
    match target {
        Target::Session => store.displayed_access(Some(thread?)),
        Target::Next => store.displayed_access(None),
    }
}

fn choices(store: &Store, target: Target, thread: Option<&str>) -> Vec<Access> {
    match target {
        Target::Session => thread.map_or_else(Vec::new, |id| store.session_access_choices(id)),
        Target::Next => Access::choices(store.profile().route.runtime).to_vec(),
    }
}

/// Whether the standing session YOLO grant control should appear for this target,
/// and whether the grant is currently active (`Some(true)` = granted, `Some(false)` = not yet granted).
fn yolo_grant_state(store: &Store, target: Target, thread: Option<&str>) -> Option<bool> {
    if target != Target::Session {
        return None;
    }
    let id = thread?;
    let granted = store
        .session_mark(id, "yolo_grant")
        .is_some_and(|v| v == true);
    let effective = store.applied_access(Some(id));
    (granted || effective.is_some_and(Access::bypasses_permissions)).then_some(granted)
}

impl AccessPicker {
    pub(crate) fn belongs_to(&self, owner: Option<&str>) -> bool {
        self.open
            .as_ref()
            .is_some_and(|open| open.thread.as_deref() == owner)
    }
    pub(crate) fn feedback(&self) -> Option<&str> {
        self.feedback.as_deref()
    }
    pub(crate) fn clear_feedback(&mut self) {
        self.feedback = None;
    }
    /// Leaving a screen drops the sheet and every wait that belonged to it.
    pub(crate) fn navigate(&mut self) {
        self.open = None;
        self.pending = None;
        self.feedback = None;
    }
    pub(crate) fn close(&mut self) {
        self.open = None;
        self.pending = None;
    }
    fn open(&mut self, scope: Scope, thread: Option<String>, target: Target) {
        self.open = Some(Open {
            scope,
            thread,
            target,
            choice: None,
            problem: None,
        });
        self.pending = None;
        self.feedback = None;
    }
    fn toggle(&mut self, scope: Scope, thread: Option<String>, target: Target) {
        if self
            .open
            .as_ref()
            .is_some_and(|open| open.scope == scope && open.thread == thread)
        {
            self.close();
        } else {
            self.open(scope, thread, target);
        }
    }
    fn info(&self) -> Option<OpenInfo<'_>> {
        let open = self.open.as_ref()?;
        Some((
            open.scope.clone(),
            open.thread.clone(),
            open.target,
            open.choice,
            open.problem.as_deref(),
        ))
    }
    fn select_target(&mut self, target: Target) {
        if let Some(open) = self.open.as_mut() {
            open.target = target;
            open.choice = None;
            open.problem = None;
        }
        self.feedback = None;
    }
    fn select(&mut self, mode: Access) {
        if let Some(open) = self.open.as_mut() {
            open.choice = Some(mode);
            open.problem = None;
        }
        self.feedback = None;
    }
    fn reject(&mut self, problem: impl Into<String>) {
        if let Some(open) = self.open.as_mut() {
            open.problem = Some(problem.into());
        }
    }
    fn problem(&self) -> Option<&str> {
        self.open.as_ref()?.problem.as_deref()
    }
    fn clear_problem(&mut self) {
        if let Some(open) = self.open.as_mut() {
            open.problem = None;
        }
    }
    fn has_pending(&self) -> bool {
        self.pending.is_some()
    }
    fn wait_for(&mut self, pending: Pending) {
        self.pending = Some(pending);
        self.feedback = None;
    }
    fn cancel_pending(&mut self) {
        self.pending = None;
    }
    fn stop_waiting(&mut self) {
        self.pending = None;
        if let Some(open) = self.open.as_mut() {
            open.problem = None;
        }
        self.feedback = Some("Stopped waiting. The host's confirmed mode stays on screen.".into());
    }
    /// Read what the host published back and turn it into one inline line.
    /// The host stays authoritative; this only confirms what it changed. The
    /// scope-wide notice is deliberately not consulted: it can change for an
    /// unrelated error, a worker event or a snapshot, so only the advertised
    /// mode confirms this command. A host that refuses it shows its general
    /// error in the existing notice UI, and the user can stop waiting.
    pub(crate) fn reconcile(&mut self, store: &Store, scope: Option<&Scope>, owner: Option<&str>) {
        let Some(open) = self.open.as_ref() else {
            return;
        };
        if scope != Some(&open.scope) || open.thread.as_deref() != owner {
            self.close();
            return;
        }
        let Some(pending) = self.pending.clone() else {
            return;
        };
        // The advertised mode decides first, even when a reconnect or a mode
        // change has temporarily withdrawn the `access` capability.
        let applied_session = match &pending {
            Pending::Session { thread, .. } => store.applied_access(Some(thread)),
            Pending::Next { .. } => None,
        };
        let planned_session = match &pending {
            Pending::Session { thread, .. } => store.claude_resume_access(thread),
            Pending::Next { .. } => None,
        };
        let queued = matches!(
            &pending,
            Pending::Session { thread, mode } if store.queued_access(thread) == Some(*mode)
        );
        let applied = wait_applied(
            &pending,
            applied_session,
            planned_session,
            store.next_access(),
        );
        if applied || queued {
            self.cancel_pending();
            if let Some(open) = self.open.as_mut() {
                open.choice = None;
                open.problem = None;
            }
            let mode = match &pending {
                Pending::Session { mode, .. } | Pending::Next { mode } => *mode,
            };
            let planned = matches!(&pending, Pending::Session { .. })
                && applied_session.is_none()
                && planned_session.is_some();
            self.feedback = Some(match pending {
                Pending::Session { .. } if queued => {
                    format!(
                        "This session will use {} after the current turn.",
                        mode.label()
                    )
                }
                Pending::Session { .. } if planned => {
                    format!("The saved session will resume in {}.", mode.label())
                }
                Pending::Session { .. } => {
                    format!("Permissions for this session are now {}.", mode.label())
                }
                Pending::Next { .. } => {
                    format!("The next conversation will start in {}.", mode.label())
                }
            });
        }
        // Otherwise keep waiting: the host may still apply it, the connection
        // may come back, and "Stop waiting" is the deliberate way out.
    }
}

/// Whether the host advertised the exact mode this request asked for.
fn wait_applied(
    pending: &Pending,
    applied_session: Option<Access>,
    planned_session: Option<Access>,
    next_access: Option<Access>,
) -> bool {
    match pending {
        // A live session confirms through `access`; a saved one through the
        // resume mode the host publishes until it starts.
        Pending::Session { mode, .. } => {
            applied_session == Some(*mode)
                || (applied_session.is_none() && planned_session == Some(*mode))
        }
        // The host publishes the next draft's chosen mode as `next_access`.
        Pending::Next { mode } => next_access == Some(*mode),
    }
}

impl Mobile {
    /// The conversation header button that opens the picker.
    pub(crate) fn access_picker_button(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.screen != Screen::Conversation {
            return None;
        }
        let store = self.store()?;
        let owner = self.owner();
        let target = conversation_target(store, owner)?;
        let open = self.access_picker.belongs_to(owner);
        let active_mode = current(store, target, owner);
        let granted = yolo_grant_state(store, target, owner) == Some(true);
        let is_yolo = granted || active_mode.is_some_and(Access::bypasses_permissions);
        let label = if open {
            "Close"
        } else if granted && active_mode.is_some_and(Access::bypasses_permissions) {
            "YOLO + workers"
        } else {
            active_mode.map_or("Permissions", Access::label)
        };
        let mut control = button("session-permissions", label).selected(open);
        if is_yolo && !open {
            control = control.warning();
        }
        Some(
            control
                .accessibility_label(match active_mode {
                    Some(mode) if !open => format!("Permissions: {}", mode.label()),
                    _ => label.to_owned(),
                })
                .on_click(cx.listener(|app, _, window, cx| app.toggle_access_picker(window, cx)))
                .into_any_element(),
        )
    }

    /// The inline picker, shown only for the scope and conversation it was
    /// opened in.
    pub(crate) fn access_picker_sheet(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.screen != Screen::Conversation {
            return None;
        }
        let (scope, thread, target, choice, _) = self.access_picker.info()?;
        if self.scope.as_ref() != Some(&scope) || thread.as_deref() != self.owner() {
            return None;
        }
        let store = self.store()?;
        let session = capability(store, Target::Session, thread.as_deref());
        let next = capability(store, Target::Next, None);
        let capability = match target {
            Target::Session => session,
            Target::Next => next,
        };
        let current = current(store, target, thread.as_deref());
        let session_target = thread.as_deref().filter(|_| target == Target::Session);
        let queued = session_target.and_then(|id| store.queued_access(id));
        let after_turn = session_target.is_some_and(|id| store.can_queue_access(id));
        let modes = choices(store, target, thread.as_deref());
        let grant_state = yolo_grant_state(store, target, thread.as_deref());
        let shell_state = session_target.and_then(|id| store.linked_shell_grant(id));
        let waiting = self.access_picker.has_pending();
        let configured = queued.or(current);
        let selected = choice
            .filter(|mode| modes.contains(mode))
            .or_else(|| configured.filter(|mode| modes.contains(mode)));
        let changed = selected.is_some_and(|mode| Some(mode) != configured);
        let can_apply = capability.enabled()
            && !waiting
            && changed
            && selected.is_some_and(|m| modes.contains(&m));
        let changes_antigravity_process = store.profile().route.runtime == Runtime::Antigravity
            && session_target.is_some_and(|id| !store.is_ended(id))
            && selected.is_some_and(|mode| {
                current != Some(mode) && (mode == Access::Yolo || current == Some(Access::Yolo))
            });
        let p = Palette::get(cx);
        let current_is_yolo = current.is_some_and(Access::bypasses_permissions);
        let mut card = arcade::card(p)
            .id("session-permissions-sheet")
            .border_color(rgb(if current_is_yolo {
                p.warning
            } else {
                p.line_strong
            }))
            .max_h(relative(0.7))
            .overflow_y_scroll()
            .child(arcade::section_rule(p, "SESSION PERMISSIONS", cx));
        if thread.is_some() && (session.offered || next.offered) {
            card = card.child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .child(
                        button("permission-target-session", "This session")
                            .selected(target == Target::Session)
                            .disabled(waiting || !session.offered)
                            .on_click(cx.listener(|app, _, _, cx| {
                                app.select_access_target(Target::Session, cx)
                            })),
                    )
                    .child(
                        button("permission-target-next", "Next conversation")
                            .selected(target == Target::Next)
                            .disabled(waiting || !next.offered)
                            .on_click(cx.listener(|app, _, _, cx| {
                                app.select_access_target(Target::Next, cx)
                            })),
                    ),
            );
        }
        card = card.child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap_2()
                .child(arcade::eyebrow(
                    p,
                    Tone::Muted,
                    target.label().to_uppercase(),
                    cx,
                ))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1()
                        .when(current_is_yolo, |row| row.child(arcade::flame(p, 0)))
                        .child(arcade::status_pill(
                            p,
                            if current_is_yolo {
                                Tone::Warning
                            } else {
                                Tone::Accent
                            },
                            current.map_or(
                                match target {
                                    Target::Session => "Mode unknown",
                                    Target::Next => "Host default",
                                },
                                Access::label,
                            ),
                            cx,
                        )),
                ),
        );
        if let Some(mode) = queued {
            card = card.child(arcade::banner(
                p,
                Tone::Accent,
                "NEXT TURN",
                format!("{} will apply after the current turn.", mode.label()),
                cx,
            ));
        }
        if !capability.enabled() && !waiting {
            card = card.child(arcade::banner(
                p,
                Tone::Warning,
                "UNAVAILABLE",
                if target == Target::Session
                    && capability.ready
                    && thread
                        .as_deref()
                        .is_some_and(|id| store.thread_busy(id) || store.has_capability(id, "stop"))
                {
                    "Finish or stop this turn to change its permissions."
                } else {
                    capability.reason(target)
                },
                cx,
            ));
        }
        card = card.children(modes.into_iter().enumerate().map(|(index, mode)| {
            let is_selected = selected == Some(mode);
            let is_current = current == Some(mode);
            let is_yolo = mode.bypasses_permissions();
            let interactive = capability.enabled() && !waiting;
            let border = if is_selected && is_yolo {
                p.warning
            } else if is_selected {
                p.accent
            } else {
                p.line
            };
            let mut row = arcade::tappable_card(("permission-mode", index), p, is_selected)
                .gap(px(6.))
                .border_color(rgb(border))
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(if interactive { p.fg } else { p.muted }))
                                .child(mode.label()),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .gap_1()
                                .when(is_current, |badges| {
                                    badges.child(arcade::status_pill(
                                        p,
                                        if is_yolo {
                                            Tone::Warning
                                        } else {
                                            Tone::Success
                                        },
                                        "CURRENT",
                                        cx,
                                    ))
                                })
                                .when(is_selected && !is_current, |badges| {
                                    badges.child(arcade::status_pill(
                                        p,
                                        if is_yolo { Tone::Warning } else { Tone::Accent },
                                        "SELECTED",
                                        cx,
                                    ))
                                }),
                        ),
                )
                .when(is_yolo, |row| {
                    row.child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap_2()
                            .child(arcade::flame(p, 0))
                            .child(arcade::status_pill(
                                p,
                                Tone::Warning,
                                "BYPASSES APPROVALS",
                                cx,
                            )),
                    )
                })
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(p.muted))
                        .child(mode.description()),
                );
            if interactive {
                row = row
                    .on_click(cx.listener(move |app, _, _, cx| app.select_access_mode(mode, cx)));
            }
            row
        }));
        if changes_antigravity_process {
            card = card.child(arcade::banner(
                p,
                Tone::Muted,
                "REOPEN SESSION",
                "Antigravity reopens this conversation to switch YOLO on or off.",
                cx,
            ));
        }
        card = card.child(
            arcade::primary_keycap(
                button(
                    "permission-apply",
                    if after_turn {
                        "Apply after turn"
                    } else {
                        "Apply"
                    },
                ),
                p,
            )
            .w_full()
            .disabled(!can_apply)
            .on_click(cx.listener(|app, _, window, cx| app.apply_access(window, cx))),
        );
        if let (Some(granted), Some(thread_id)) = (grant_state, thread.clone()) {
            let next_grant = !granted;
            card =
                card.child(arcade::section_rule(p, "WORKERS AND HANDOFFS", cx))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_2()
                            .when(granted, |box_view| {
                                box_view.child(arcade::banner(
                                    p,
                                    Tone::Warning,
                                    "YOLO ALLOWED",
                                    "YOLO is allowed for workers and handoffs started here.",
                                    cx,
                                ))
                            })
                            .when(!granted, |box_view| {
                                box_view.child(div().text_xs().text_color(rgb(p.muted)).child(
                                    "Lets workers and handoffs start in YOLO without asking.",
                                ))
                            })
                            .child(
                                button(
                                    "permission-yolo-grant",
                                    if granted {
                                        "Revoke YOLO for workers and handoffs"
                                    } else {
                                        "Allow YOLO for workers and handoffs"
                                    },
                                )
                                .w_full()
                                .disabled(waiting || store.state() != &Connection::Ready)
                                .on_click(cx.listener(
                                    move |app, _, window, cx| {
                                        app.toggle_session_yolo_grant(
                                            thread_id.clone(),
                                            next_grant,
                                            window,
                                            cx,
                                        )
                                    },
                                )),
                            ),
                    );
        }
        if let (Some(on), Some(thread_id)) = (shell_state, thread.clone()) {
            card = card
                .child(arcade::section_rule(p, "LINKED HOSTS", cx))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .when(on, |box_view| {
                            box_view.child(arcade::banner(
                                p,
                                Tone::Warning,
                                "COMMANDS ALLOWED",
                                "This session runs commands on linked hosts without asking.",
                                cx,
                            ))
                        })
                        .when(!on, |box_view| {
                            box_view.child(div().text_xs().text_color(rgb(p.muted)).child(
                            "Without this, each request to run commands on a linked host asks you.",
                        ))
                        })
                        .child(
                            div()
                                .text_xs()
                                .text_color(rgb(p.muted))
                                .child(ox_desk_core::store::LINKED_SHELL_SETUP.join(" ")),
                        )
                        .child(
                            button(
                                "permission-linked-shell-grant",
                                if on {
                                    "Ask before commands on linked hosts"
                                } else {
                                    "Allow commands on linked hosts"
                                },
                            )
                            .w_full()
                            .disabled(waiting || store.state() != &Connection::Ready)
                            .on_click(cx.listener(
                                move |app, _, window, cx| {
                                    app.toggle_session_linked_shell_grant(
                                        thread_id.clone(),
                                        !on,
                                        window,
                                        cx,
                                    )
                                },
                            )),
                        ),
                );
        }
        if waiting {
            card = card
                .child(arcade::banner(
                    p,
                    Tone::Accent,
                    "WAITING",
                    "Waiting for the host to apply the permission change.",
                    cx,
                ))
                .child(
                    button("permission-stop-waiting", "Stop waiting")
                        .on_click(cx.listener(|app, _, _, cx| app.cancel_access_wait(cx))),
                );
        }
        if capability.enabled() && !waiting && current.is_none() {
            card = card.child(arcade::banner(
                p,
                Tone::Muted,
                "HOST DEFAULT",
                "The host has not reported a current mode yet.",
                cx,
            ));
        }
        if let Some(problem) = self.access_picker.problem() {
            card = card.child(arcade::banner_dismiss(
                p,
                Tone::Error,
                "PERMISSION ERROR",
                problem.to_owned(),
                "dismiss-permission-error",
                cx.listener(|app, _, _, cx| {
                    app.access_picker.clear_problem();
                    cx.notify();
                }),
                cx,
            ));
        }
        if let Some(feedback) = self.access_picker.feedback() {
            card = card.child(arcade::banner_dismiss(
                p,
                Tone::Success,
                "UPDATED",
                feedback.to_owned(),
                "dismiss-permission-feedback",
                cx.listener(|app, _, _, cx| {
                    app.access_picker.clear_feedback();
                    cx.notify();
                }),
                cx,
            ));
        }
        Some(card.into_any_element())
    }

    fn toggle_access_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(scope) = self.scope.clone() else {
            return;
        };
        let owner = self.owner().map(str::to_owned);
        if self.access_picker.belongs_to(owner.as_deref()) {
            arcade::haptics::trigger(arcade::haptics::Haptic::Light);
            self.access_picker.close();
        } else if let Some(target) = self
            .store()
            .and_then(|store| conversation_target(store, owner.as_deref()))
        {
            window.blur(cx);
            arcade::haptics::trigger(arcade::haptics::Haptic::Light);
            // Only one inline sheet is open at a time. The message draft stays
            // in the store while either sheet covers the composer.
            self.conversation_tools_open = false;
            self.session_actions.close();
            self.file_preview.close();
            self.file_preview_task = None;
            self.access_picker.toggle(scope, owner, target);
        }
        cx.notify();
    }

    fn select_access_target(&mut self, target: Target, cx: &mut Context<Self>) {
        let Some((scope, thread, _, _, _)) = self.access_picker.info() else {
            return;
        };
        if self.scope.as_ref() != Some(&scope) || thread.as_deref() != self.owner() {
            self.access_picker.close();
            cx.notify();
            return;
        }
        if self
            .store()
            .is_some_and(|store| capability(store, target, thread.as_deref()).offered)
        {
            arcade::haptics::trigger(arcade::haptics::Haptic::Light);
            self.access_picker.select_target(target);
        }
        cx.notify();
    }

    fn select_access_mode(&mut self, mode: Access, cx: &mut Context<Self>) {
        if self.access_picker.has_pending() {
            return;
        }
        if let Some((scope, thread, target, _, _)) = self.access_picker.info()
            && self.scope.as_ref() == Some(&scope)
            && thread.as_deref() == self.owner()
            && self.store().is_some_and(|store| {
                capability(store, target, thread.as_deref()).enabled()
                    && choices(store, target, thread.as_deref()).contains(&mode)
            })
        {
            self.access_picker.select(mode);
            arcade::haptics::trigger(if mode.bypasses_permissions() {
                arcade::haptics::Haptic::Warning
            } else {
                arcade::haptics::Haptic::Light
            });
        }
        cx.notify();
    }

    fn apply_access(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.access_picker.has_pending() {
            self.access_picker
                .reject("Waiting for the host to apply the last change.");
            cx.notify();
            return;
        }
        let Some((scope, thread, target, choice, _)) = self.access_picker.info() else {
            return;
        };
        let Some(mode) = choice else {
            return;
        };
        // Re-check the scope, thread and capability the sheet was opened with
        // immediately before the request goes out.
        if self.scope.as_ref() != Some(&scope) || thread.as_deref() != self.owner() {
            self.access_picker.close();
            cx.notify();
            return;
        }
        let prepared = self.store().map(|store| {
            (
                capability(store, target, thread.as_deref()),
                thread
                    .as_deref()
                    .filter(|_| target == Target::Session)
                    .and_then(|id| store.queued_access(id))
                    .or_else(|| current(store, target, thread.as_deref())),
                choices(store, target, thread.as_deref()),
            )
        });
        let Some((capability, current, modes)) = prepared else {
            return;
        };
        if !capability.enabled() {
            self.access_picker.reject(capability.reason(target));
            cx.notify();
            return;
        }
        if !modes.contains(&mode) {
            self.access_picker
                .reject("That mode is not available for this session.");
            cx.notify();
            return;
        }
        if current == Some(mode) {
            self.access_picker.reject("That mode is already set.");
            cx.notify();
            return;
        }
        let (pending, action) = match target {
            Target::Session => {
                let Some(thread) = thread else {
                    return;
                };
                (
                    Pending::Session {
                        thread: thread.clone(),
                        mode,
                    },
                    Action::SetAccess(thread, mode),
                )
            }
            Target::Next => (Pending::Next { mode }, Action::SetNextAccess(mode)),
        };
        self.access_picker.wait_for(pending);
        if self.action(action, window, cx) {
            arcade::haptics::trigger(if mode.bypasses_permissions() {
                arcade::haptics::Haptic::Warning
            } else {
                arcade::haptics::Haptic::Success
            });
        } else {
            self.access_picker.cancel_pending();
        }
        cx.notify();
    }

    fn cancel_access_wait(&mut self, cx: &mut Context<Self>) {
        self.access_picker.stop_waiting();
        cx.notify();
    }

    /// Whether the sheet still shows this conversation's own permissions, so
    /// a session switch applies to the session the operator is looking at.
    fn session_grant_target(&mut self, thread: &str, cx: &mut Context<Self>) -> bool {
        if self.access_picker.has_pending() {
            return false;
        }
        let Some((scope, open_thread, target, _, _)) = self.access_picker.info() else {
            return false;
        };
        if self.scope.as_ref() != Some(&scope)
            || target != Target::Session
            || open_thread.as_deref() != Some(thread)
            || self.owner() != Some(thread)
        {
            self.access_picker.close();
            cx.notify();
            return false;
        }
        true
    }

    fn toggle_session_linked_shell_grant(
        &mut self,
        thread: String,
        allow: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.session_grant_target(&thread, cx) {
            return;
        }
        if self.action(Action::LinkedShellGrant(thread, allow), window, cx) {
            arcade::haptics::trigger(if allow {
                arcade::haptics::Haptic::Warning
            } else {
                arcade::haptics::Haptic::Light
            });
            self.access_picker.feedback = Some(if allow {
                "This session may run commands on linked hosts without asking.".into()
            } else {
                "This session asks before running commands on linked hosts.".into()
            });
        }
        cx.notify();
    }

    fn toggle_session_yolo_grant(
        &mut self,
        thread: String,
        allow: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.session_grant_target(&thread, cx) {
            return;
        }
        if self.action(Action::YoloGrant(thread, allow), window, cx) {
            arcade::haptics::trigger(if allow {
                arcade::haptics::Haptic::Warning
            } else {
                arcade::haptics::Haptic::Light
            });
            self.access_picker.feedback = Some(if allow {
                "Allowed YOLO for workers and handoffs started from this session.".into()
            } else {
                "Revoked YOLO for workers and handoffs started from this session.".into()
            });
        }
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ox_desk_core::{
        host_protocol::{Cursor, ScopeState, Server, SessionView},
        links::LinkEvent,
        store::Profile,
    };
    use serde_json::json;
    use std::time::Instant;

    fn remote(runtime: Runtime) -> Store {
        Store::remote_client(
            Profile {
                project: "/p".into(),
                route: runtime.route(None),
                provider: "test".into(),
            },
            |_, _| Ok("request".into()),
        )
    }

    fn scope(runtime: Runtime) -> Scope {
        Scope {
            project: "/p".into(),
            route: runtime.route(None),
        }
    }

    fn session(id: &str, detail: serde_json::Value) -> SessionView {
        SessionView {
            id: id.into(),
            title: id.into(),
            parent: None,
            status: "idle".into(),
            updated_at: 0,
            capabilities: vec!["access".into()],
            detail,
        }
    }

    fn apply(store: &mut Store, runtime: Runtime, sessions: Vec<SessionView>) {
        apply_with_detail(store, runtime, json!({}), sessions);
    }

    fn apply_with_detail(
        store: &mut Store,
        runtime: Runtime,
        detail: serde_json::Value,
        sessions: Vec<SessionView>,
    ) {
        store.drain(
            vec![LinkEvent::Host(Box::new(Server::Snapshot {
                cursor: Cursor {
                    epoch: "e".into(),
                    seq: 1,
                },
                scopes: vec![ScopeState {
                    scope: scope(runtime),
                    connection: "ready".into(),
                    capabilities: vec!["access".into()],
                    sessions,
                    asks: vec![],
                    transcripts: Default::default(),
                    detail,
                    synced: Default::default(),
                }],
            }))],
            Instant::now(),
        );
    }

    #[test]
    fn host_default_start_mode_never_hides_yolo_or_any_runtime_preset() {
        use ox_desk_core::modes::Level;
        for runtime in Runtime::ALL {
            let mut store = remote(runtime);
            for default_level in [Level::Read, Level::Write, Level::Classifier] {
                store.set_host_start(Some(default_level));
                assert_eq!(
                    choices(&store, Target::Next, None),
                    Access::choices(runtime).to_vec(),
                    "all choices including YOLO must remain available for {runtime:?} under {default_level:?}"
                );
                assert!(
                    choices(&store, Target::Next, None)
                        .iter()
                        .any(|mode| mode.bypasses_permissions()),
                    "YOLO must be selectable for {runtime:?}"
                );
            }
        }
    }

    #[test]
    fn standing_yolo_grant_is_offered_for_yolo_sessions_and_stays_revocable() {
        let mut store = remote(Runtime::Codex);
        apply(
            &mut store,
            Runtime::Codex,
            vec![
                session(
                    "write",
                    json!({"row": {"id": "write"}, "access": "workspace"}),
                ),
                session("yolo", json!({"row": {"id": "yolo"}, "access": "yolo"})),
                session(
                    "granted",
                    json!({"row": {"id": "granted"}, "access": "workspace", "yolo_grant": true}),
                ),
            ],
        );
        assert_eq!(
            yolo_grant_state(&store, Target::Session, Some("write")),
            None
        );
        assert_eq!(
            yolo_grant_state(&store, Target::Session, Some("yolo")),
            Some(false)
        );
        assert_eq!(
            yolo_grant_state(&store, Target::Session, Some("granted")),
            Some(true),
            "a live grant remains visible and revocable even after dropping below YOLO"
        );
        assert_eq!(yolo_grant_state(&store, Target::Next, Some("yolo")), None);
    }

    #[test]
    fn only_the_requested_targets_advertised_mode_confirms_a_wait() {
        let session = Pending::Session {
            thread: "thread".into(),
            mode: Access::Yolo,
        };
        assert!(wait_applied(&session, Some(Access::Yolo), None, None));
        assert!(!wait_applied(&session, Some(Access::Workspace), None, None));
        assert!(
            !wait_applied(&session, None, None, Some(Access::Yolo)),
            "a draft mode cannot confirm a live session"
        );
        assert!(
            wait_applied(&session, None, Some(Access::Yolo), None),
            "a saved session confirms through its advertised resume mode"
        );
        assert!(
            !wait_applied(&session, Some(Access::Plan), Some(Access::Yolo), None),
            "a confirmed live mode wins over a stale resume mode"
        );

        let next = Pending::Next { mode: Access::Auto };
        assert!(wait_applied(&next, None, None, Some(Access::Auto)));
        assert!(
            !wait_applied(&next, Some(Access::Auto), None, None),
            "a live session mode cannot confirm the next draft"
        );
        assert!(!wait_applied(&next, None, None, Some(Access::Plan)));
    }

    #[test]
    fn a_busy_conversation_opens_its_own_permissions() {
        let runtime = Runtime::Codex;
        let mut store = remote(runtime);
        let mut busy = session(
            "busy",
            json!({"row": {"id": "busy"}, "access": "read_only"}),
        );
        busy.status = "needs_input".into();
        busy.capabilities = vec!["stop".into()];
        apply_with_detail(
            &mut store,
            runtime,
            json!({"next_access": "yolo"}),
            vec![busy],
        );

        let target = conversation_target(&store, Some("busy")).unwrap();
        assert!(target == Target::Session);
        assert_eq!(
            current(&store, target, Some("busy")),
            Some(Access::ReadOnly)
        );
        assert!(!capability(&store, target, Some("busy")).offered);
        assert_eq!(current(&store, Target::Next, None), Some(Access::Yolo));
        assert!(conversation_target(&store, None) == Some(Target::Next));
    }

    #[test]
    fn a_saved_claude_session_shows_the_mode_it_will_resume_in() {
        let mut store = remote(Runtime::Claude);
        apply(
            &mut store,
            Runtime::Claude,
            vec![session(
                "saved",
                json!({"row": {"id": "saved"}, "access": null, "resume_access": "plan"}),
            )],
        );
        assert_eq!(
            current(&store, Target::Session, Some("saved")),
            Some(Access::Plan)
        );

        let mut picker = AccessPicker {
            open: Some(Open {
                scope: scope(Runtime::Claude),
                thread: Some("saved".into()),
                target: Target::Session,
                choice: Some(Access::Plan),
                problem: None,
            }),
            pending: Some(Pending::Session {
                thread: "saved".into(),
                mode: Access::Plan,
            }),
            ..AccessPicker::default()
        };
        picker.reconcile(&store, Some(&scope(Runtime::Claude)), Some("saved"));
        assert!(picker.pending.is_none(), "the planned mode confirms it");
        assert!(
            picker
                .feedback
                .as_deref()
                .is_some_and(|text| text.contains("resume in Plan"))
        );
    }

    #[test]
    fn an_open_antigravity_session_uses_only_the_host_session_choices() {
        let mut store = remote(Runtime::Antigravity);
        apply(
            &mut store,
            Runtime::Antigravity,
            vec![session(
                "agent",
                json!({
                    "row": {"id": "agent"},
                    "access_choices": ["default", "plan"]
                }),
            )],
        );
        assert_eq!(
            choices(&store, Target::Session, Some("agent")),
            vec![Access::Default, Access::Plan],
            "the runtime list would also offer YOLO"
        );
    }

    #[test]
    fn an_old_host_without_session_choices_offers_none() {
        let mut store = remote(Runtime::Antigravity);
        apply(
            &mut store,
            Runtime::Antigravity,
            vec![session("agent", json!({"row": {"id": "agent"}}))],
        );
        assert!(choices(&store, Target::Session, Some("agent")).is_empty());
    }

    #[test]
    fn operator_can_raise_a_worker_to_any_negotiated_session_mode() {
        let mut store = remote(Runtime::Antigravity);
        let origin = json!({
            "relation": "worker",
            "parent": {"project": "/p", "scope": null, "session": null, "runtime": null},
            "launch": "test",
            "by_operator": false,
            "runtime": "antigravity",
            "route": {"runtime": "antigravity", "billing": "subscription"},
            "mode": "session",
            "job_id": 1,
            "requested": "write",
            "ceiling": "write"
        });
        apply(
            &mut store,
            Runtime::Antigravity,
            vec![session(
                "agent",
                json!({
                    "row": {"id": "agent"},
                    "origin": origin,
                    "access_choices": ["default", "accept_edits", "yolo"]
                }),
            )],
        );
        assert_eq!(
            choices(&store, Target::Session, Some("agent")),
            vec![Access::Default, Access::AcceptEdits, Access::Yolo]
        );
    }

    #[test]
    fn a_new_antigravity_conversation_keeps_the_runtime_choices() {
        let store = remote(Runtime::Antigravity);
        assert_eq!(
            choices(&store, Target::Next, None),
            Access::choices(Runtime::Antigravity).to_vec()
        );
    }

    #[test]
    fn a_host_default_sets_the_next_mode_without_hiding_yolo_choices() {
        use ox_desk_core::modes::Level;
        let mut store = remote(Runtime::Codex);
        store.set_host_start(Some(Level::Write));
        assert_eq!(
            current(&store, Target::Next, None),
            Some(Access::Workspace),
            "the host default applies when no mode was chosen"
        );
        assert_eq!(
            choices(&store, Target::Next, None),
            Access::choices(Runtime::Codex).to_vec(),
            "YOLO remains selectable even when the host default is Write"
        );
    }

    #[test]
    fn a_live_host_policy_moves_the_next_default_while_keeping_all_choices_selectable() {
        use ox_desk_core::modes::Level;
        let mut store = remote(Runtime::Codex);
        // The signed Hello said AlwaysRead before the first scope state.
        store.set_host_start(Some(Level::Read));
        let state = |default_level: serde_json::Value, next: serde_json::Value| {
            json!({
                "starting_ceiling": serde_json::Value::Null,
                "starting_default": default_level,
                "next_access": next
            })
        };

        apply_with_detail(
            &mut store,
            Runtime::Codex,
            state(json!("read"), json!("read_only")),
            vec![],
        );
        assert_eq!(current(&store, Target::Next, None), Some(Access::ReadOnly));
        assert_eq!(
            choices(&store, Target::Next, None),
            Access::choices(Runtime::Codex).to_vec()
        );

        // The host moves to AlwaysWrite while an explicit YOLO draft stays chosen.
        apply_with_detail(
            &mut store,
            Runtime::Codex,
            state(json!("write"), json!("yolo")),
            vec![],
        );
        assert_eq!(
            current(&store, Target::Next, None),
            Some(Access::Yolo),
            "the host's explicit next mode wins over the default"
        );
        assert_eq!(
            choices(&store, Target::Next, None),
            Access::choices(Runtime::Codex).to_vec()
        );

        apply_with_detail(
            &mut store,
            Runtime::Codex,
            state(json!("write"), json!("workspace")),
            vec![],
        );
        assert_eq!(current(&store, Target::Next, None), Some(Access::Workspace));

        // Follow interface is an explicit null: clear the default and use the
        // mode the operator selected.
        apply_with_detail(
            &mut store,
            Runtime::Codex,
            state(serde_json::Value::Null, json!("auto_review")),
            vec![],
        );
        assert_eq!(store.starting_default(), None);
        assert_eq!(store.starting_ceiling(), None);
        assert_eq!(
            current(&store, Target::Next, None),
            Some(Access::AutoReview)
        );
        assert_eq!(
            choices(&store, Target::Next, None),
            Access::choices(Runtime::Codex).to_vec()
        );
    }

    #[test]
    fn an_old_host_detail_keeps_the_signed_hello_default_without_hiding_choices() {
        use ox_desk_core::modes::Level;
        let mut store = remote(Runtime::Codex);
        store.set_host_start(Some(Level::Read));
        apply_with_detail(
            &mut store,
            Runtime::Codex,
            json!({"next_access": "yolo"}),
            vec![],
        );
        assert_eq!(store.starting_default(), Some(Level::Read));
        assert_eq!(store.starting_ceiling(), None);
        assert_eq!(
            current(&store, Target::Next, None),
            Some(Access::Yolo),
            "the host's published next mode stays authoritative"
        );
        assert_eq!(
            choices(&store, Target::Next, None),
            Access::choices(Runtime::Codex).to_vec()
        );
    }

    #[test]
    fn stopping_a_wait_keeps_the_host_mode_and_says_so() {
        let mut picker = AccessPicker {
            pending: Some(Pending::Next { mode: Access::Yolo }),
            ..AccessPicker::default()
        };
        picker.stop_waiting();
        assert!(picker.pending.is_none());
        assert!(picker.feedback.is_some());
    }
}
