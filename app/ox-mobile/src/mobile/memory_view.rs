use super::{Mobile, Screen, button, keyboard, scroll};
use crate::{
    arcade::{self, Palette, Tone},
    keyboard_on_tap, project_memory,
};
use gpui::{
    AppContext as _, Context, Entity, EntityId, Focusable as _, IntoElement, ParentElement as _,
    Styled as _, Subscription, Task, Window, div, px, rgb,
};
use gpui_component::{
    Disableable as _,
    button::ButtonVariants as _,
    input::{InputEvent, Textarea, TextareaState},
};
use ox_desk_core::host_protocol::Scope;
use ox_host_web::client::{self, PairedClient};
use project_memory::{EditDraft, EditStatus, EditTarget};
use std::{collections::HashSet, io};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Pending {
    Read,
    Add,
    Edit,
    Pin,
    Forget,
}

struct Draft {
    text: Entity<TextareaState>,
    _subscription: Subscription,
    edit: Option<EditDraft>,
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
    pending: Option<Pending>,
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
) -> io::Result<project_memory::Entries> {
    let request = serde_json::to_value(request).map_err(io::Error::other)?;
    let reply = client.settings(request).await?;
    serde_json::from_value(reply).map_err(io::Error::other)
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
        if let Some(scope) = &self.scope {
            self.request_project_memory(
                project_memory::Request::Read {
                    project: scope.project.clone(),
                },
                window,
                cx,
            );
        }
    }

    fn memory_view_current(&self, generation: u64) -> bool {
        let state = &self.project_memory;
        self.screen == Screen::ProjectMemory
            && state.generation == generation
            && state.scope.is_some()
            && self.scope == state.scope
            && self
                .client
                .as_ref()
                .is_some_and(|client| state.pairing.as_deref() == Some(client.local_pairing_id()))
    }

    fn open_memory_draft(
        &mut self,
        target: Option<EditTarget>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let state = &mut self.project_memory;
        let Some(entries) = state
            .entries
            .as_deref()
            .filter(|_| state.pending.is_none() && state.draft.is_none())
        else {
            return;
        };
        if target.as_ref().is_some_and(|target| {
            EditTarget::find(entries, &target.revision.id).as_ref() != Some(target)
        }) {
            return;
        }
        let initial = target
            .as_ref()
            .map(|target| target.text.clone())
            .unwrap_or_default();
        let text = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(2, 4)
                .placeholder("Project note")
                .default_value(initial)
        });
        let subscription = cx.subscribe_in(&text, window, |_, _, event, _, cx| {
            keyboard(event);
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
        });
        state.draft = Some(Draft {
            text,
            _subscription: subscription,
            edit: target.map(|base| EditDraft {
                base,
                review_required: false,
            }),
        });
        state.error = None;
        state.saved = false;
        cx.notify();
    }

    fn save_memory_note(
        &mut self,
        expected: Option<&EditTarget>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let state = &mut self.project_memory;
        let (Some(draft), Some(entries), Some(scope)) =
            (&state.draft, state.entries.as_deref(), &state.scope)
        else {
            return;
        };
        if draft.edit.as_ref().map(|edit| &edit.base) != expected
            || draft
                .edit
                .as_ref()
                .is_some_and(|edit| !edit.can_save(entries))
        {
            return;
        }
        let text = match ox_desk_core::memory::normalize_text(&draft.text.read(cx).value()) {
            Ok(text) => text,
            Err(error) => {
                state.error = Some(error.to_string());
                cx.notify();
                return;
            }
        };
        let project = scope.project.clone();
        let request = match expected {
            Some(target) if text == target.text => return,
            Some(target) => project_memory::Request::Edit {
                project,
                id: target.revision.id.clone(),
                expected_seq: target.revision.seq,
                text,
            },
            None => project_memory::Request::Add { project, text },
        };
        self.request_project_memory(request, window, cx);
    }

    fn request_project_memory(
        &mut self,
        request: project_memory::Request,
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
        let (pending, project) = match &request {
            project_memory::Request::Read { project } => (Pending::Read, project),
            project_memory::Request::Add { project, .. } => (Pending::Add, project),
            project_memory::Request::Edit { project, .. } => (Pending::Edit, project),
            project_memory::Request::Pin { project, .. } => (Pending::Pin, project),
            project_memory::Request::Forget { project, .. } => (Pending::Forget, project),
        };
        if *project != scope.project {
            return;
        }
        self.project_memory.generation = self.project_memory.generation.wrapping_add(1);
        self.project_memory.pending = Some(pending);
        self.project_memory.error = None;
        self.project_memory.saved = false;
        let pairing = client.local_pairing_id().to_owned();
        let generation = self.project_memory.generation;
        if pending != Pending::Read {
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
                let state = &mut app.project_memory;
                if pending == Pending::Edit
                    && !matches!(&result, Ok(reply) if reply.status == Some(EditStatus::Saved))
                    && let Some(edit) = state.draft.as_mut().and_then(|draft| draft.edit.as_mut())
                {
                    edit.review_required = true;
                }
                match result {
                    Ok(reply) => {
                        state.entries = Some(reply.entries);
                        match (pending, reply.status) {
                            (Pending::Read, None) => {}
                            (Pending::Add, None)
                            | (Pending::Edit, Some(EditStatus::Saved))
                            | (Pending::Pin, Some(EditStatus::Saved))
                            | (Pending::Forget, Some(EditStatus::Deleted)) => {
                                state.draft = None;
                                state.saved = true;
                            }
                            (Pending::Edit, Some(EditStatus::Stale | EditStatus::Unavailable)) => {}
                            (Pending::Edit, None) => {
                                state.entries = None;
                                state.error = Some("The host did not confirm this edit. Refresh to check the note.".into());
                            }
                            _ => state.error = Some("The host did not confirm this memory request.".into()),
                        }
                    }
                    Err(error) => {
                        if pending != Pending::Add {
                            state.entries = None;
                        }
                        state.error = Some(error.to_string());
                    }
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    pub(super) fn project_memory_screen(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = Palette::get(cx);
        let project = self.project_memory.scope.as_ref().map(|scope| {
            scope.project.file_name().map_or_else(
                || scope.project.display().to_string(),
                |name| name.to_string_lossy().into_owned(),
            )
        });
        let state = &self.project_memory;
        let generation = state.generation;
        let busy = state.pending.is_some();
        let saving = matches!(state.pending, Some(Pending::Add | Pending::Edit));
        let mut view = scroll("project-memory").child(
            arcade::card(palette)
                .child(arcade::eyebrow(palette, Tone::Accent, "PROJECT MEMORY", cx))
                .child(div().text_sm().text_color(rgb(palette.fg)).child(format!(
                    "Saved memory available to {}.",
                    project.as_deref().unwrap_or("this project")
                )))
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(palette.muted))
                        .child("Local-only entries can be viewed on the host."),
                )
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap_2()
                        .child(
                            button(
                                "refresh-project-memory",
                                if state.pending == Some(Pending::Read) {
                                    "Refreshing…"
                                } else {
                                    "Refresh"
                                },
                            )
                            .disabled(
                                busy || state
                                    .draft
                                    .as_ref()
                                    .is_some_and(|draft| draft.edit.is_none()),
                            )
                            .on_click(cx.listener(
                                move |app, _, window, cx| {
                                    if app.memory_view_current(generation)
                                        && app
                                            .project_memory
                                            .draft
                                            .as_ref()
                                            .is_none_or(|draft| draft.edit.is_some())
                                    {
                                        arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                                        app.refresh_project_memory(window, cx);
                                    }
                                },
                            )),
                        )
                        .children((state.draft.is_none() && state.entries.is_some()).then(|| {
                            arcade::primary_keycap(button("add-memory-note", "Add note"), palette)
                                .disabled(busy)
                                .on_click(cx.listener(move |app, _, window, cx| {
                                    if app.memory_view_current(generation) {
                                        arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                                        app.open_memory_draft(None, window, cx);
                                    }
                                }))
                        })),
                ),
        );
        if let Some(draft) = &state.draft {
            let focus = draft.text.read(cx).focus_handle(cx);
            let draft_id = draft.text.entity_id();
            let expected = draft.edit.as_ref().map(|edit| edit.base.clone());
            let text = draft.text.read(cx).value();
            let can_save = !busy
                && !text.trim().is_empty()
                && draft.edit.as_ref().is_none_or(|edit| {
                    state
                        .entries
                        .as_deref()
                        .is_some_and(|entries| edit.can_save(entries))
                        && !ox_desk_core::memory::normalize_text(&text)
                            .is_ok_and(|normalized| normalized == edit.base.text)
                });
            let mut draft_card = arcade::card(palette)
                .border_color(rgb(palette.accent))
                .child(arcade::eyebrow(
                    palette,
                    Tone::Accent,
                    if draft.edit.is_some() {
                        "EDIT NOTE"
                    } else {
                        "NEW NOTE"
                    },
                    cx,
                ))
                .child(div().text_sm().text_color(rgb(palette.muted)).child(
                    if draft.edit.is_some() {
                        "Edit this project note."
                    } else {
                        "Save a note for future conversations in this project."
                    },
                ))
                .child(keyboard_on_tap(
                    Textarea::new(&draft.text).disabled(busy),
                    focus,
                ));
            if let Some(edit) = &draft.edit {
                match state.entries.as_deref() {
                    Some(entries) if !edit.can_save(entries) => {
                        if let Some(latest) = edit.latest(entries) {
                            draft_card = draft_card
                                .child(arcade::banner(
                                    palette,
                                    Tone::Warning,
                                    "HOST VERSION CHANGED",
                                    "Review the current host version before saving your draft.",
                                    cx,
                                ))
                                .child(arcade::mono_well(palette, cx).child(latest.text.clone()))
                                .child(
                                    button("review-latest-memory-note", "Keep my edits")
                                        .disabled(busy)
                                        .on_click(cx.listener(move |app, _, _, cx| {
                                            if !app.memory_view_current(generation)
                                                || !app.project_memory.editing(draft_id)
                                            {
                                                return;
                                            }
                                            let state = &mut app.project_memory;
                                            if let Some((entries, edit)) =
                                                state.entries.as_deref().zip(
                                                    state
                                                        .draft
                                                        .as_mut()
                                                        .and_then(|draft| draft.edit.as_mut()),
                                                )
                                            {
                                                arcade::haptics::trigger(
                                                    arcade::haptics::Haptic::Light,
                                                );
                                                edit.review(entries, latest.clone());
                                                state.error = None;
                                                cx.notify();
                                            }
                                        })),
                                );
                        } else {
                            draft_card = draft_card.child(arcade::banner(
                                palette,
                                Tone::Warning,
                                "NOTE REMOVED",
                                "This note is no longer available to edit here. Your draft is kept.",
                                cx,
                            ));
                        }
                    }
                    None => {
                        draft_card = draft_card.child(arcade::banner(
                            palette,
                            Tone::Muted,
                            "REFRESH NEEDED",
                            "Refresh to check the current note. Your draft is kept.",
                            cx,
                        ));
                    }
                    _ => {}
                }
            }
            draft_card = draft_card.child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(
                        arcade::primary_keycap(
                            button(
                                "save-memory-note",
                                if saving { "Saving…" } else { "Save note" },
                            ),
                            palette,
                        )
                        .flex_1()
                        .disabled(!can_save)
                        .on_click(cx.listener(
                            move |app, _, window, cx| {
                                if app.memory_view_current(generation)
                                    && app.project_memory.editing(draft_id)
                                {
                                    arcade::haptics::trigger(arcade::haptics::Haptic::Success);
                                    app.save_memory_note(expected.as_ref(), window, cx);
                                }
                            },
                        )),
                    )
                    .child(
                        button("cancel-memory-note", "Cancel")
                            .disabled(busy)
                            .on_click(cx.listener(move |app, _, window, cx| {
                                if app.memory_view_current(generation)
                                    && app.project_memory.editing(draft_id)
                                {
                                    arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                                    window.blur(cx);
                                    app.project_memory.draft = None;
                                    app.project_memory.error = None;
                                    cx.notify();
                                }
                            })),
                    ),
            );
            view = view.child(draft_card);
        }
        if self.project_memory.saved {
            view = view.child(arcade::banner_dismiss(
                palette,
                Tone::Success,
                "SAVED",
                "Note saved on the host.",
                "dismiss-memory-saved",
                cx.listener(|app, _, _, cx| {
                    app.project_memory.saved = false;
                    cx.notify();
                }),
                cx,
            ));
        }
        if let Some(error) = &self.project_memory.error {
            view = view.child(arcade::banner_dismiss(
                palette,
                Tone::Error,
                "MEMORY ERROR",
                error.clone(),
                "dismiss-memory-error",
                cx.listener(|app, _, _, cx| {
                    app.project_memory.error = None;
                    cx.notify();
                }),
                cx,
            ));
        }
        match &self.project_memory.entries {
            Some(entries) if entries.is_empty() => {
                view = view.child(arcade::banner(
                    palette,
                    Tone::Muted,
                    "EMPTY",
                    "No saved memories here yet.",
                    cx,
                ));
            }
            Some(entries) => {
                let mut ids = HashSet::new();
                let duplicates: HashSet<_> = entries
                    .iter()
                    .filter_map(|entry| entry.edit.as_ref().map(|revision| revision.id.as_str()))
                    .filter(|id| !ids.insert(*id))
                    .collect();
                view = view
                    .child(arcade::section_rule(
                        palette,
                        format!("SAVED NOTES · {}", entries.len()),
                        cx,
                    ))
                    .children(entries.iter().enumerate().map(|(index, entry)| {
                        let mut row = arcade::card(palette)
                            .gap(px(6.))
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(rgb(palette.fg))
                                    .child(entry.text.clone()),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(rgb(palette.muted))
                                    .child(entry.detail()),
                            );
                        if let Some(target) = entry
                            .edit_target()
                            .filter(|target| !duplicates.contains(target.revision.id.as_str()))
                        {
                            let pin_id = target.revision.id.clone();
                            let next_pin = !entry.pinned;
                            let forget_id = target.revision.id.clone();
                            let project = state.scope.as_ref().map(|s| s.project.clone());
                            let project_for_pin = project.clone();
                            row = row.child(
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .justify_end()
                                    .gap_2()
                                    .child(
                                        button(("edit-memory-note", index), "Edit")
                                            .accessibility_label("Edit memory note")
                                            .disabled(busy || state.draft.is_some())
                                            .on_click(cx.listener(move |app, _, window, cx| {
                                                if app.memory_view_current(generation) {
                                                    arcade::haptics::trigger(
                                                        arcade::haptics::Haptic::Light,
                                                    );
                                                    app.open_memory_draft(
                                                        Some(target.clone()),
                                                        window,
                                                        cx,
                                                    );
                                                }
                                            })),
                                    )
                                    .child(
                                        button(
                                            ("pin-memory-note", index),
                                            if entry.pinned { "Unpin" } else { "Pin" },
                                        )
                                        .disabled(busy || state.draft.is_some())
                                        .on_click(
                                            cx.listener(move |app, _, window, cx| {
                                                if app.memory_view_current(generation)
                                                    && let Some(project) = project_for_pin.clone()
                                                {
                                                    arcade::haptics::trigger(
                                                        arcade::haptics::Haptic::Light,
                                                    );
                                                    app.request_project_memory(
                                                        project_memory::Request::Pin {
                                                            project,
                                                            id: pin_id.clone(),
                                                            pin: next_pin,
                                                        },
                                                        window,
                                                        cx,
                                                    );
                                                }
                                            }),
                                        ),
                                    )
                                    .child(
                                        button(("forget-memory-note", index), "Forget")
                                            .danger()
                                            .disabled(busy || state.draft.is_some())
                                            .on_click(cx.listener(move |app, _, window, cx| {
                                                if app.memory_view_current(generation)
                                                    && let Some(project) = project.clone()
                                                {
                                                    arcade::haptics::trigger(
                                                        arcade::haptics::Haptic::Warning,
                                                    );
                                                    app.request_project_memory(
                                                        project_memory::Request::Forget {
                                                            project,
                                                            id: forget_id.clone(),
                                                        },
                                                        window,
                                                        cx,
                                                    );
                                                }
                                            })),
                                    ),
                            );
                        }
                        row
                    }));
            }
            None if busy => {
                view = view.child(arcade::banner(
                    palette,
                    Tone::Accent,
                    "LOADING",
                    "Reading project memory…",
                    cx,
                ));
            }
            None => {}
        }
        view
    }
}
