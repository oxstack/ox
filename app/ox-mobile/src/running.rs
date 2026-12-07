//! The host's live processes for the phone, and ending one idle session.
//!
//! The screen reads the same `Client::ListProcesses` / `Server::Processes`
//! listing the desktop sidebar and the web running page draw, over the paired
//! phone's authenticated link. Ending one idle session reuses the web phone's
//! typed, signed `Action::EndSession` on a link of its own; the host refuses a
//! busy thread, and this screen never sends `ForceEndSession`.
//!
//! The screen draws only what the host sent: the list read after an end, or a
//! fresh list when that read failed. It never removes a card because the phone
//! asked.
use crate::{
    arcade::{self, Palette, Tone},
    mobile::{
        Mobile, button, column,
        scroll_rows::{ScrollRows, mobile_list},
    },
    remote,
    session_end::{self, Target},
};
use gpui::{
    App, AppContext as _, Context, Entity, IntoElement, ParentElement as _, Styled as _, Task,
    Window, div, prelude::FluentBuilder as _, rgb,
};
use gpui_component::{ActiveTheme as _, Disableable as _, button::ButtonVariants as _};
use ox_desk_core::host_protocol::{ProcessView, Scope};

type ProcessKey = (Scope, String, i64, Option<String>);

/// What a bulk end produced, so the guard on the reply can decide from it.
enum BulkOutcome {
    /// The fresh snapshot showed none of the frozen sessions still idle, so
    /// nothing was sent. It carries that authoritative list.
    NoIdle(Vec<ProcessView>),
    /// The sessions sent, and the host's answer for each plus its list.
    Attempt(Vec<Target>, session_end::BulkAttempt),
    /// The fresh snapshot itself failed, so nothing was dispatched.
    Snapshot(std::io::Error),
}

#[derive(Default)]
pub(crate) struct Running {
    /// The host's last reply. `None` until one request has succeeded.
    processes: Option<Vec<ProcessView>>,
    list: ScrollRows<ProcessKey>,
    idle_count: usize,
    has_idle: bool,
    busy: bool,
    /// What the host's own list says about the last end attempt.
    note: Option<String>,
    ending: bool,
    /// Only a bulk end sets this, so its control says "Ending" for itself and
    /// not for a single card's end.
    bulk_ending: bool,
    /// Process awaiting a second tap before sending `Action::ForceEndSession`.
    confirm_force: Option<ProcessKey>,
    /// Bumped when the paired host or this screen changes, so a reply that
    /// belongs to the previous one is dropped instead of shown.
    generation: u64,
    host_generation: u64,
    refresh_after_end: bool,
    request: Option<Task<()>>,
    end_request: Option<Task<()>>,
}

impl Running {
    /// The host's last process count, or `None` before its first listing.
    pub(crate) fn process_count(&self) -> Option<usize> {
        self.processes.as_ref().map(Vec::len)
    }

    fn set_processes(&mut self, processes: Vec<ProcessView>) {
        self.idle_count = session_end::idle_targets(&processes).len();
        self.has_idle = processes.iter().any(|row| Target::idle(row).is_some());
        self.list.replace(
            processes
                .iter()
                .map(|process| {
                    (
                        process.scope.clone(),
                        process.kind.clone(),
                        process.started_at,
                        process.threads.first().cloned(),
                    )
                })
                .collect(),
        );
        self.processes = Some(processes);
    }

    /// Stop waiting for a reply. The next load starts from the host again.
    pub(crate) fn cancel(&mut self) {
        self.request = None;
        self.busy = false;
        self.refresh_after_end = false;
        self.generation = self.generation.wrapping_add(1);
    }

    /// Forget everything shown for the previous host.
    pub(crate) fn reset(&mut self) {
        self.cancel();
        self.host_generation = self.host_generation.wrapping_add(1);
        self.end_request = None;
        self.ending = false;
        self.bulk_ending = false;
        self.confirm_force = None;
        self.processes = None;
        self.list.replace(Vec::new());
        self.list.scroll_to_start();
        self.idle_count = 0;
        self.has_idle = false;
        self.note = None;
    }
}

