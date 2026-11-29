use super::{Mobile, Screen, button, column, scroll};
use crate::project_memory;
use gpui::{
    AppContext as _, Context, IntoElement, ParentElement as _, Styled as _, Task, Window, div,
};
use gpui_component::{ActiveTheme as _, Disableable as _};
use ox_desk_core::host_protocol::Scope;
use ox_host_web::client::{self, PairedClient};
use std::io;

/// Read-only project memory for the conversation that opened it.
///
/// The entries belong to one paired host and one `Scope`. `generation` is
/// bumped when the screen is left or a request replaces an earlier one, and a
/// reply is dropped unless the host, project and screen still match, so an
/// answer for an earlier conversation is never shown.
#[derive(Default)]
pub(super) struct ProjectMemoryState {
    entries: Option<Vec<project_memory::Entry>>,
    error: Option<String>,
    busy: bool,
    scope: Option<Scope>,
    generation: u64,
    request: Option<Task<()>>,
}

impl ProjectMemoryState {
    fn cancel(&mut self) {
        self.request = None;
        self.busy = false;
        self.generation = self.generation.wrapping_add(1);
    }

    pub(super) fn reset(&mut self) {
        self.cancel();
        self.entries = None;
        self.error = None;
        self.scope = None;
    }
}

/// Read the host's projection for one project over the signed settings action.
async fn read_project_memory(
    client: PairedClient,
    request: project_memory::Request,
) -> io::Result<Vec<project_memory::Entry>> {
    let request = serde_json::to_value(request).map_err(io::Error::other)?;
    let reply = client.settings(request).await?;
    let reply: project_memory::Entries = serde_json::from_value(reply).map_err(io::Error::other)?;
    Ok(reply.entries)
}

impl Mobile {
    /// Open the read-only memory screen for the conversation's own project.
    pub(super) fn open_project_memory(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(scope) = self.scope.clone() else {
            return;
        };
        self.navigate(Screen::ProjectMemory, window, cx);
        self.project_memory.reset();
        self.project_memory.scope = Some(scope);
        self.refresh_project_memory(window, cx);
    }

    /// Read the project associated with the current conversation.
    fn refresh_project_memory(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone().filter(|_| !self.project_memory.busy) else {
            return;
        };
        // The screen only ever reads the project of the active conversation.
        let Some(scope) = self
            .project_memory
            .scope
            .clone()
            .filter(|scope| self.scope.as_ref() == Some(scope))
        else {
            return;
        };
        self.project_memory.generation = self.project_memory.generation.wrapping_add(1);
        self.project_memory.busy = true;
        self.project_memory.error = None;
        let origin = self.origin.clone();
        let generation = self.project_memory.generation;
        let request = project_memory::Request::ReadProjectMemory {
            project: scope.project.clone(),
        };
        let task = cx.background_spawn(async move {
            client::runtime()?.block_on(read_project_memory(client, request))
        });
        self.project_memory.request = Some(cx.spawn_in(window, async move |view, cx| {
            let result = task.await;
            let _ = view.update_in(cx, |app, _, cx| {
                // The host, the active project or the screen changed while the
                // request was out: this answer describes something else.
                if app.screen != Screen::ProjectMemory
                    || app.origin != origin
                    || app.project_memory.generation != generation
                    || app.scope.as_ref() != Some(&scope)
                    || app.project_memory.scope.as_ref() != Some(&scope)
                {
                    return;
                }
                app.project_memory.busy = false;
                match result {
                    Ok(entries) => {
                        app.project_memory.entries = Some(entries);
                        app.project_memory.error = None;
                    }
                    Err(error) => {
                        app.project_memory.entries = None;
                        app.project_memory.error = Some(error.to_string());
                    }
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    pub(super) fn project_memory_screen(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let project = self.project_memory.scope.as_ref().map(|scope| {
            scope.project.file_name().map_or_else(
                || scope.project.display().to_string(),
                |name| name.to_string_lossy().into_owned(),
            )
        });
        let busy = self.project_memory.busy;
        let mut view = scroll("project-memory")
            .child(div().text_sm().child(format!(
                "Saved memory available to {}.",
                project.as_deref().unwrap_or("this project")
            )))
            .child(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child("Local-only entries can be viewed on the host."),
            )
            .child(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(
                        "This screen is read-only. Add, edit, pin or forget memories on the host.",
                    ),
            )
            .child(
                button(
                    "refresh-project-memory",
                    if busy { "Refreshing…" } else { "Refresh" },
                )
                .disabled(busy)
                .on_click(cx.listener(|app, _, window, cx| {
                    app.refresh_project_memory(window, cx);
                })),
            );
        if let Some(error) = &self.project_memory.error {
            view = view
                .child(
                    div()
                        .text_sm()
                        .text_color(cx.theme().danger)
                        .child(error.clone()),
                )
                .child(
                    button("retry-project-memory", "Try again")
                        .disabled(busy)
                        .on_click(cx.listener(|app, _, window, cx| {
                            app.refresh_project_memory(window, cx);
                        })),
                );
        }
        match &self.project_memory.entries {
            Some(entries) if entries.is_empty() => {
                view = view.child(div().text_sm().child("No saved memories here yet."));
            }
            Some(entries) => {
                view = view.children(entries.iter().map(|entry| {
                    column()
                        .p_2()
                        .rounded_md()
                        .bg(cx.theme().secondary)
                        .child(div().text_sm().child(entry.text.clone()))
                        .child(
                            div()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child(entry.detail()),
                        )
                }));
            }
            None if busy => {
                view = view.child(
                    div()
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                        .child("Reading project memory…"),
                );
            }
            None => {}
        }
        view
    }
}
