use super::workbench::Workbench;
use crate::appearance::Step;
use crate::kit::{DropdownMenu, PopupMenuItem, menu_note};
use crate::{appearance::Palette, col, kit::button, row};
use gpui::{prelude::FluentBuilder, *};
use gpui_component::{
    button::ButtonVariants,
    input::{InputEvent, TextareaState},
};
use ox_desk_core::actions::Action as DeskAction;
use ox_desk_core::runtime::{Access, Runtime};

fn alternate_submit(secondary: bool, enter_sends: bool) -> bool {
    secondary && enter_sends
}
fn native_command(store: &ox_desk_core::store::Store, owner: Option<&str>) -> bool {
    store.parse_command(owner, store.draft(owner)).is_some()
}

fn attachments_ready(store: &ox_desk_core::store::Store, owner: Option<&str>) -> bool {
    let images = store.draft_images(owner);
    super::mention_menu::accepted_attachments(store, owner, images)
        && (!super::mention_menu::needs_model_schema(store, images)
            || (store.has_command_schema() && !store.commands_loading()))
        && store.image_model_warning(owner).is_none()
}

/// Which controls the submit row shows. The Stop slot is owned by the running
/// turn, not by the draft: typing a steer message must never take it away.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SubmitSlots {
    stop: bool,
    send: bool,
}

fn submit_slots(running: bool, selected: bool) -> SubmitSlots {
    SubmitSlots {
        stop: running && selected,
        send: true,
    }
}

fn submit_label(
    discovering: bool,
    term: bool,
    is_command: bool,
    busy: bool,
    can_steer: bool,
) -> &'static str {
    if discovering {
        "Finding commands…"
    } else if term {
        "Open in terminal ↗"
    } else if is_command {
        "Run command"
    } else if busy {
        "Sending…"
    } else if can_steer {
        "Steer"
    } else {
        "Send"
    }
}

pub(super) fn typed_launch(
    owner: &str,
    text: &str,
    runtime: Runtime,
) -> Option<Result<DeskAction, String>> {
    use ox_desk_core::modes::{Level, ModeRequest};
    let yolo = ModeRequest::Level(Level::Yolo);
    if let Some(result) = ox_desk_core::handoff::HandoffStart::parse_command(owner, text) {
        return Some(result.map(|mut start| {
            start.yolo_confirmed = start.mode == yolo;
            DeskAction::StartHandoff(start)
        }));
    }
    if !runtime.supports_workers() {
        return None;
    }
    ox_desk_core::origin::WorkerStart::parse_command(owner, text).map(|result| {
        result.map(|mut start| {
            start.yolo_confirmed = start.permission == Some(yolo);
            DeskAction::StartWorker(start)
        })
    })
}

impl Workbench {
    fn send_input(
        &mut self,
        owner: Option<&str>,
        alternate: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(store) = &self.store else {
            return;
        };
        if self.image_work.contains_key(&owner.map(str::to_owned)) || store.selected() != owner {
            return;
        }
        if !native_command(store, owner) && !attachments_ready(store, owner) {
            return;
        }
        let id = owner.map(str::to_owned);
        if let Some(edit) = store.editing_prompt(owner) {
            let tool = ox_desk_core::mentions::ComposerTool::Save(edit.to_owned());
            if let Some(action) = self.store.as_mut().and_then(|s| s.use_tool(owner, tool)) {
                self.action(cx, action);
            }
            return;
        }
        if store.draft(owner).trim() == "/model" {
            self.action(cx, DeskAction::DraftEdit(id, String::new()));
            self.open_model_picker(super::route_chip::Kind::Model, window, cx);
            return;
        }
        if let Some(result) =
            owner.and_then(|id| typed_launch(id, store.draft(owner), self.route.runtime))
        {
            match result {
                Ok(action) => {
                    let remote =
                        matches!(&action, DeskAction::StartHandoff(start) if start.host.is_some());
                    self.action(cx, action);
                    if !remote {
                        self.action(cx, DeskAction::DraftEdit(id, String::new()));
                    }
                }
                Err(message) => {
                    self.launch_error = Some(message);
                    cx.notify();
                }
            }
            return;
        }
        let action = if native_command(store, owner) {
            if !store.has_command_schema() || store.commands_loading() {
                self.pending_command = Some((id, store.draft(owner).to_owned()));
                cx.notify();
                return;
            }
            DeskAction::ExecuteCommand(id)
        } else {
            if store.prefers_queue(
                owner,
                cx.global::<crate::preferences::behavior::Active>()
                    .queue_next
                    ^ alternate,
            ) {
                if let Some(warning) = owner.and_then(|id| store.queue_warning(id)) {
                    self.launch_error = Some(warning.into());
                    cx.notify();
                    return;
                }
                let Some(action) = owner.and_then(|id| store.queue_action(id)) else {
                    return;
                };
                action
            } else {
                DeskAction::Submit(id)
            }
        };
        self.action(cx, action);
    }