/// Ask this host for its process list. A request already in flight owns the
/// screen until its reply lands, so a second tap cannot race it.
pub(crate) fn refresh(app: &mut Mobile, window: &mut Window, cx: &mut Context<Mobile>) {
    if app.running.ending {
        app.running.refresh_after_end = true;
        return;
    }
    let Some(client) = app.client.clone().filter(|_| !app.running.busy) else {
        return;
    };
    app.running.busy = true;
    app.clear_error();
    let origin = app.origin.clone();
    let generation = app.running.generation;
    let task = cx.background_spawn(async move { remote::processes(client) });
    app.running.request = Some(cx.spawn_in(window, async move |view, cx| {
        let result = task.await;
        let _ = view.update_in(cx, |app, _, cx| {
            // The host was re-paired, or the screen was left, while this
            // request was out. Its answer describes something else now.
            if app.origin != origin || app.running.generation != generation {
                return;
            }
            app.running.busy = false;
            match result {
                Ok(processes) => {
                    app.running.note = None;
                    app.running.set_processes(processes);
                }
                Err(error) => app.failure(error, cx),
            }
            cx.notify();
        });
    }));
    cx.notify();
}

/// Keep one request in flight until the host answers, including across a
/// departure from and return to Running processes.
fn end(app: &mut Mobile, window: &mut Window, cx: &mut Context<Mobile>, target: Target) {
    let Some(client) = app
        .client
        .clone()
        .filter(|_| !app.running.busy && !app.running.ending)
    else {
        return;
    };
    if !app
        .running
        .processes
        .as_deref()
        .is_some_and(|processes| target.still_idle(processes))
    {
        return;
    }
    app.running.ending = true;
    app.running.confirm_force = None;
    app.running.note = None;
    app.clear_error();
    let host_generation = app.running.host_generation;
    let generation = app.running.generation;
    let sent = target.clone();
    let task = cx.background_spawn(async move { remote::end_session(client, sent) });
    app.running.end_request = Some(cx.spawn_in(window, async move |view, cx| {
        let attempt = task.await;
        let _ = view.update_in(cx, |app, window, cx| {
            if app.running.host_generation != host_generation {
                return;
            }
            app.running.ending = false;
            if app.running.generation != generation {
                if std::mem::take(&mut app.running.refresh_after_end) {
                    refresh(app, window, cx);
                }
                return;
            }
            let note = session_end::end_note(&target, &attempt);
            match attempt.processes {
                Some(processes) => app.running.set_processes(processes),
                None => refresh(app, window, cx),
            }
            if let Some(note) = note {
                if note.refused() {
                    app.failure(std::io::Error::other(note.text()), cx);
                } else {
                    app.running.note = Some(note.text());
                }
            }
            cx.notify();
        });
    }));
    cx.notify();
}

/// End all threads of a process (multi-thread Codex or force-ending a busy
/// session), using `ForceEndSession` when `force` is true.
fn end_process(
    app: &mut Mobile,
    window: &mut Window,
    cx: &mut Context<Mobile>,
    targets: Vec<Target>,
    force: bool,
) {
    let Some(client) = app
        .client
        .clone()
        .filter(|_| !app.running.busy && !app.running.ending && !targets.is_empty())
    else {
        return;
    };
    let shown = targets.len();
    app.running.ending = true;
    app.running.confirm_force = None;
    app.running.note = None;
    app.clear_error();
    let origin = app.origin.clone();
    let host_generation = app.running.host_generation;
    let generation = app.running.generation;
    let sent = targets.clone();
    let task = cx.background_spawn(async move { remote::end_targets(client, sent, force) });
    app.running.end_request = Some(cx.spawn_in(window, async move |view, cx| {
        let attempt = task.await;
        let _ = view.update_in(cx, |app, window, cx| {
            if app.origin != origin || app.running.host_generation != host_generation {
                return;
            }
            app.running.ending = false;
            if app.running.generation != generation {
                if std::mem::take(&mut app.running.refresh_after_end) {
                    refresh(app, window, cx);
                }
                return;
            }
            let note = session_end::bulk_note(shown, &targets, &attempt);
            match attempt.processes {
                Some(processes) => app.running.set_processes(processes),
                None => refresh(app, window, cx),
            }
            if note.failed {
                app.failure(std::io::Error::other(note.text), cx);
            } else {
                app.running.note = Some(note.text);
            }
            cx.notify();
        });
    }));
    cx.notify();
}

