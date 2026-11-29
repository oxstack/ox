//! The host's live processes for the phone, read only.
//!
//! The screen reads the same `Client::ListProcesses` / `Server::Processes`
//! listing the desktop sidebar and the web running page draw, over the paired
//! phone's authenticated link. It sends no action: ending a process stays a
//! host-side decision on the desktop or the web.
use crate::{
    mobile::{Mobile, button, column, scroll},
    remote,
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
    pub(crate) processes: Option<Vec<ProcessView>>,
    pub(crate) busy: bool,
    /// Why the initial load failed. The screen offers a retry for it.
    pub(crate) load_error: Option<String>,
    /// Bumped when the paired host or this screen changes, so a reply that
    /// belongs to the previous one is dropped instead of shown.
    generation: u64,
    request: Option<Task<()>>,
}

impl Running {
    /// Stop waiting for a reply. The next load starts from the host again.
    pub(crate) fn cancel(&mut self) {
        self.request = None;
        self.busy = false;
        self.generation = self.generation.wrapping_add(1);
    }

    /// Forget everything shown for the previous host.
    pub(crate) fn reset(&mut self) {
        self.cancel();
        self.processes = None;
        self.load_error = None;
    }
}

/// Ask this host for its process list. A request already in flight owns the
/// screen until its reply lands, so a second tap cannot race it.
pub(crate) fn refresh(app: &mut Mobile, window: &mut Window, cx: &mut Context<Mobile>) {
    let Some(client) = app.client.clone().filter(|_| !app.running.busy) else {
        return;
    };
    app.running.busy = true;
    app.running.load_error = None;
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
                    app.running.processes = Some(processes);
                    app.running.load_error = None;
                }
                Err(error) if app.running.processes.is_none() => {
                    app.running.load_error = Some(error.to_string());
                }
                Err(error) => app.failure(error, cx),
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
    let load_error = app.running.load_error.clone();
    let failed = load_error.is_some();
    let processes = app.running.processes.clone();
    scroll("running-processes")
        .child(
            button(
                "refresh-running",
                if busy { "Refreshing…" } else { "Refresh" },
            )
            .disabled(busy)
            .on_click(cx.listener(|app, _, window, cx| refresh(app, window, cx))),
        )
        .when_some(load_error, |view, error| {
            view.child(div().text_sm().text_color(cx.theme().danger).child(error))
                .child(
                    button("retry-running", "Try again")
                        .primary()
                        .disabled(busy)
                        .on_click(cx.listener(|app, _, window, cx| refresh(app, window, cx))),
                )
        })
        .when(processes.is_none() && !busy && !failed, |view| {
            view.child(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child("No process list yet. Refresh to ask the host."),
            )
        })
        .when(processes.as_ref().is_some_and(Vec::is_empty), |view| {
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
                .map(|process| card(&process, cx)),
        )
}

/// One card per host process: its project, whether it is busy, and the runtime
/// and model it serves. Nothing here changes the host.
fn card(process: &ProcessView, cx: &Context<Mobile>) -> gpui::Div {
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
    column()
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
                        .child(project),
                )
                .child(div().text_sm().text_color(status_color).child(status)),
        )
        .child(
            div()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(facts.join(" · ")),
        )
}