    pub(super) fn finish_command_discovery(&mut self, cx: &mut Context<Self>) {
        let Some(store) = &self.store else { return };
        if !store.has_command_schema() || store.commands_loading() {
            return;
        }
        if let Some((owner, text)) = self.pending_command.take()
            && self.front
            && store.selected() == owner.as_deref()
            && store.draft(owner.as_deref()) == text
        {
            self.action(cx, DeskAction::ExecuteCommand(owner));
        }
    }

    pub(super) fn composer(
        &mut self,
        width: Pixels,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        if !cx.has_active_drag() {
            self.file_hover = None;
        }
        let p = Palette::get(cx);
        let missing_file_sizes: Vec<std::path::PathBuf> = self
            .store
            .as_ref()
            .map(|store| {
                let key = store.selected();
                store
                    .draft_images(key)
                    .iter()
                    .filter_map(|img| match img {
                        ox_desk_core::mentions::ImageInput::File(path)
                            if !self.file_size_cache.contains_key(path) =>
                        {
                            Some(path.clone())
                        }
                        _ => None,
                    })
                    .collect()
            })
            .unwrap_or_default();
        if !missing_file_sizes.is_empty() {
            self.probe_file_sizes(missing_file_sizes, cx);
        }
        self.sync_attachments(cx);
        let Some(store) = &self.store else {
            return col();
        };
        let mut model_controls = self.model_controls(width, cx).into_iter();
        let model = model_controls.next();
        let selected = store.selected().map(str::to_owned);
        let key = selected.as_deref();
        let show_attach = self.can_pick_files(store, key);
        let draft = store.draft(key);
        let busy = store.sending(key);
        let running = key
            .and_then(|id| store.transcript(id))
            .is_some_and(|t| t.active_turn().is_some());
        let can_steer = key.is_some_and(|id| store.can_steer(id));
        let enabled = (store.can_compose(key) || key.is_some_and(|id| store.can_queue(id)))
            && !self.image_work.contains_key(&selected)
            && (native_command(store, key) || attachments_ready(store, key))
            && (!draft.trim().is_empty()
                || !store.draft_images(key).is_empty()
                || !store.contexts(key).is_empty()
                || store.editing_prompt(key).is_some());
        let enter_sends = cx
            .global::<crate::preferences::behavior::Active>()
            .enter_sends;
        if self.enter_sends != enter_sends {
            for editor in self.editors.values() {
                editor.update(cx, |e, cx| e.set_submit_on_enter(enter_sends, cx));
            }
            self.enter_sends = enter_sends;
        }
        let editor = self
            .editors
            .entry(selected.clone())
            .or_insert_with(|| {
                let owner = selected.clone();
                let placeholder = if owner
                    .as_deref()
                    .is_some_and(|id| store.origin(id).is_some())
                {
                    "Send an instruction to this worker…".to_owned()
                } else {
                    format!("Message {}…", store.profile().route.runtime.name())
                };
                let editor = cx.new(|cx| {
                    TextareaState::new(window, cx)
                        .auto_grow(2, 6)
                        .submit_on_enter(enter_sends)
                        .placeholder(placeholder)
                });
                cx.subscribe_in(
                    &editor,
                    window,
                    move |s, field, event, window, cx| match event {
                        InputEvent::Change => {
                            if let Some(store) = &mut s.store {
                                let text = field.read(cx).value();
                                if store.draft(owner.as_deref()) != text.as_ref() {
                                    let _ = store.dispatch(DeskAction::DraftEdit(
                                        owner.clone(),
                                        text.to_string(),
                                    ));
                                    s.schedule_draft_save(cx);
                                    cx.notify();
                                }
                            }
                            s.completion_changed(field, cx);
                            s.search_mention(owner.clone(), field.clone(), cx);
                        }
                        InputEvent::PressEnter { secondary, shift }
                            if field.update(cx, |input, cx| {
                                input.marked_text_range(window, cx).is_none()
                            }) && (*secondary
                                || (!shift
                                    && cx
                                        .global::<crate::preferences::behavior::Active>()
                                        .enter_sends)) =>
                        {
                            s.send_input(
                                owner.as_deref(),
                                alternate_submit(
                                    *secondary,
                                    cx.global::<crate::preferences::behavior::Active>()
                                        .enter_sends,
                                ),
                                window,
                                cx,
                            )
                        }
                        _ => (),
                    },
                )
                .detach();
                editor
            })
            .clone();
        super::workbench::touch_lru(&mut self.editor_order, selected.clone());
        let evicted_editors = super::workbench::editor_evictions(
            &mut self.editor_order,
            &selected,
            super::workbench::MAX_IDLE_EDITORS,
            |key| {
                !store.draft(key.as_deref()).is_empty()
                    || !store.draft_images(key.as_deref()).is_empty()
                    || self
                        .editors
                        .get(key)
                        .is_some_and(|ed| ed.read(cx).focus_handle(cx).is_focused(window))
            },
        );
        for key in evicted_editors {
            self.editors.remove(&key);
        }
        if editor.read(cx).value().as_ref() != draft {
            editor.update(cx, |e, cx| {
                // The IME owns its temporary preedit until the platform commits it.
                if e.marked_text_range(window, cx).is_none() {
                    e.set_value(draft.to_owned(), window, cx);
                }
            });
        }
        let native_command = native_command(store, key);
        let is_command = native_command || draft.trim() == "/model";
        if self.focus_editor_for.as_ref() == Some(&selected) {
            self.focus_editor_for = None;
            editor.read(cx).focus_handle(cx).focus(window, cx);
        }
        let discovering =
            native_command && (!store.has_command_schema() || store.commands_loading());
        let term = is_command
            && draft.trim() != "/model"
            && matches!(
                store.parse_command(key, draft),
                Some(ox_desk_core::slash::Action::Terminal)
            );
        let enabled = enabled && !discovering;
        let send = if store.editing_prompt(key).is_some() {
            "Save follow-up"
        } else if store.prefers_queue(
            key,
            cx.global::<crate::preferences::behavior::Active>()
                .queue_next,
        ) && !is_command
        {
            "Queue next"
        } else {
            submit_label(discovering, term, is_command, busy, can_steer)
        };
        let effective = store.applied_access(key);
        let mode = store.displayed_access(key);
        let granted = key
            .and_then(|id| store.session_mark(id, "yolo_grant"))
            .is_some_and(|v| v == true);
        // A live grant shows on the chip whatever the session's current mode is.
        let value = match (key, mode) {
            (Some(_), Some(m)) if granted && m.bypasses_permissions() => {
                "YOLO + workers".to_owned()
            }
            (Some(_), Some(m)) if granted => {
                format!("{} · YOLO allowed for workers", permission_value(m))
            }
            (Some(_), None) if granted => "YOLO allowed for workers".to_owned(),
            (_, Some(m)) => permission_value(m),
            (Some(id), None)
                if self.route.runtime == ox_desk_core::runtime::Runtime::Claude
                    && store.is_ended(id)
                    && store.starting_default().is_none() =>
            {
                "Claude Code default".to_owned()
            }
            (Some(_), None) => "Permissions unknown".to_owned(),
            (None, None) => default_permission(
                self.route.runtime,
                cx.try_global::<crate::preferences::behavior::Active>()
                    .map(|a| a.0)
                    .unwrap_or_default(),
            ),
        };
        let queued_access = key.and_then(|id| store.queued_access(id));
        let after_turn = key.is_some_and(|id| store.can_queue_access(id));
        let access_hint = if let Some(mode) = queued_access {
            format!(
                "Permissions: {value}. Next turn: {}",
                permission_value(mode)
            )
        } else if key.is_none() {
            format!("Permissions for the next thread: {value}")
        } else if let Some(m) = mode.filter(|m| m.bypasses_permissions()) {
            // The chip says only "YOLO"; the harness's own term stays in the hint.
            format!("Permissions: {value}. {}", m.description())
        } else {
            format!("Permissions: {value}")
        };
        // Animate the YOLO flame only while a turn is actively running; when idle,
        // the static flame below avoids 8 Hz full-window GPU repaints.
        if effective.is_some_and(Access::bypasses_permissions)
            && running
            && p.motion
            && self.front
            && window.is_visible()
            && window.is_window_active()
        {
            self.fire
                .get_or_insert_with(|| cx.new(crate::activity::Runner::burning));
        } else {
            self.fire = None;
        }
        let owner = selected.clone();
        let view = cx.weak_entity();
        let presets = key.map_or_else(
            || Access::choices(self.route.runtime).to_vec(),
            |id| store.session_access_choices(id),
        );
        // The grant menu (and its Revoke) follows the grant, not the current mode, so a
        // grant stays visible and revocable after the session drops back to Default.
        let grant_offer =
            key.is_some() && (granted || effective.is_some_and(Access::bypasses_permissions));
        // Commands on linked hosts: offered below YOLO, and while on so it can be turned off.
        let shell_grant = key.and_then(|id| store.linked_shell_grant(id));
        let access = crate::kit::chip(
            p,
            "access-preset",
            "",
            value,
            false,
            key.map_or_else(|| store.can_send(None), |id| store.can_change_access(id)),
            |_, _, _| {},
        )
        .tooltip(access_hint)
        .dropdown_menu_with_anchor(Anchor::BottomLeft, move |mut menu, _, _| {
            if after_turn {
                menu = menu.item(menu_note("Changes apply after this turn"));
            }
            for &preset in &presets {
                let id = owner.clone();
                let view = view.clone();
                menu = menu.item(
                    crate::kit::menu_item(preset.label())
                        .checked(queued_access.or(mode) == Some(preset))
                        .on_click(move |_, _, cx| {
                            let _ = view.update(cx, |s, cx| {
                                if s.store.as_ref().and_then(|s| s.selected()) == id.as_deref() {
                                    let action = match &id {
                                        Some(id) => DeskAction::SetAccess(id.clone(), preset),
                                        None => DeskAction::SetNextAccess(preset),
                                    };
                                    s.action(cx, action);
                                }
                            });
                        }),
                );
            }
            if grant_offer {
                // The grant and its revoke share one group: the consequence is said in the menu.
                let id = owner.clone();
                let view = view.clone();
                menu = menu
                    .separator()
                    .item(PopupMenuItem::label("Workers and handoffs"));
                if granted {
                    menu = menu
                        .item(menu_note(
                            "YOLO is allowed for workers and handoffs started here.",
                        ))
                        .item(
                            crate::kit::menu_item("Revoke YOLO for workers and handoffs").on_click(
                                move |_, _, cx| {
                                    let _ = view.update(cx, |s, cx| {
                                        if let Some(id) = &id {
                                            s.action(cx, DeskAction::YoloGrant(id.clone(), false));
                                        }
                                    });
                                },
                            ),
                        );
                } else {
                    menu = menu
                        .item(menu_note(
                            "Lets workers and handoffs start in YOLO without asking.",
                        ))
                        .item(
                            crate::kit::menu_item("Allow YOLO for workers and handoffs").on_click(
                                move |_, _, cx| {
                                    let _ = view.update(cx, |s, cx| {
                                        if let Some(id) = &id {
                                            s.action(cx, DeskAction::YoloGrant(id.clone(), true));
                                        }
                                    });
                                },
                            ),
                        );
                }
            }
            if let Some(on) = shell_grant {
                let id = owner.clone();
                let setup = view.clone();
                let view = view.clone();
                menu = menu
                    .separator()
                    .item(PopupMenuItem::label("Linked hosts"))
                    .item(menu_note(if on {
                        "This session runs commands on linked hosts without asking."
                    } else {
                        "Without this, each request to run commands on a linked host asks you."
                    }))
                    .item(
                        crate::kit::menu_item(if on {
                            "Ask before commands on linked hosts"
                        } else {
                            "Allow commands on linked hosts"
                        })
                        .on_click(move |_, _, cx| {
                            let _ = view.update(cx, |s, cx| {
                                if let Some(id) = &id {
                                    s.action(cx, DeskAction::LinkedShellGrant(id.clone(), !on));
                                }
                            });
                        }),
                    )
                    // The switch does nothing until the other computer accepts commands.
                    .item(
                        crate::kit::menu_item("Set up linked host commands…").on_click(
                            move |_, _, cx| {
                                let _ = setup.update(cx, |_, cx| {
                                    cx.emit(super::worker_sheet::OpenWorkerHosts)
                                });
                            },
                        ),
                    );
            }
            menu
        });
        let access = access.into_any_element();
        let handoff_notice = key
            .and_then(|id| ox_desk_core::handoff::HandoffStart::parse_command(id, draft))
            .and_then(Result::ok)
            .and_then(|start| ox_desk_core::handoff::provider_notice(&self.route, &start.route()));
        // Separate fixed slots: ■ Stop keeps its own 28 px place for as long as a
        // turn runs, and ↑ Steer / ↑ Send stays beside it whatever the composer holds.
        let slots = submit_slots(running, selected.is_some());
        let stop = slots.stop.then(|| {
            let stop_owner = selected.clone();
            crate::kit::icon_button(
                p,
                "stop-turn",
                "",
                format!(
                    "Stop · Esc or {}",
                    crate::keymap::label(ox_desk_core::keys::Command::Stop)
                ),
                cx.listener(move |s, _, _, cx| {
                    if let Some(id) = stop_owner.clone() {
                        s.action(cx, DeskAction::Stop(id))
                    }
                }),
            )
            .bg(rgb(p.raised))
            .child(gpui::div().size(px(10.)).bg(rgb(p.fg)))
        });
        let send_owner = selected.clone();
        let submit = crate::kit::icon(
            p,
            "send-message",
            gpui_component::IconName::ArrowUp,
            send,
            enabled,
            cx.listener(move |s, _, window, cx| {
                s.send_input(send_owner.as_deref(), false, window, cx)
            }),
        )
        .size(px(crate::kit::CONTROL_HEIGHT))
        .when(enabled, |b| {
            b.primary()
                // The icon control's own muted ink would otherwise sit on the accent fill.
                .text_color(rgb(p.on_accent))
                .border_b(px(crate::kit::KEYCAP_BEVEL))
                .border_color(rgb(p.accent_dim))
        })
        .when(!enabled, |b| b.bg(rgb(p.raised)).text_color(rgb(p.quiet())));
        let native = key.filter(|id| store.is_native_live(id)).map(str::to_owned);
        let attach_owner = selected.clone();
        let can_attach = show_attach
            && (store.can_compose(key) || key.is_some_and(|id| store.can_queue(id)))
            && !self.image_work.contains_key(&selected);
        let attach_button = crate::kit::icon(
            p,
            "attach-file",
            gpui_component::IconName::Plus,
            "Attach image or file",
            can_attach,
            cx.listener(move |s, _, window, cx| {
                s.prompt_attach_files(attach_owner.clone(), window, cx)
            }),
        )
        .size(px(crate::kit::CHIP_HEIGHT));
        let completions = self
            .open_completion(cx)
            .map(|list| self.completion_list(list, cx));
        let attachment =
            self.attachment_preview((window.viewport_size().height * 0.4).min(px(360.)), cx);
        let tools = store.tools(key, false);
        let hovering_files = self.file_hover.is_some();
        col()
            .flex_shrink_0()
            .gap(px(crate::kit::SPACE_S))
            .pt(px(crate::kit::SPACE_M))
            .px(px(crate::kit::SPACE_M))
            .pb(px(crate::kit::SPACE_S))
            .rounded(px(crate::kit::OVERLAY_RADIUS))
            .border_1()
            .border_color(rgb(if hovering_files {
                p.accent
            } else if editor.read(cx).focus_handle(cx).is_focused(window) {
                crate::appearance::mix(p.line_strong, p.accent, 55)
            } else {
                p.line_strong
            }))
            .bg(rgb(if hovering_files { p.raised } else { p.panel }))
            .when(hovering_files, |panel| {
                panel.child(
                    row()
                        .gap(px(crate::kit::SPACE_S))
                        .child(
                            div()
                                .font_family(crate::appearance::LABEL_FONT)
                                .text_size(p.text(Step::Label))
                                .text_color(rgb(p.accent))
                                .child("DROP FILES"),
                        )
                        .child(
                            div()
                                .text_size(p.text(Step::Meta))
                                .text_color(rgb(p.muted))
                                .child(if self.link.remote().is_some() {
                                    if store.replica_can_attach_file(key) {
                                        "Upload files to this host"
                                    } else {
                                        "Attach images to this conversation"
                                    }
                                } else {
                                    "Reference local files in this conversation"
                                }),
                        ),
                )
            })
            .when(!tools.is_empty(), |panel| {
                panel.child(
                    col()
                        .id("prompt-shelf")
                        .pb_1()
                        .border_b_1()
                        .border_color(rgb(p.line))
                        .max_h(px(154.))
                        .overflow_y_scroll()
                        .gap_1()
                        .children(tools.into_iter().enumerate().map(|(i, r)| {
                            let mut groups: Vec<Vec<_>> = Vec::new();
                            for (j, (label, tool)) in r.actions.into_iter().enumerate() {
                                if let ox_desk_core::mentions::ComposerTool::Remove(_) = tool
                                    && let Some(group) = groups.last_mut()
                                {
                                    group.push((j, label, tool));
                                } else {
                                    groups.push(vec![(j, label, tool)]);
                                }
                            }
                            row()
                                .items_center()
                                .flex_wrap()
                                .gap_1()
                                .when_some(r.preview, |line, text| {
                                    line.child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .when(!r.expanded, |line| line.truncate())
                                            .text_size(p.text(Step::Meta))
                                            .text_color(rgb(p.fg))
                                            .child(text),
                                    )
                                })
                                .children(groups.into_iter().map(|group| {
                                    row()
                                        .flex_shrink_0()
                                        .items_center()
                                        .when(group.len() == 2, |pill| {
                                            pill.rounded_md()
                                                .border_1()
                                                .border_color(rgb(p.line_strong))
                                                .bg(rgb(p.raised))
                                        })
                                        .children(group.into_iter().map(|(j, label, tool)| {
                                            let owner = selected.clone();
                                            use ox_desk_core::mentions::ComposerTool;
                                            let chip = label != "Close"
                                                && matches!(
                                                    tool,
                                                    ComposerTool::Preview(_)
                                                        | ComposerTool::ShowStash
                                                );
                                            let danger =
                                                matches!(label.as_str(), "Remove" | "Clear");
                                            let btn = crate::kit::toolbar_button(
                                                p,
                                                SharedString::from(format!(
                                                    "composer-tool-{i}-{j}"
                                                )),
                                                label,
                                                true,
                                                cx.listener(move |s, _, _, cx| {
                                                    if let Some(store) = &mut s.store
                                                        && store.selected() == owner.as_deref()
                                                    {
                                                        if let Some(action) = store.use_tool(
                                                            owner.as_deref(),
                                                            tool.clone(),
                                                        ) {
                                                            s.action(cx, action);
                                                        }
                                                        s.schedule_draft_save(cx);
                                                        cx.notify();
                                                    }
                                                }),
                                            );
                                            if chip {
                                                btn.bg(rgb(p.raised)).text_color(rgb(p.accent))
                                            } else if danger {
                                                btn.text_color(rgb(p.error))
                                            } else {
                                                btn
                                            }
                                        }))
                                }))
                        })),
                )
            })
            .children(attachment)
            .children(completions)
            .when_some(native, |panel, id| {
                panel.child(
                    col()
                        .id("native-live-notice")
                        .gap_2()
                        .child(
                            div()
                                .text_size(p.text(Step::Meta))
                                .text_color(rgb(p.muted))
                                .child(store.native_live_hint()),
                        )
                        .child(row().child(button(
                            p,
                            "continue-native",
                            "Continue in a new OX session".to_owned(),
                            false,
                            true,
                            cx.listener(move |s, _, _, cx| {
                                s.action(cx, DeskAction::ForkThread(id.clone()))
                            }),
                        ))),
                )
            })
            .when_some(handoff_notice, |panel, notice| {
                panel.child(
                    div()
                        .id("handoff-provider-notice")
                        .text_size(p.text(Step::Meta))
                        .text_color(rgb(p.muted))
                        .child(notice),
                )
            })
            // Marked for the test probe so window tests focus the composer by id.
            .child(crate::platform::layout_probe::mark_element(
                div()
                    .w_full()
                    .children(super::mention_menu::composer_input(self, &editor, cx)),
                &gpui::ElementId::from("composer"),
                &gpui::SharedString::from("Composer"),
                true,
            ))
            .child(
                row()
                    .items_center()
                    .gap(px(crate::kit::SPACE_XS))
                    .child(
                        row()
                            .flex_1()
                            .min_w_0()
                            .flex_wrap()
                            .items_center()
                            .gap(px(crate::kit::SPACE_XS))
                            .when(show_attach, |r| r.child(attach_button))
                            .children(model)
                            .child(access)
                            .children(self.plan_run_button(p, cx))
                            .when(effective.is_some_and(Access::bypasses_permissions), |r| {
                                r.child(match &self.fire {
                                    Some(fire) => fire.clone().into_any_element(),
                                    None => crate::activity::flame(p, 0).into_any_element(),
                                })
                            })
                            .when(
                                !model_controls.as_slice().is_empty() && width >= px(540.),
                                |r| r.child(div().flex_1()),
                            )
                            .children(model_controls),
                    )
                    .child(
                        row()
                            .flex_shrink_0()
                            .gap(px(crate::kit::SPACE_XS))
                            .children(stop)
                            .child(submit),
                    ),
            )
    }
}