/// End every idle session the displayed list offered.
///
/// One tap is the whole intent: the control says how many sessions it covers
/// and the history note says what is kept, so there is no second confirmation.
/// The targets are frozen from the list the person saw, then checked against a
/// fresh host snapshot before anything is sent: a session that started work,
/// became the warm draft, grew into a group or vanished is left alone, and one
/// that appeared after the label is not added. Each end is still the signed
/// `Action::EndSession`, so the host checks the exact thread again, and nothing
/// is forced.
fn end_idle(app: &mut Mobile, window: &mut Window, cx: &mut Context<Mobile>) {
    let Some(client) = app
        .client
        .clone()
        .filter(|_| !app.running.busy && !app.running.ending)
    else {
        return;
    };
    let frozen = app
        .running
        .processes
        .as_deref()
        .map(session_end::idle_targets)
        .unwrap_or_default();
    if frozen.is_empty() {
        return;
    }
    let shown = frozen.len();
    app.running.ending = true;
    app.running.bulk_ending = true;
    app.running.note = None;
    app.clear_error();
    let origin = app.origin.clone();
    let host_generation = app.running.host_generation;
    let generation = app.running.generation;
    let task = cx.background_spawn(async move {
        let fresh = remote::processes(client.clone());
        match fresh {
            Ok(processes) => {
                let sent = session_end::still_idle_targets(&frozen, &processes);
                if sent.is_empty() {
                    BulkOutcome::NoIdle(processes)
                } else {
                    let attempt = remote::end_idle(client, sent.clone());
                    BulkOutcome::Attempt(sent, attempt)
                }
            }
            Err(error) => BulkOutcome::Snapshot(error),
        }
    });
    app.running.end_request = Some(cx.spawn_in(window, async move |view, cx| {
        let outcome = task.await;
        let _ = view.update_in(cx, |app, window, cx| {
            // The reply belongs to the host and screen that asked. A host
            // change drops it; a departure from and return to Running
            // processes keeps the ends in flight and asks again on return.
            if app.origin != origin || app.running.host_generation != host_generation {
                return;
            }
            app.running.ending = false;
            app.running.bulk_ending = false;
            if app.running.generation != generation {
                if std::mem::take(&mut app.running.refresh_after_end) {
                    refresh(app, window, cx);
                }
                return;
            }
            match outcome {
                BulkOutcome::NoIdle(processes) => {
                    app.running.set_processes(processes);
                    app.running.note = Some(
                        "None of the idle sessions shown are still idle on the host. The list is updated."
                            .into(),
                    );
                }
                BulkOutcome::Attempt(sent, attempt) => {
                    let note = session_end::bulk_note(shown, &sent, &attempt);
                    match attempt.processes {
                        Some(processes) => app.running.set_processes(processes),
                        // No list came back: ask the host again rather than
                        // removing a card on our own.
                        None => refresh(app, window, cx),
                    }
                    if note.failed {
                        app.failure(std::io::Error::other(note.text), cx);
                    } else {
                        app.running.note = Some(note.text);
                    }
                }
                BulkOutcome::Snapshot(error) => {
                    // Nothing was sent. Show the host's current list as well as
                    // the reason the snapshot could not be read.
                    refresh(app, window, cx);
                    app.failure(error, cx);
                }
            }
            cx.notify();
        });
    }));
    cx.notify();
}

