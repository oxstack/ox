use super::{Mobile, Screen, button, column, keyboard, scroll};
use crate::{keyboard_on_tap, project_memory};
use gpui::{
    AppContext as _, Context, Entity, EntityId, Focusable as _, IntoElement, ParentElement as _,
    Styled as _, Subscription, Task, Window, div,
};
use gpui_component::{
    ActiveTheme as _, Disableable as _,
    button::ButtonVariants as _,
    input::{InputEvent, Textarea, TextareaState},
};
use ox_desk_core::host_protocol::Scope;
use ox_host_web::client::{self, PairedClient};
use std::io;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Request {
    Read,
    Save,
}

struct Draft {
    text: Entity<TextareaState>,
    _subscription: Subscription,
}

/// Project memory for the conversation that opened it.
///
/// The entries belong to one paired host and one `Scope`. `generation` is
/// bumped when the screen is left or a request replaces an earlier one, and a
/// reply is dropped unless the host, project and screen still match, so an
/// answer for an earlier conversation is never shown.
#[derive(Default)]
pub(super) struct ProjectMemoryState {
    entries: Option<Vec<project_memory::Entry>>,
    error: Option<String>,
    pending: Option<Request>,
    saved: bool,
    draft: Option<Draft>,
    pairing: Option<String>,
    scope: Option<Scope>,
    generation: u64,
    request: Option<Task<()>>,
}

impl ProjectMemoryState {
    fn editing(&self, id: EntityId) -> bool {
        self.pending.is_none()
            && self
                .draft
                .as_ref()
                .is_some_and(|draft| draft.text.entity_id() == id)
    }

    fn cancel(&mut self) {
        self.request = None;
        self.pending = None;
        self.generation = self.generation.wrapping_add(1);
    }

    pub(super) fn reset(&mut self) {
        self.cancel();
        self.entries = None;
        self.error = None;
        self.saved = false;
        self.draft = None;
        self.pairing = None;
        self.scope = None;
    }
}

/// Send a signed setting and return the host's projection for the project.
async fn project_memory(
    client: PairedClient,
    request: project_memory::Request,
) -> io::Result<Vec<project_memory::Entry>> {
    let request = serde_json::to_value(request).map_err(io::Error::other)?;
    let reply = client.settings(request).await?;
    let reply: project_memory::Entries = serde_json::from_value(reply).map_err(io::Error::other)?;
    Ok(reply.entries)
}

impl Mobile {
    /// Open memory for the conversation's own project.
    pub(super) fn open_project_memory(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((client, scope)) = self.client.as_ref().zip(self.scope.clone()) else {
            return;
        };
        let pairing = client.local_pairing_id().to_owned();
        self.navigate(Screen::ProjectMemory, window, cx);
        self.project_memory.reset();
        self.project_memory.scope = Some(scope);
        self.project_memory.pairing = Some(pairing);
        self.refresh_project_memory(window, cx);
    }

    fn refresh_project_memory(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.request_project_memory(None, window, cx);
    }