/// What a new session starts in when no permission mode has been chosen for it:
/// the "New sessions start in" setting, or the runtime's own default.
fn default_permission(
    runtime: ox_desk_core::runtime::Runtime,
    behavior: ox_desk_core::desktop_behavior::Behavior,
) -> String {
    use ox_desk_core::runtime::Runtime;
    let start = match runtime {
        Runtime::Claude => behavior.claude_start,
        Runtime::Codex => behavior.codex_start,
        Runtime::Antigravity => behavior.antigravity_start,
        Runtime::OpenCode => behavior.opencode_start,
        Runtime::Oxa => behavior.oxa_start,
    };
    match (runtime, start) {
        (_, Some(mode)) => permission_value(mode),
        (Runtime::Claude, None) => "Claude Code default".to_owned(),
        (Runtime::Codex, None) => "Configured in Codex".to_owned(),
        (Runtime::Antigravity, None) => "Antigravity default".to_owned(),
        (Runtime::OpenCode, None) => "OpenCode default".to_owned(),
        (Runtime::Oxa, None) => Access::Workspace.label().to_owned(),
    }
}

/// The permission chip's value: the mode alone, with Claude's "Default" spelled out.
fn permission_value(mode: Access) -> String {
    match mode {
        Access::Default => "Ask before edits".to_owned(),
        other => other.label().to_owned(),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn modified_enter_only_inverts_when_enter_sends() {
        assert!(alternate_submit(true, true));
        assert!(!alternate_submit(true, false));
        assert!(!alternate_submit(false, true));
    }

    use super::{alternate_submit, submit_label, submit_slots};

    #[test]
    fn antigravity_image_send_uses_host_capability_without_a_codex_model_schema() {
        use ox_desk_core::{
            host_protocol::{Cursor, Scope, ScopeState, Server},
            links::LinkEvent,
            mentions::ImageInput,
            runtime::{Billing, Route, Runtime},
            store::{Profile, Store},
        };
        let route = Route {
            runtime: Runtime::Antigravity,
            billing: Billing::Subscription,
        };
        let mut store = Store::remote_client(
            Profile {
                project: "/p".into(),
                route: route.clone(),
                provider: "google".into(),
            },
            |_, _| Ok("sent".into()),
        );
        let update = |caps: &[&str], seq| {
            LinkEvent::Host(Box::new(Server::Snapshot {
                cursor: Cursor {
                    epoch: "e".into(),
                    seq,
                },
                scopes: vec![ScopeState {
                    scope: Scope {
                        project: "/p".into(),
                        route: route.clone(),
                    },
                    connection: "ready".into(),
                    capabilities: caps.iter().map(|s| (*s).to_owned()).collect(),
                    sessions: vec![],
                    asks: vec![],
                    transcripts: Default::default(),
                    detail: serde_json::json!({}),
                    synced: Default::default(),
                }],
            }))
        };
        store.apply(update(&["start", "attach_image"], 1));
        store.attach_image(
            None,
            crate::platform::attachments::encode("image/png", b"png"),
        );
        assert!(!store.has_command_schema());
        assert!(super::attachments_ready(&store, None));
        store.apply(update(&["start", "attach_file"], 2));
        assert!(!super::attachments_ready(&store, None));
        store.remove_image(None, 0);
        store.attach_image(
            None,
            ImageInput::Document {
                name: "spec.pdf".into(),
                data: "YQ==".into(),
            },
        );
        assert!(super::attachments_ready(&store, None));
        store.apply(update(&["start", "attach_image"], 3));
        assert!(!super::attachments_ready(&store, None));
        store.remove_image(None, 0);
        store.attach_image(None, ImageInput::File("/tmp/remote-path.png".into()));
        assert!(!super::attachments_ready(&store, None));
    }

    #[test]
    fn stop_keeps_its_slot_while_a_steer_draft_is_typed() {
        let running = submit_slots(true, true);
        assert!(running.stop, "a running turn always owns the stop slot");
        assert!(running.send, "the steer control stays beside it");

        let idle = submit_slots(false, true);
        assert!(!idle.stop);
        assert!(idle.send);

        let no_thread = submit_slots(true, false);
        assert!(!no_thread.stop, "there is no turn to stop without a thread");
    }

    #[test]
    fn send_label_stays_steer_for_every_draft_length() {
        for _draft in ["", "keep going", "  ", "a long steer instruction"] {
            assert_eq!(submit_label(false, false, false, false, true), "Steer");
        }
        assert_eq!(submit_label(false, false, false, false, false), "Send");
        assert_eq!(
            submit_label(true, false, false, false, true),
            "Finding commands…"
        );
        assert_eq!(
            submit_label(false, true, true, false, true),
            "Open in terminal ↗"
        );
        assert_eq!(
            submit_label(false, false, true, false, false),
            "Run command"
        );
        assert_eq!(submit_label(false, false, false, true, false), "Sending…");
    }
}