fn kind_label(kind: &str) -> &str {
    match kind {
        "antigravity" => "Antigravity",
        "claude" => "Claude",
        "codex" => "Codex",
        "worker" => "Worker",
        other => other,
    }
}

pub(crate) fn screen(app: &Mobile, cx: &Context<Mobile>) -> impl IntoElement {
    let view = cx.weak_entity();
    mobile_list(app.running.list.list.clone(), move |index, window, cx| {
        let Some(entity) = view.upgrade() else {
            return div().into_any_element();
        };
        let app = entity.read(cx);
        if index == 0 {
            return header(app, &entity, window, cx).into_any_element();
        }
        app.running
            .processes
            .as_ref()
            .and_then(|rows| rows.get(index - 1))
            .map_or_else(
                || div().into_any_element(),
                |process| {
                    column()
                        .pb_2()
                        .child(card(app, process, index, &entity, window, cx))
                        .into_any_element()
                },
            )
    })
}

fn header(app: &Mobile, entity: &Entity<Mobile>, window: &Window, cx: &App) -> gpui::Div {
    let palette = Palette::get(cx);
    let busy = app.running.busy;
    let ending = app.running.ending;
    let bulk_ending = app.running.bulk_ending;
    let processes = app.running.processes.as_ref();
    let idle_count = app.running.idle_count;
    let note = app.running.note.clone();
    column()
        .pb_2()
        .child(
            button(
                "refresh-running",
                if busy { "Refreshing…" } else { "Refresh" },
            )
            .w_full()
            .disabled(busy || ending)
            .on_click(window.listener_for(entity, |app, _, window, cx| {
                arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                refresh(app, window, cx);
            })),
        )
        .when(idle_count > 0 || bulk_ending, |view| {
            let label = if bulk_ending {
                format!(
                    "Ending {idle_count} idle session{}…",
                    if idle_count == 1 { "" } else { "s" }
                )
            } else {
                format!(
                    "End {idle_count} idle session{}",
                    if idle_count == 1 { "" } else { "s" }
                )
            };
            view.child(
                button("end-idle-sessions", label)
                    .w_full()
                    .danger()
                    .disabled(busy || ending)
                    .on_click(window.listener_for(entity, |app, _, window, cx| {
                        arcade::haptics::trigger(arcade::haptics::Haptic::Warning);
                        end_idle(app, window, cx);
                    })),
            )
        })
        .when_some(note, |view, note| {
            view.child(arcade::banner(palette, Tone::Accent, "STATUS", note, cx))
        })
        .when(app.running.has_idle, |view| {
            view.child(
                div().text_xs().text_color(rgb(palette.muted)).child(
                    "Ending a session also ends its idle workers. Transcript history is kept.",
                ),
            )
        })
        .when(processes.is_none() && busy, |view| {
            view.child(arcade::banner(
                palette,
                Tone::Accent,
                "LOADING",
                "Reading running processes from the host…",
                cx,
            ))
        })
        .when(processes.is_some_and(Vec::is_empty), |view| {
            view.child(arcade::banner(
                palette,
                Tone::Muted,
                "ALL CLEAR",
                "No processes are running on this host.",
                cx,
            ))
        })
}

