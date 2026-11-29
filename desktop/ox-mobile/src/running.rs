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
    mobile::{Mobile, button, column, scroll},
    remote,
    session_end::{self, Pending, Target},
};
use gpui::{
    AppContext as _, Context, IntoElement, ParentElement as _, Styled as _, Task, Window, div,
    prelude::FluentBuilder as _,
};
use gpui_component::{ActiveTheme as _, Disableable as _, button::ButtonVariants as _};
use ox_desk_core::host_protocol::ProcessView;

#[derive(Default)]
pub(crate) struct Running {
    /// The host's last reply. `None` until one request has succeeded.
    processes: Option<Vec<ProcessView>>,
    busy: bool,
    /// What the host's own list says about the last end attempt.
    note: Option<String>,
    /// The confirmation in front of the one end, and the end in flight.
    pending: Pending,
    /// Bumped when the paired host or this screen changes, so a reply that
    /// belongs to the previous one is dropped instead of shown.
    generation: u64,
    host_generation: u64,
    refresh_after_end: bool,
    request: Option<Task<()>>,
    end_request: Option<Task<()>>,
}

impl Running {
    /// Stop waiting for a reply. The next load starts from the host again.
    pub(crate) fn cancel(&mut self) {
        self.request = None;
        self.busy = false;
        self.refresh_after_end = false;
        self.pending.cancel();
        self.generation = self.generation.wrapping_add(1);
    }

    /// Forget everything shown for the previous host.
    pub(crate) fn reset(&mut self) {
        self.cancel();
        self.host_generation = self.host_generation.wrapping_add(1);
        self.end_request = None;
        self.pending.reset();
        self.processes = None;
        self.note = None;
    }

    /// Open the confirmation for one idle card. Nothing is sent until the
    /// person approves it, and a second card cannot open while one ends.
    pub(crate) fn confirm(&mut self, target: Target) -> bool {
        if self.busy {
            return false;
        }
        self.pending.confirm(target)
    }
}

/// Ask this host for its process list. A request already in flight owns the
/// screen until its reply lands, so a second tap cannot race it.
pub(crate) fn refresh(app: &mut Mobile, window: &mut Window, cx: &mut Context<Mobile>) {
    if app.running.pending.ending() {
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
                    app.running.pending.retain(&processes);
                    app.running.note = None;
                    app.running.processes = Some(processes);
                }
                Err(error) => app.failure(error, cx),
            }
            cx.notify();
        });
    }));
    cx.notify();
}

/// Close the open confirmation without ending anything.
fn dismiss(app: &mut Mobile, cx: &mut Context<Mobile>) {
    app.running.pending.cancel();
    cx.notify();
}

/// Send the one confirmed end. A second tap cannot start another: the
/// confirmation is taken exactly once and the in-flight slot stays taken until
/// the host answers.
fn end(app: &mut Mobile, window: &mut Window, cx: &mut Context<Mobile>, confirmed: &Target) {
    let Some(client) = app
        .client
        .clone()
        .filter(|_| !app.running.busy && !app.running.pending.ending())
    else {
        return;
    };
    let Some(target) = app.running.pending.begin(confirmed) else {
        return;
    };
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
            app.running.pending.finish();
            if app.running.generation != generation {
                if std::mem::take(&mut app.running.refresh_after_end) {
                    refresh(app, window, cx);
                }
                return;
            }
            let note = session_end::end_note(&target, &attempt);
            match attempt.processes {
                Some(processes) => app.running.processes = Some(processes),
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

fn kind_label(kind: &str) -> &str {
    match kind {
        "antigravity" => "Antigravity",
        "claude" => "Claude",
        "codex" => "Codex",
        "worker" => "Worker",
        other => other,
    }
}

pub(crate) fn screen(app: &Mobile, cx: &mut Context<Mobile>) -> impl IntoElement {
    let busy = app.running.busy;
    let ending = app.running.pending.ending();
    let processes = app.running.processes.as_ref();
    let note = app.running.note.clone();
    scroll("running-processes")
        .child(
            button(
                "refresh-running",
                if busy { "Refreshing…" } else { "Refresh" },
            )
            .disabled(busy || ending)
            .on_click(cx.listener(|app, _, window, cx| refresh(app, window, cx))),
        )
        .when_some(note, |view, note| {
            view.child(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(note),
            )
        })
        .when(processes.is_some_and(Vec::is_empty), |view| {
            view.child(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child("No processes are running on this host."),
            )
        })
        .children(
            processes
                .into_iter()
                .flatten()
                .enumerate()
                .map(|(index, process)| card(app, process, index, cx)),
        )
}

/// One card per host process: its project, whether it is busy, and the runtime
/// and model it serves. Only a card that is one idle session offers an end,
/// and it sends nothing until the in-page confirmation is approved.
fn card(app: &Mobile, process: &ProcessView, index: usize, cx: &mut Context<Mobile>) -> gpui::Div {
    let (status, status_color) = if process.running {
        ("Running", cx.theme().success)
    } else if process.draft {
        ("Ready", cx.theme().foreground)
    } else {
        ("Idle", cx.theme().muted_foreground)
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
    let card = column()
        .p_2()
        .rounded_md()
        .bg(cx.theme().secondary)
        .gap_1()
        .child(
            div()
                .flex()
                .justify_between()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .truncate()
                        .child(project.clone()),
                )
                .child(div().text_sm().text_color(status_color).child(status)),
        )
        .child(
            div()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(facts.join(" · ")),
        );
    let Some(target) = Target::idle(process) else {
        return card;
    };
    let ending = app.running.pending.ending();
    if app.running.pending.confirming() == Some(&target) {
        let approved = target.clone();
        let cancel = button(("cancel-end", index), "Cancel");
        let go = button(("confirm-end", index), "End session")
            .danger()
            .disabled(ending);
        return card.child(
            column()
                .gap_2()
                .child(
                    div().text_sm().child(format!(
                        "End the idle session in {project}? This also ends its idle workers. Transcript history is kept."
                    )),
                )
                .child(
                    div()
                        .flex()
                        .gap_2()
                        .child(cancel.on_click(cx.listener(|app, _, _, cx| dismiss(app, cx))))
                        .child(go.on_click(cx.listener(move |app, _, window, cx| {
                            // The button is drawn for this card; `begin` refuses
                            // it when another card or action got there first.
                            end(app, window, cx, &approved);
                        }))),
                ),
        );
    }
    let next = target.clone();
    card.child(
        button(("end-session", index), "End")
            .disabled(ending || app.running.busy)
            .on_click(cx.listener(move |app, _, _, cx| {
                if app.running.confirm(next.clone()) {
                    app.running.note = None;
                    app.clear_error();
                    cx.notify();
                }
            })),
    )
}