    fn add_memory_note(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.screen != Screen::ProjectMemory
            || self.project_memory.pending.is_some()
            || self.project_memory.draft.is_some()
            || self.project_memory.entries.is_none()
        {
            return;
        }
        let text = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(2, 4)
                .placeholder("Project note")
        });
        let subscription = cx.subscribe_in(&text, window, |_, _, event, _, cx| {
            keyboard(event);
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
        });
        self.project_memory.draft = Some(Draft {
            text,
            _subscription: subscription,
        });
        self.project_memory.error = None;
        self.project_memory.saved = false;
        cx.notify();
    }

    fn save_memory_note(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(draft) = &self.project_memory.draft else {
            return;
        };
        let text = draft.text.read(cx).value();
        match ox_desk_core::memory::normalize_text(&text) {
            Ok(text) => self.request_project_memory(Some(text), window, cx),
            Err(error) => {
                self.project_memory.error = Some(error.to_string());
                cx.notify();
            }
        }
    }

    fn request_project_memory(
        &mut self,
        note: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.screen != Screen::ProjectMemory || self.project_memory.pending.is_some() {
            return;
        }
        let Some(client) = self.client.clone().filter(|client| {
            self.project_memory.pairing.as_deref() == Some(client.local_pairing_id())
        }) else {
            return;
        };
        let Some(scope) = self
            .project_memory
            .scope
            .clone()
            .filter(|scope| self.scope.as_ref() == Some(scope))
        else {
            return;
        };
        let project = scope.project.clone();
        let (pending, request) = match note {
            Some(text) => (
                Request::Save,
                project_memory::Request::AddProjectMemory { project, text },
            ),
            None => (
                Request::Read,
                project_memory::Request::ReadProjectMemory { project },
            ),
        };
        self.project_memory.generation = self.project_memory.generation.wrapping_add(1);
        self.project_memory.pending = Some(pending);
        self.project_memory.error = None;
        self.project_memory.saved = false;
        let pairing = client.local_pairing_id().to_owned();
        let generation = self.project_memory.generation;
        if pending == Request::Save {
            window.blur(cx);
        }
        let task = cx.background_spawn(async move {
            client::runtime()?.block_on(project_memory(client, request))
        });
        self.project_memory.request = Some(cx.spawn_in(window, async move |view, cx| {
            let result = task.await;
            let _ = view.update_in(cx, |app, _, cx| {
                // The host, the active project or the screen changed while the
                // request was out: this answer describes something else.
                if app.screen != Screen::ProjectMemory
                    || app
                        .client
                        .as_ref()
                        .is_none_or(|client| client.local_pairing_id() != pairing)
                    || app.project_memory.generation != generation
                    || app.scope.as_ref() != Some(&scope)
                    || app.project_memory.scope.as_ref() != Some(&scope)
                {
                    return;
                }
                app.project_memory.pending = None;
                match result {
                    Ok(entries) => {
                        app.project_memory.entries = Some(entries);
                        app.project_memory.error = None;
                        if pending == Request::Save {
                            app.project_memory.draft = None;
                            app.project_memory.saved = true;
                        }
                    }
                    Err(error) => {
                        if pending == Request::Read {
                            app.project_memory.entries = None;
                        }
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
        let busy = self.project_memory.pending.is_some();
        let saving = self.project_memory.pending == Some(Request::Save);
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
                button(
                    "refresh-project-memory",
                    if self.project_memory.pending == Some(Request::Read) {
                        "Refreshing…"
                    } else {
                        "Refresh"
                    },
                )
                .disabled(busy || self.project_memory.draft.is_some())
                .on_click(cx.listener(|app, _, window, cx| {
                    app.refresh_project_memory(window, cx);
                })),
            );
        if let Some(draft) = &self.project_memory.draft {
            let can_save = !busy && !draft.text.read(cx).value().trim().is_empty();
            let focus = draft.text.read(cx).focus_handle(cx);
            let draft_id = draft.text.entity_id();
            view = view
                .child(
                    div()
                        .text_sm()
                        .child("Save a note for future conversations in this project."),
                )
                .child(keyboard_on_tap(
                    Textarea::new(&draft.text).disabled(busy),
                    focus,
                ))
                .child(
                    button(
                        "save-memory-note",
                        if saving { "Saving…" } else { "Save note" },
                    )
                    .primary()
                    .disabled(!can_save)
                    .on_click(cx.listener(move |app, _, window, cx| {
                        if app.project_memory.editing(draft_id) {
                            app.save_memory_note(window, cx);
                        }
                    })),
                )
                .child(
                    button("cancel-memory-note", "Cancel")
                        .disabled(busy)
                        .on_click(cx.listener(move |app, _, window, cx| {
                            if app.project_memory.editing(draft_id) {
                                window.blur(cx);
                                app.project_memory.draft = None;
                                app.project_memory.error = None;
                                cx.notify();
                            }
                        })),
                );
        } else if self.project_memory.entries.is_some() {
            view = view.child(
                button("add-memory-note", "Add note")
                    .disabled(busy)
                    .on_click(cx.listener(|app, _, window, cx| app.add_memory_note(window, cx))),
            );
        }
        if self.project_memory.saved {
            view = view.child(div().text_sm().child("Note saved on the host."));
        }
        if let Some(error) = &self.project_memory.error {
            view = view.child(
                div()
                    .text_sm()
                    .text_color(cx.theme().danger)
                    .child(error.clone()),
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
