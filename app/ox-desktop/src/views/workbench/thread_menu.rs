use super::Workbench;
use crate::views::worker_sheet::LaunchKind;
use crate::{
    appearance::Palette,
    kit::{DropdownMenu, button, field},
    row,
};
use gpui::{prelude::FluentBuilder, *};
use gpui_component::input::{Input, InputState};
use ox_desk_core::actions::Action;

pub(super) enum ThreadEdit {
    Name(String, Entity<InputState>),
    Archive(String),
    /// End a busy thread (a running turn, approval or worker), after confirmation.
    End(String),
}
impl ThreadEdit {
    fn owner(&self) -> &str {
        match self {
            Self::Name(id, _) | Self::Archive(id) | Self::End(id) => id,
        }
    }
}

/// Notify `Host` that the user renamed a thread from the workbench header menu so
/// `sidebar.json` records the custom title.
pub(in crate::views) struct ThreadRenamed {
    pub id: String,
    pub name: String,
}
impl EventEmitter<ThreadRenamed> for Workbench {}

impl Workbench {
    fn apply_thread_edit(&mut self, cx: &mut Context<Self>) {
        let action = match &self.thread_edit {
            Some(ThreadEdit::Name(id, input)) => {
                let name = input.read(cx).value();
                if name.trim().is_empty() {
                    return;
                }
                cx.emit(ThreadRenamed {
                    id: id.clone(),
                    name: name.trim().to_owned(),
                });
                Action::RenameThread(id.clone(), name.to_string())
            }
            Some(ThreadEdit::Archive(id)) => Action::ArchiveThread(id.clone()),
            Some(ThreadEdit::End(id)) => Action::ForceEndSession(id.clone()),
            None => return,
        };
        self.thread_edit = None;
        self.action(cx, action);
    }
    /// Close an open rename, archive or end row without applying it.
    fn cancel_thread_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let composing = match &self.thread_edit {
            Some(ThreadEdit::Name(_, input)) => input.update(cx, |input, cx| {
                input.focus_handle(cx).is_focused(window)
                    && input.marked_text_range(window, cx).is_some()
            }),
            Some(_) => false,
            None => return false,
        };
        if composing {
            return false;
        }
        self.thread_edit = None;
        self.focus_editor_for = Some(
            self.store
                .as_ref()
                .and_then(|store| store.selected())
                .map(str::to_owned),
        );
        cx.notify();
        true
    }

    /// Escape closes one thing at a time: an Effort or Speed list, the worker or handoff
    /// sheet, a thread edit, the file preview, then the review pane. The model picker has its
    /// own Escape, and so does a sheet or preview that has the keyboard.
    pub(in crate::views) fn dismiss_top(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if let Some(store) = self.store.as_mut()
            && let Some(id) = store.selected().map(str::to_owned)
            && store
                .review_tools(&id)
                .is_some_and(|t| t.boards.panel.is_some())
        {
            store.review_tools_mut(&id).boards.panel = None;
            cx.notify();
            return true;
        }
        if let Some(store) = self.store.as_mut()
            && let Some(id) = store.selected().map(str::to_owned)
            && store.review_tools(&id).is_some_and(|t| t.anchor.is_some())
        {
            store.review_command(
                &id,
                ox_desk_core::actions::Action::CloseSideChat(id.clone()),
            );
            cx.notify();
            return true;
        }
        if let Some(picker) = &self.model_picker {
            if !picker.is_tuning() {
                return false;
            }
            self.model_picker = None;
            cx.notify();
            return true;
        }
        if self.planner_sheet.is_some() {
            self.close_execution_planner(cx);
            return true;
        }
        if self.dismiss_portable_task_layer(cx) {
            return true;
        }
        if self.launch.is_some() {
            self.close_launch(cx);
            return true;
        }
        if self.cancel_thread_edit(window, cx) || self.close_attachment_preview(cx) {
            return true;
        }
        if self.file_preview.is_some() {
            self.close_file_preview(cx);
            return true;
        }
        if let Some(store) = &mut self.store {
            let owner = store.selected().map(str::to_owned);
            if store.dismiss_composer_layer(owner.as_deref()) {
                self.schedule_draft_save(cx);
                cx.notify();
                return true;
            }
        }
        // A request hides the pane and leaves it open for later.
        let shown = self
            .store
            .as_ref()
            .is_some_and(|store| store.asks().is_empty());
        if self.review.open && shown {
            if self.dismiss_active_review_note(window, cx) {
                return true;
            }
            self.toggle_review(window, cx);
            return true;
        }
        false
    }

    pub(crate) fn request_archive(&mut self, id: String, cx: &mut Context<Self>) {
        if self.store.as_ref().is_some_and(|store| {
            store.can_manage_thread(&id)
                && store.can_edit_thread_metadata()
                && !store.is_native_live(&id)
        }) {
            self.thread_edit = Some(ThreadEdit::Archive(id));
            cx.notify();
        }
    }
    /// End a thread's live process. A busy thread (running turn, pending approval or
    /// running worker) asks first, inline, because ending it cancels that work.
    pub(crate) fn request_end(&mut self, id: String, cx: &mut Context<Self>) {
        let busy = self
            .store
            .as_ref()
            .is_some_and(|store| store.thread_busy(&id))
            || self.running_workers(&id, cx) > 0;
        if busy {
            self.thread_edit = Some(ThreadEdit::End(id));
            cx.notify();
        } else {
            self.action(cx, Action::EndSession(id));
        }
    }
    pub(super) fn thread_menu(
        &mut self,
        has_tools: bool,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let id = self.store.as_ref()?.selected()?.to_owned();
        let store = self.store.as_ref()?;
        let manage = store.can_manage_thread(&id);
        let can_end = store.can_end_session(&id);
        let can_launch =
            store.state() == &ox_desk_core::store::Connection::Ready && !store.in_terminal(&id);
        let can_plan_run = can_launch && store.supports_execution_planner_for(Some(&id));
        let can_portable_task = can_launch && store.supports_portable_task_for(&id);
        if !manage && !can_end && !can_launch {
            self.thread_edit = None;
            return None;
        }
        if self
            .thread_edit
            .as_ref()
            .is_some_and(|edit| edit.owner() != id)
        {
            self.thread_edit = None;
        }
        let p = Palette::get(cx);
        if let Some(edit) = &self.thread_edit {
            let (input, label) = match edit {
                ThreadEdit::Name(_, state) => (Some(Input::new(state)), "Save name"),
                ThreadEdit::Archive(_) => (None, "Archive this thread"),
                ThreadEdit::End(_) => (None, "End running session"),
            };
            return Some(
                row()
                    .flex_wrap()
                    .min_w_0()
                    .gap_2()
                    .when_some(input, |r, i| r.child(div().w(px(200.)).min_w_0().child(i)))
                    .child(button(
                        p,
                        "apply-thread-edit",
                        label,
                        true,
                        true,
                        cx.listener(|s, _, _, cx| s.apply_thread_edit(cx)),
                    ))
                    .child(crate::kit::toolbar_button(
                        p,
                        "cancel-thread-edit",
                        "Cancel",
                        true,
                        cx.listener(|s, _, window, cx| {
                            s.cancel_thread_edit(window, cx);
                        }),
                    ))
                    .into_any_element(),
            );
        }
        let view = cx.weak_entity();
        let edit_metadata = manage && store.can_edit_thread_metadata();
        // Codex refuses Archive from a client that does not hold the thread.
        let archivable = edit_metadata && !store.is_native_live(&id);
        let can_generate = manage && store.can_generate_title(&id);
        let tools_label = if self.session_tools_open {
            "Hide session tools"
        } else {
            "Show session tools"
        };
        Some(
            crate::kit::icon(
                p,
                "thread-menu",
                gpui_component::IconName::Ellipsis,
                "Thread actions",
                true,
                |_, _, _| {},
            )
            .dropdown_menu(move |menu, _, _| {
                let tools = view.clone();
                let rename = view.clone();
                let owner = id.clone();
                let target = id.clone();
                let fork = view.clone();
                let archive = view.clone();
                let find = view.clone();
                let archived = id.clone();
                let naming = view.clone();
                let unnamed = id.clone();
                let end = view.clone();
                let ended = id.clone();
                let handoff = view.clone();
                let plan_run = view.clone();
                let portable = view.clone();
                menu.when(has_tools, |menu| menu.item(crate::kit::menu_item(tools_label).on_click(move |_, _, cx| {
                    let _ = tools.update(cx, |s, cx| {
                        s.session_tools_open = !s.session_tools_open;
                        cx.notify();
                    });
                })))
                .when(edit_metadata, |menu| menu.item(
                    crate::kit::menu_item("Rename thread").on_click(move |_, window, cx| {
                        let _ = rename.update(cx, |s, cx| {
                            let Some(store) = &s.store else { return };
                            if !store.can_manage_thread(&owner) {
                                return;
                            }
                            let title = store.catalog_row(&owner).map(|r| r.title()).unwrap_or("");
                            let input = field(title, "Thread name", false, window, cx);
                            let focus = input.read(cx).focus_handle(cx);
                            window.on_next_frame(move |w,cx|focus.focus(w,cx));
                            cx.subscribe(&input, |s, input, event:&gpui_component::input::InputEvent,cx|{
                                if matches!(event, gpui_component::input::InputEvent::PressEnter{..})
                                    && matches!(&s.thread_edit,Some(ThreadEdit::Name(_,current)) if *current == input)
                                { s.apply_thread_edit(cx); }
                            }).detach();
                            s.thread_edit = Some(ThreadEdit::Name(owner.clone(), input));
                            cx.notify();
                        });
                    }),
                ))
                .when(can_generate, |menu| menu.item(
                    crate::kit::menu_item("Generate title").on_click(move |_, _, cx| {
                        let _ = naming.update(cx, |s, cx| s.action(cx, Action::GenerateTitle(unnamed.clone())));
                    }),
                ))
                .when(manage, |menu| menu.item(crate::kit::menu_item("Find in transcript").on_click(move |_,w,cx| {
                    let _ = find.update(cx,|s,cx|s.find_in_transcript(w,cx));
                })))
                .map(|mut menu| {
                    if !manage {
                        return menu;
                    }
                    for (title, expand) in [("Expand all details",Some(true)),("Fold all details",Some(false)),("Show / hide thinking",None)] {
                        let view = view.clone();
                        menu = menu.item(crate::kit::menu_item(title).on_click(move |_,_,cx| {
                            let _ = view.update(cx,|s,cx|s.transcript_folding(expand,cx));
                        }));
                    }
                    menu
                })
                .when(manage, |menu| menu.item(crate::kit::menu_item("Fork thread").on_click(move |_, _, cx| {
                    let _ =
                        fork.update(cx, |s, cx| s.action(cx, Action::ForkThread(target.clone())));
                })))
                .when(archivable, |menu|menu.item(
                    crate::kit::menu_item("Archive thread…").on_click(move |_, _, cx| {
                        let _ = archive.update(cx, |s, cx| {
                            if s.store
                                .as_ref()
                                .is_some_and(|store| store.can_manage_thread(&archived))
                            {
                                s.thread_edit = Some(ThreadEdit::Archive(archived.clone()));
                                cx.notify();
                            }
                        });
                    }),
                ))
                .when(can_plan_run, |menu| menu.item(
                    crate::kit::menu_item("Plan run…").on_click(move |_, _, cx| {
                        let _ = plan_run.update(cx, |s, cx| s.open_execution_planner(cx));
                    }),
                ))
                .when(can_launch, |menu| menu.item(
                    crate::kit::menu_item("Continue in…").on_click(move |_, _, cx| {
                        let _ = handoff.update(cx, |s, cx| s.request_launch(LaunchKind::Handoff, cx));
                    }),
                ))
                .when(can_portable_task, |menu| menu.item(
                    crate::kit::menu_item("Continue elsewhere…").on_click(move |_, _, cx| {
                        let _ = portable.update(cx, |s, cx| s.open_portable_task(None, cx));
                    }),
                ))
                .when(can_end, |menu| menu.item(
                    crate::kit::menu_item("End session").on_click(move |_, _, cx| {
                        let _ = end.update(cx, |s, cx| s.request_end(ended.clone(), cx));
                    }),
                ))
            })
            .into_any_element(),
        )
    }
}
