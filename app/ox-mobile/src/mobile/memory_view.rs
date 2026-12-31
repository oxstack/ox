use super::{Mobile, Screen, button, conversation_rows, keyboard, scroll};
use crate::{
    arcade::{self, Palette, Tone},
    keyboard_on_tap,
    project_memory::{
        self, EditDraft, EditStatus, EditTarget, KindChoice, ScopeChoice, SensitivityChoice,
    },
};
use gpui::{
    AppContext as _, Context, Entity, EntityId, Focusable as _, IntoElement, ParentElement as _,
    Styled as _, Subscription, Task, Window, div, prelude::FluentBuilder as _, px, rgb,
};
use gpui_component::{
    Disableable as _, Selectable as _,
    button::ButtonVariants as _,
    input::{Input, InputEvent, InputState, Textarea, TextareaState},
};
use ox_desk_core::host_protocol::Scope;
use ox_host_web::client::{self, PairedClient};
use std::{collections::HashSet, io, path::PathBuf};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Pending {
    Read,
    Add,
    Edit,
    Pin,
    Reverify,
    Keep,
    Forget,
}

struct Draft {
    text: Entity<TextareaState>,
    _subscription: Subscription,
    tags: Entity<InputState>,
    _tags_subscription: Subscription,
    capability: Entity<InputState>,
    _capability_subscription: Subscription,
    scope: ScopeChoice,
    kind: KindChoice,
    sensitivity: SensitivityChoice,
    pin: bool,
    edit: Option<EditDraft>,
}

/// OX Memory screen state, scoped either to the conversation's project or all scopes on the host.
///
/// `generation` is bumped when the screen is left or a request replaces an earlier one, and a
/// reply is dropped unless the host, scope, and screen still match.
#[derive(Default)]
pub(super) struct ProjectMemoryState {
    entries: Option<Vec<project_memory::Entry>>,
    error: Option<String>,
    pending: Option<Pending>,
    saved: bool,
    draft: Option<Draft>,
    filter: Option<(Entity<InputState>, Subscription)>,
    pairing: Option<String>,
    /// The project whose notes are shown and can be added to.
    project: Option<PathBuf>,
    /// The conversation the screen was opened from, which it must still match.
    scope: Option<Scope>,
    all_scopes: bool,
    back: Option<Screen>,
    generation: u64,
    request: Option<Task<()>>,
}

impl ProjectMemoryState {
    pub(super) fn back_screen(&self) -> Screen {
        self.back.unwrap_or(Screen::Conversation)
    }

    fn active_project(&self) -> Option<PathBuf> {
        if self.all_scopes {
            None
        } else {
            self.project.clone()
        }
    }

    /// Whether a note is being written. One already on its way to the host is
    /// no longer a form that Back could close.
    pub(super) fn has_form(&self) -> bool {
        self.pending.is_none() && self.draft.is_some()
    }

    pub(super) fn close_form(&mut self) {
        if self.has_form() {
            self.draft = None;
            self.error = None;
        }
    }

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
        self.filter = None;
        self.pairing = None;
        self.project = None;
        self.scope = None;
        self.all_scopes = false;
        self.back = None;
    }
}

/// Send a signed setting and return the host's memory projection.
async fn project_memory(
    client: PairedClient,
    request: project_memory::Request,
) -> io::Result<project_memory::Entries> {
    let request = serde_json::to_value(request).map_err(io::Error::other)?;
    let reply = client.settings(request).await?;
    serde_json::from_value(reply).map_err(io::Error::other)
}