/// One card per host process: its project, whether it is busy, and the runtime
/// and model it serves. Only a card that is one idle session offers an end.
fn card(
    app: &Mobile,
    process: &ProcessView,
    index: usize,
    entity: &Entity<Mobile>,
    window: &Window,
    cx: &App,
) -> gpui::Div {
    let palette = Palette::get(cx);
    let (status, tone) = if process.running {
        ("RUNNING", Tone::Success)
    } else if process.draft {
        ("READY", Tone::Accent)
    } else {
        ("IDLE", Tone::Muted)
    };
    let project = process
        .project
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| process.project.display().to_string());
    let mut facts = vec![kind_label(&process.kind).to_owned()];
    let detail = process
        .model
        .as_deref()
        .filter(|model| !model.is_empty())
        .unwrap_or(&process.route);
    if !detail.is_empty() {
        facts.push(detail.to_owned());
    }
    if process.threads.len() > 1 {
        facts.push(format!("{} sessions", process.threads.len()));
    }
    let card = arcade::card(palette)
        .child(
            div()
                .flex()
                .flex_wrap()
                .justify_between()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .truncate()
                        .text_color(rgb(palette.fg))
                        .child(project.clone()),
                )
                .child(arcade::status_pill(palette, tone, status, cx)),
        )
        .child(
            div()
                .min_w_0()
                .font_family(cx.theme().mono_font_family.clone())
                .text_xs()
                .truncate()
                .text_color(rgb(palette.muted))
                .child(facts.join(" · ")),
        );
    let host_generation = app.running.host_generation;
    if let Some(target) = Target::idle(process) {
        return card.child(
            button(("end-session", index), "End")
                .danger()
                .disabled(app.running.ending || app.running.busy)
                .on_click(window.listener_for(entity, move |app, _, window, cx| {
                    arcade::haptics::trigger(arcade::haptics::Haptic::Warning);
                    if app.running.host_generation == host_generation {
                        end(app, window, cx, target.clone());
                    }
                })),
        );
    }
    let idle_multi = Target::idle_threads(process);
    if !idle_multi.is_empty() {
        let count = idle_multi.len();
        return card.child(
            button(
                ("end-multi-session", index),
                format!("End {count} sessions"),
            )
            .danger()
            .disabled(app.running.ending || app.running.busy)
            .on_click(window.listener_for(entity, move |app, _, window, cx| {
                arcade::haptics::trigger(arcade::haptics::Haptic::Warning);
                if app.running.host_generation == host_generation {
                    end_process(app, window, cx, idle_multi.clone(), false);
                }
            })),
        );
    }
    let active_targets = Target::all_for_process(process);
    if !active_targets.is_empty() && process.running {
        let key: ProcessKey = (
            process.scope.clone(),
            process.kind.clone(),
            process.started_at,
            process.threads.first().cloned(),
        );
        let confirming = app.running.confirm_force.as_ref() == Some(&key);
        let count = active_targets.len();
        let label = if confirming {
            if count > 1 {
                format!("Confirm force end ({count} sessions)")
            } else {
                "Confirm force end".to_owned()
            }
        } else if count > 1 {
            format!("Force end {count} sessions")
        } else {
            "Force end".to_owned()
        };
        let mut actions = div().flex().flex_wrap().gap_2().child(
            button(("force-end-session", index), label)
                .danger()
                .disabled(app.running.ending || app.running.busy)
                .on_click(window.listener_for(entity, move |app, _, window, cx| {
                    arcade::haptics::trigger(arcade::haptics::Haptic::Warning);
                    if app.running.host_generation != host_generation {
                        return;
                    }
                    if app.running.confirm_force.as_ref() == Some(&key) {
                        end_process(app, window, cx, active_targets.clone(), true);
                    } else {
                        app.running.confirm_force = Some(key.clone());
                        cx.notify();
                    }
                })),
        );
        if confirming {
            actions = actions.child(
                button(("cancel-force-end", index), "Cancel")
                    .disabled(app.running.ending || app.running.busy)
                    .on_click(window.listener_for(entity, |app, _, _, cx| {
                        app.running.confirm_force = None;
                        cx.notify();
                    })),
            );
        }
        return card
            .when(confirming, |card| {
                card.child(div().text_xs().text_color(rgb(palette.error)).child(
                    "Stops the active turn and terminates the process. Transcript history is kept.",
                ))
            })
            .child(actions);
    }
    card
}