impl Mobile {
    fn init_memory_filter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("Filter memories"));
        let subscription = cx.subscribe_in(&input, window, |_, _, event, window, cx| {
            keyboard(event, window, cx);
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
        });
        self.project_memory.filter = Some((input, subscription));
    }

    /// Open memory for the conversation's own project.
    pub(super) fn open_project_memory(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((client, scope)) = self.client.as_ref().zip(self.scope.clone()) else {
            return;
        };
        let pairing = client.local_pairing_id().to_owned();
        self.navigate(Screen::ProjectMemory, window, cx);
        self.project_memory.reset();
        self.project_memory.project = Some(scope.project.clone());
        self.project_memory.scope = Some(scope);
        self.project_memory.all_scopes = false;
        self.project_memory.back = Some(Screen::Conversation);
        self.project_memory.pairing = Some(pairing);
        self.init_memory_filter(window, cx);
        self.refresh_project_memory(window, cx);
    }

    /// Open memory for a project from its own screen, without a conversation.
    pub(super) fn open_folder_memory(
        &mut self,
        folder: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(client) = self.client.as_ref() else {
            return;
        };
        let pairing = client.local_pairing_id().to_owned();
        self.navigate(Screen::ProjectMemory, window, cx);
        self.project_memory.reset();
        self.project_memory.project = Some(folder);
        self.project_memory.back = Some(Screen::Project);
        self.project_memory.pairing = Some(pairing);
        self.init_memory_filter(window, cx);
        self.refresh_project_memory(window, cx);
    }

    /// Open all-scopes OX Memory from Settings (no conversation required).
    pub(super) fn open_host_memory(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(client) = self.client.as_ref() else {
            return;
        };
        let pairing = client.local_pairing_id().to_owned();
        self.navigate(Screen::ProjectMemory, window, cx);
        self.project_memory.reset();
        self.project_memory.scope = None;
        self.project_memory.all_scopes = true;
        self.project_memory.back = Some(Screen::Settings);
        self.project_memory.pairing = Some(pairing);
        self.init_memory_filter(window, cx);
        self.refresh_project_memory(window, cx);
    }

    fn refresh_project_memory(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let project = self.project_memory.active_project();
        self.request_project_memory(project_memory::Request::Read { project }, window, cx);
    }

    fn set_memory_all_scopes(
        &mut self,
        all_scopes: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.project_memory.project.is_none()
            || self.project_memory.all_scopes == all_scopes
            || self.project_memory.pending.is_some()
            || self.project_memory.draft.is_some()
        {
            return;
        }
        self.project_memory.all_scopes = all_scopes;
        self.refresh_project_memory(window, cx);
    }

    fn memory_view_current(&self, generation: u64) -> bool {
        let state = &self.project_memory;
        self.screen == Screen::ProjectMemory
            && state.generation == generation
            && state
                .scope
                .as_ref()
                .is_none_or(|scope| self.scope.as_ref() == Some(scope))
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
                .placeholder("Memory note")
                .default_value(initial)
        });
        let subscription = cx.subscribe_in(&text, window, |_, _, event, window, cx| {
            keyboard(event, window, cx);
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
        });
        let tags = cx
            .new(|cx| InputState::new(window, cx).placeholder("Tags, comma-separated (optional)"));
        let tags_subscription = cx.subscribe_in(&tags, window, |_, _, event, window, cx| {
            keyboard(event, window, cx);
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
        });
        let capability = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Host capability, e.g. docker, ios-simulator, gpu (optional)")
        });
        let capability_subscription =
            cx.subscribe_in(&capability, window, |_, _, event, window, cx| {
                keyboard(event, window, cx);
                if matches!(event, InputEvent::Change) {
                    cx.notify();
                }
            });
        let default_scope = if state.project.is_some() && !state.all_scopes {
            ScopeChoice::Project
        } else {
            ScopeChoice::Global
        };
        state.draft = Some(Draft {
            text,
            _subscription: subscription,
            tags,
            _tags_subscription: tags_subscription,
            capability,
            _capability_subscription: capability_subscription,
            scope: default_scope,
            kind: KindChoice::Preference,
            sensitivity: SensitivityChoice::Private,
            pin: false,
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
        let (Some(draft), Some(entries)) = (&state.draft, state.entries.as_deref()) else {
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
        let request = match expected {
            Some(target) if text == target.text => return,
            Some(target) => project_memory::Request::Edit {
                project: state.active_project(),
                id: target.revision.id.clone(),
                expected_seq: target.revision.seq,
                text,
            },
            None => {
                let tags = project_memory::parse_tags(&draft.tags.read(cx).value());
                let raw_capability = draft.capability.read(cx).value();
                let applies_to_capability =
                    match project_memory::validate_capability(&raw_capability) {
                        Ok(cap) => cap,
                        Err(error) => {
                            state.error = Some(error.to_owned());
                            cx.notify();
                            return;
                        }
                    };
                let project = match draft.scope {
                    ScopeChoice::Project => state.project.clone(),
                    ScopeChoice::Global | ScopeChoice::Host => state.active_project(),
                };
                project_memory::Request::Add {
                    project,
                    text,
                    scope: Some(draft.scope.as_str().to_owned()),
                    kind: Some(draft.kind.as_str().to_owned()),
                    sensitivity: Some(draft.sensitivity.as_str().to_owned()),
                    pin: draft.pin,
                    tags,
                    applies_to_capability,
                }
            }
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
        let scope = self.project_memory.scope.clone();
        if scope
            .as_ref()
            .is_some_and(|expected| self.scope.as_ref() != Some(expected))
        {
            return;
        }
        let (pending, request_project) = match &request {
            project_memory::Request::Read { project } => (Pending::Read, project.as_ref()),
            project_memory::Request::Add { project, .. } => (Pending::Add, project.as_ref()),
            project_memory::Request::Edit { project, .. } => (Pending::Edit, project.as_ref()),
            project_memory::Request::Pin { project, .. } => (Pending::Pin, project.as_ref()),
            project_memory::Request::Reverify { project, .. } => {
                (Pending::Reverify, project.as_ref())
            }
            project_memory::Request::Keep { project, .. } => (Pending::Keep, project.as_ref()),
            project_memory::Request::Forget { project, .. } => (Pending::Forget, project.as_ref()),
        };
        if let Some(project) = request_project
            && self.project_memory.project.as_ref() != Some(project)
        {
            return;
        }
        let reload_all_after_add =
            pending == Pending::Add && self.project_memory.all_scopes && request_project.is_some();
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
            client::runtime()?.block_on(async {
                let reply = project_memory(client.clone(), request).await?;
                if reload_all_after_add {
                    project_memory(client, project_memory::Request::Read { project: None }).await
                } else {
                    Ok(reply)
                }
            })
        });
        self.project_memory.request = Some(cx.spawn_in(window, async move |view, cx| {
            let result = task.await;
            let _ = view.update_in(cx, |app, _, cx| {
                if app.screen != Screen::ProjectMemory
                    || app
                        .client
                        .as_ref()
                        .is_none_or(|client| client.local_pairing_id() != pairing)
                    || app.project_memory.generation != generation
                    || app.project_memory.scope != scope
                    || scope
                        .as_ref()
                        .is_some_and(|expected| app.scope.as_ref() != Some(expected))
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
                            | (
                                Pending::Reverify,
                                Some(EditStatus::Verified | EditStatus::Saved),
                            )
                            | (Pending::Keep, Some(EditStatus::Kept | EditStatus::Saved))
                            | (Pending::Forget, Some(EditStatus::Deleted)) => {
                                state.draft = None;
                                state.saved = true;
                            }
                            (Pending::Reverify, Some(EditStatus::StillStale)) => {
                                state.error = Some(
                                    "Still stale on this host: required capability is not currently available."
                                        .into(),
                                );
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
        let project = self.project_memory.project.as_ref().map(|project| {
            project.file_name().map_or_else(
                || project.display().to_string(),
                |name| name.to_string_lossy().into_owned(),
            )
        });
        let state = &self.project_memory;
        let generation = state.generation;
        let busy = state.pending.is_some();
        let saving = matches!(state.pending, Some(Pending::Add | Pending::Edit));
        let has_project = state.project.is_some();
        let subtitle = if state.all_scopes || !has_project {
            "All global, host, and project memories on this host.".to_owned()
        } else {
            format!(
                "Saved memory available to {}.",
                project.as_deref().unwrap_or("this project")
            )
        };
        let mut header_card = arcade::card(palette)
            .child(arcade::eyebrow(
                palette,
                Tone::Accent,
                if state.all_scopes || !has_project {
                    "OX MEMORY"
                } else {
                    "PROJECT MEMORY"
                },
                cx,
            ))
            .child(div().text_sm().text_color(rgb(palette.fg)).child(subtitle))
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(palette.muted))
                    .child("Pin a note to make it eligible for new sessions."),
            );
        if has_project {
            header_card = header_card.child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .child(
                        button("memory-view-project", "This project")
                            .selected(!state.all_scopes)
                            .toggled(!state.all_scopes)
                            .disabled(busy || state.draft.is_some())
                            .on_click(cx.listener(move |app, _, window, cx| {
                                if app.memory_view_current(generation) {
                                    arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                                    app.set_memory_all_scopes(false, window, cx);
                                }
                            })),
                    )
                    .child(
                        button("memory-view-all", "All scopes")
                            .selected(state.all_scopes)
                            .toggled(state.all_scopes)
                            .disabled(busy || state.draft.is_some())
                            .on_click(cx.listener(move |app, _, window, cx| {
                                if app.memory_view_current(generation) {
                                    arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                                    app.set_memory_all_scopes(true, window, cx);
                                }
                            })),
                    ),
            );
        }
        header_card = header_card.child(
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
                    .on_click(cx.listener(move |app, _, window, cx| {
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
                    })),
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
        );
        let mut view = scroll("project-memory").child(header_card);
        if let Some(draft) = &state.draft {
            let focus = draft.text.read(cx).focus_handle(cx);
            let tags_focus = draft.tags.read(cx).focus_handle(cx);
            let cap_focus = draft.capability.read(cx).focus_handle(cx);
            let draft_id = draft.text.entity_id();
            let expected = draft.edit.as_ref().map(|edit| edit.base.clone());
            let text = draft.text.read(cx).value();
            let raw_capability = draft.capability.read(cx).value();
            let capability_validation_err = (draft.edit.is_none())
                .then(|| project_memory::validate_capability(&raw_capability).err())
                .flatten();
            let can_save = !busy
                && !text.trim().is_empty()
                && capability_validation_err.is_none()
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
                        "Edit this saved note."
                    } else {
                        "Save a memory note on this host."
                    },
                ))
                .child(keyboard_on_tap(
                    Textarea::new(&draft.text).disabled(busy),
                    focus,
                ));
            if draft.edit.is_none() {
                draft_card = draft_card
                    .child(arcade::eyebrow(palette, Tone::Muted, "SCOPE", cx))
                    .child(
                        div().flex().flex_wrap().gap_2().children(
                            ScopeChoice::ALL
                                .into_iter()
                                .enumerate()
                                .map(|(index, option)| {
                                    let enabled =
                                        !busy && (option != ScopeChoice::Project || has_project);
                                    button(("memory-scope", index), option.label())
                                        .selected(draft.scope == option)
                                        .toggled(draft.scope == option)
                                        .disabled(!enabled)
                                        .on_click(cx.listener(move |app, _, _, cx| {
                                            if app.memory_view_current(generation)
                                                && app.project_memory.editing(draft_id)
                                                && let Some(draft) =
                                                    app.project_memory.draft.as_mut()
                                            {
                                                arcade::haptics::trigger(
                                                    arcade::haptics::Haptic::Light,
                                                );
                                                draft.scope = option;
                                                cx.notify();
                                            }
                                        }))
                                }),
                        ),
                    )
                    .when(!has_project, |card| {
                        card.child(
                            div()
                                .text_xs()
                                .text_color(rgb(palette.muted))
                                .child("For a project note, open that project and tap Memory."),
                        )
                    })
                    .child(arcade::eyebrow(palette, Tone::Muted, "KIND", cx))
                    .child(
                        div().flex().flex_wrap().gap_2().children(
                            KindChoice::ALL
                                .into_iter()
                                .enumerate()
                                .map(|(index, option)| {
                                    button(("memory-kind", index), option.label())
                                        .selected(draft.kind == option)
                                        .toggled(draft.kind == option)
                                        .disabled(busy)
                                        .on_click(cx.listener(move |app, _, _, cx| {
                                            if app.memory_view_current(generation)
                                                && app.project_memory.editing(draft_id)
                                                && let Some(draft) =
                                                    app.project_memory.draft.as_mut()
                                            {
                                                arcade::haptics::trigger(
                                                    arcade::haptics::Haptic::Light,
                                                );
                                                draft.kind = option;
                                                cx.notify();
                                            }
                                        }))
                                }),
                        ),
                    )
                    .child(arcade::eyebrow(palette, Tone::Muted, "SENSITIVITY", cx))
                    .child(
                        div().flex().flex_wrap().gap_2().children(
                            SensitivityChoice::ALL.into_iter().enumerate().map(
                                |(index, option)| {
                                    button(("memory-sensitivity", index), option.label())
                                        .selected(draft.sensitivity == option)
                                        .toggled(draft.sensitivity == option)
                                        .disabled(busy)
                                        .on_click(cx.listener(move |app, _, _, cx| {
                                            if app.memory_view_current(generation)
                                                && app.project_memory.editing(draft_id)
                                                && let Some(draft) =
                                                    app.project_memory.draft.as_mut()
                                            {
                                                arcade::haptics::trigger(
                                                    arcade::haptics::Haptic::Light,
                                                );
                                                draft.sensitivity = option;
                                                cx.notify();
                                            }
                                        }))
                                },
                            ),
                        ),
                    )
                    .child(
                        button(
                            "memory-draft-pin",
                            if draft.pin {
                                "Pinned for new sessions"
                            } else {
                                "Pin for new sessions"
                            },
                        )
                        .selected(draft.pin)
                        .toggled(draft.pin)
                        .disabled(busy)
                        .on_click(cx.listener(move |app, _, _, cx| {
                            if app.memory_view_current(generation)
                                && app.project_memory.editing(draft_id)
                                && let Some(draft) = app.project_memory.draft.as_mut()
                            {
                                arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                                draft.pin = !draft.pin;
                                cx.notify();
                            }
                        })),
                    )
                    .child(keyboard_on_tap(
                        Input::new(&draft.tags)
                            .min_h(px(arcade::TOUCH_TARGET))
                            .disabled(busy),
                        tags_focus,
                    ))
                    .child(keyboard_on_tap(
                        Input::new(&draft.capability)
                            .min_h(px(arcade::TOUCH_TARGET))
                            .disabled(busy),
                        cap_focus,
                    ))
                    .when_some(capability_validation_err, |card, cap_err| {
                        card.child(
                            div()
                                .text_xs()
                                .text_color(rgb(palette.warning))
                                .child(cap_err),
                        )
                    });
            }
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
        let query = state
            .filter
            .as_ref()
            .map(|(input, _)| input.read(cx).value().to_string())
            .unwrap_or_default();
        if let Some((filter_input, _)) = state
            .filter
            .as_ref()
            .filter(|_| state.entries.as_ref().is_some_and(|e| !e.is_empty()))
        {
            let filter_focus = filter_input.read(cx).focus_handle(cx);
            view = view.child(
                arcade::card(palette).child(keyboard_on_tap(
                    Input::new(filter_input)
                        .min_h(px(arcade::TOUCH_TARGET))
                        .disabled(busy),
                    filter_focus,
                )),
            );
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
                let filtered: Vec<_> = entries
                    .iter()
                    .filter(|entry| entry.matches_query(&query))
                    .collect();
                let active_project = state.active_project();
                view = view.child(arcade::section_rule(
                    palette,
                    format!("SAVED NOTES · {}", filtered.len()),
                    cx,
                ));
                if filtered.is_empty() {
                    view = view.child(arcade::banner(
                        palette,
                        Tone::Muted,
                        "NO MATCHES",
                        "No memories match this filter.",
                        cx,
                    ));
                } else {
                    view = view.children(filtered.into_iter().enumerate().map(|(index, entry)| {
                        let is_stale = entry.stale_reason.is_some();
                        let mut row = arcade::card(palette)
                            .gap(px(6.))
                            .when(is_stale, |card| card.border_color(rgb(palette.warning)))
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
                                            .text_sm()
                                            .text_color(rgb(palette.fg))
                                            .child(conversation_rows::selectable(
                                                format!("memory-text-{index}"),
                                                entry.text.clone(),
                                            )),
                                    )
                                    .when(is_stale, |r| {
                                        r.child(arcade::status_pill(
                                            palette,
                                            Tone::Warning,
                                            "STALE",
                                            cx,
                                        ))
                                    }),
                            )
                            .when_some(entry.stale_reason.as_deref(), |card, reason| {
                                card.child(
                                    div()
                                        .text_xs()
                                        .text_color(rgb(palette.warning))
                                        .child(format!("! {reason}")),
                                )
                            })
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(rgb(palette.muted))
                                    .child(entry.detail_for(state.all_scopes || !has_project)),
                            )
                            .when_some(entry.provenance_line(), |card, prov| {
                                card.child(
                                    div().text_xs().text_color(rgb(palette.muted)).child(prov),
                                )
                            });
                        if let Some(target) = entry
                            .edit_target()
                            .filter(|target| !duplicates.contains(target.revision.id.as_str()))
                        {
                            let pin_id = target.revision.id.clone();
                            let reverify_id = target.revision.id.clone();
                            let keep_id = target.revision.id.clone();
                            let next_pin = !entry.pinned;
                            let forget_id = target.revision.id.clone();
                            let project_for_pin = active_project.clone();
                            let project_for_reverify = active_project.clone();
                            let project_for_keep = active_project.clone();
                            let project_for_forget = active_project.clone();
                            row = row.child(
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .justify_end()
                                    .gap_2()
                                    .when(is_stale, |actions| {
                                        actions
                                            .child(
                                                button(("reverify-memory-note", index), "Reverify")
                                                    .disabled(busy || state.draft.is_some())
                                                    .on_click(cx.listener(
                                                        move |app, _, window, cx| {
                                                            if app.memory_view_current(generation) {
                                                                arcade::haptics::trigger(
                                                                    arcade::haptics::Haptic::Light,
                                                                );
                                                                app.request_project_memory(
                                                                    project_memory::Request::Reverify {
                                                                        project: project_for_reverify.clone(),
                                                                        id: reverify_id.clone(),
                                                                    },
                                                                    window,
                                                                    cx,
                                                                );
                                                            }
                                                        },
                                                    )),
                                            )
                                            .child(
                                                button(("keep-memory-note", index), "Keep")
                                                    .disabled(busy || state.draft.is_some())
                                                    .on_click(cx.listener(
                                                        move |app, _, window, cx| {
                                                            if app.memory_view_current(generation) {
                                                                arcade::haptics::trigger(
                                                                    arcade::haptics::Haptic::Light,
                                                                );
                                                                app.request_project_memory(
                                                                    project_memory::Request::Keep {
                                                                        project: project_for_keep.clone(),
                                                                        id: keep_id.clone(),
                                                                    },
                                                                    window,
                                                                    cx,
                                                                );
                                                            }
                                                        },
                                                    )),
                                            )
                                    })
                                    .child(
                                        button(
                                            ("edit-memory-note", index),
                                            if is_stale { "Update" } else { "Edit" },
                                        )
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
                                                if app.memory_view_current(generation) {
                                                    arcade::haptics::trigger(
                                                        arcade::haptics::Haptic::Light,
                                                    );
                                                    app.request_project_memory(
                                                        project_memory::Request::Pin {
                                                            project: project_for_pin.clone(),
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
                                                if app.memory_view_current(generation) {
                                                    arcade::haptics::trigger(
                                                        arcade::haptics::Haptic::Warning,
                                                    );
                                                    app.request_project_memory(
                                                        project_memory::Request::Forget {
                                                            project: project_for_forget.clone(),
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
            }
            None if busy => {
                view = view.child(arcade::banner(
                    palette,
                    Tone::Accent,
                    "LOADING",
                    "Reading OX Memory…",
                    cx,
                ));
            }
            None => {}
        }
        view
    }
}
