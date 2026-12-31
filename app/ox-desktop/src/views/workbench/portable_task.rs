//! Portable Development Task ("Continue elsewhere") sheet with bundle summary chips,
//! destination host picker, live capability preflight checks (`✓` / `!`), and inline
//! Evidence-Backed Expiring Memory review (`Reverify` / `Update` / `Keep` / `Forget`).

use super::Workbench;
use crate::{
    appearance::{LABEL_FONT, Palette, Step},
    kit::{
        CONTROL_RADIUS, OVERLAY_RADIUS, SPACE_M, SPACE_S, SPACE_XS, button, choice_button, col,
        copied_recently, danger_button, field as kit_field, input as kit_input, mark_copied,
        micro_label, row, small, status_badge, toolbar_button,
    },
};
use gpui::{prelude::FluentBuilder, *};
use gpui_component::{input::InputState, scroll::ScrollableElement};
use ox_desk_core::{
    actions::{Action as DeskAction, MoveSession},
    mentions::ComposerContext,
    portable_task::{
        MemoryLifecycleAction, PortablePreflightRequest, PortableStaleMemory,
        PortableTaskDestination, PortableTaskPreflight, PortableTaskSummary, PreflightStatus,
        destination_move_block_reason,
    },
    runtime::Route,
    store::{Connection, PortablePreflightState},
};
use uuid::Uuid;

pub(super) struct PortableTaskSheet {
    pub thread: String,
    pub selected_host: Option<String>,
    pub user_picked_export: bool,
    pub auto_selected_initial_host: bool,
    pub editing_memory: Option<(String, u64, Entity<InputState>)>,
}

fn summary_chip(p: Palette, text: impl Into<SharedString>, color: u32) -> Div {
    div()
        .px(px(SPACE_S))
        .py(px(2.))
        .rounded(px(CONTROL_RADIUS))
        .border_1()
        .border_color(rgb(if color == p.warning { color } else { p.line }))
        .bg(rgb(p.bg))
        .font_family(LABEL_FONT)
        .text_size(p.text(Step::Label))
        .text_color(rgb(color))
        .child(text.into())
}

fn build_summary_chips(p: Palette, summary: &PortableTaskSummary) -> Div {
    let mut chips = row().flex_wrap().gap(px(SPACE_XS));
    chips = chips.child(summary_chip(
        p,
        format!(
            "{}/{} exchanges",
            summary.carried_items, summary.total_items
        ),
        p.fg,
    ));
    if summary.dirty_files > 0 {
        chips = chips.child(summary_chip(
            p,
            format!(
                "{} dirty files (+{} -{})",
                summary.dirty_files, summary.additions, summary.deletions
            ),
            p.accent,
        ));
    } else {
        chips = chips.child(summary_chip(p, "Clean working tree", p.success));
    }
    if let Some(branch) = summary.branch.as_deref().filter(|b| !b.is_empty()) {
        chips = chips.child(summary_chip(p, format!("branch {branch}"), p.muted));
    }
    if summary.checkpoint_ref.is_some() {
        chips = chips.child(summary_chip(p, "checkpoint ready", p.success));
    }
    if summary.context_chip_count > 0 || summary.queued_prompt_count > 0 {
        chips = chips.child(summary_chip(
            p,
            format!(
                "{} context · {} queued",
                summary.context_chip_count, summary.queued_prompt_count
            ),
            p.muted,
        ));
    }
    if summary.active_workers > 0 || summary.completed_workers > 0 {
        chips = chips.child(summary_chip(
            p,
            format!(
                "{} active · {} finished workers",
                summary.active_workers, summary.completed_workers
            ),
            p.muted,
        ));
    }
    chips = chips.child(summary_chip(
        p,
        format!("{} memories packed", summary.included_memories),
        p.muted,
    ));
    if summary.withheld_sensitive_memories > 0 {
        chips = chips.child(summary_chip(
            p,
            format!(
                "{} local-only withheld",
                summary.withheld_sensitive_memories
            ),
            p.warning,
        ));
    }
    chips
}

impl Workbench {
    pub(super) fn continue_elsewhere_button(
        &self,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> Option<gpui_component::button::Button> {
        let store = self.store.as_ref()?;
        let thread = store.selected()?;
        if store.state() != &Connection::Ready
            || !store.supports_portable_task_for(thread)
            || store.in_terminal(thread)
            || self.live_move_pending()
        {
            return None;
        }
        let open = self.portable_sheet.is_some();
        let btn = toolbar_button(
            p,
            "continue-elsewhere",
            "Continue elsewhere…",
            true,
            cx.listener(|s, _, _, cx| {
                if s.portable_sheet.is_some() {
                    s.close_portable_task(cx);
                } else {
                    s.open_portable_task(None, cx);
                }
            }),
        )
        .tooltip("Inspect portable task bundle, destination host readiness, and memory freshness");
        Some(if open {
            btn.bg(rgb(p.raised)).text_color(rgb(p.fg))
        } else {
            btn
        })
    }

    pub(super) fn open_portable_task(
        &mut self,
        preferred_host: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let Some(thread) = self
            .store
            .as_ref()
            .and_then(|s| s.selected())
            .map(str::to_owned)
        else {
            return;
        };
        self.close_launch(cx);
        self.move_picker = None;
        self.close_execution_planner(cx);
        let auto_selected = preferred_host.is_some();
        self.portable_sheet = Some(PortableTaskSheet {
            thread,
            selected_host: preferred_host,
            user_picked_export: false,
            auto_selected_initial_host: auto_selected,
            editing_memory: None,
        });
        self.refresh_portable_task(cx);
    }

    pub(super) fn refresh_portable_task(&mut self, cx: &mut Context<Self>) {
        let Some(sheet) = self.portable_sheet.as_ref() else {
            return;
        };
        let thread = sheet.thread.clone();
        let destination_host = sheet.selected_host.clone();
        let Some(store) = self.store.as_mut() else {
            return;
        };
        let target_route = Some(store.thread_route(Some(&thread)));
        let context_chips = store
            .contexts(Some(&thread))
            .iter()
            .map(ComposerContext::label)
            .collect();
        if let Err(err) = store.request_portable_preflight(PortablePreflightRequest {
            thread,
            destination_host,
            target_route,
            context_chips,
            include_export_bundle: true,
        }) {
            self.launch_error = Some(err.to_string());
        }
        cx.notify();
    }

    pub(super) fn close_portable_task(&mut self, cx: &mut Context<Self>) {
        self.portable_sheet = None;
        if let Some(store) = self.store.as_mut() {
            store.clear_portable_preflight();
        }
        cx.notify();
    }

    pub(super) fn dismiss_portable_task_layer(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(sheet) = self.portable_sheet.as_mut() else {
            return false;
        };
        if sheet.editing_memory.take().is_some() {
            cx.notify();
            return true;
        }
        self.close_portable_task(cx);
        true
    }

    fn dispatch_stale_memory_action(&mut self, op: MemoryLifecycleAction, cx: &mut Context<Self>) {
        let thread = self.portable_sheet.as_ref().map(|s| s.thread.clone());
        if let Some(store) = self.store.as_mut()
            && let Err(err) = store.manage_memory_lifecycle(thread, op)
        {
            self.launch_error = Some(err.to_string());
        }
        cx.notify();
    }

    fn render_stale_memory_card(
        &self,
        p: Palette,
        idx: usize,
        mem: &PortableStaleMemory,
        editing: Option<&(String, u64, Entity<InputState>)>,
        cx: &mut Context<Self>,
    ) -> Div {
        let id = mem.id.clone();
        let seq = mem.seq;
        let text = mem.text.clone();
        let mut meta_parts = vec![mem.kind.clone(), mem.sensitivity.clone()];
        if let Some(cap) = &mem.applies_to_capability {
            meta_parts.push(format!("requires {cap}"));
        }
        if let Some(vhost) = &mem.verified_host {
            meta_parts.push(format!("verified on {vhost}"));
        }
        let meta_line = meta_parts.join(" · ");

        let is_editing_this = editing.is_some_and(|(edit_id, _, _)| edit_id == &mem.id);
        let controls = if let Some((_, edit_seq, input)) = editing.filter(|_| is_editing_this) {
            let save_id = id.clone();
            let expected_seq = *edit_seq;
            let input_entity = input.clone();
            col()
                .gap(px(SPACE_XS))
                .child(kit_input(&input_entity))
                .child(
                    row()
                        .flex_wrap()
                        .gap(px(SPACE_XS))
                        .child(button(
                            p,
                            ("stale-mem-save", idx),
                            "Save update",
                            false,
                            true,
                            cx.listener(move |s, _, _, cx| {
                                let updated = input_entity.read(cx).value().trim().to_owned();
                                if updated.is_empty() {
                                    return;
                                }
                                if let Some(sheet) = s.portable_sheet.as_mut() {
                                    sheet.editing_memory = None;
                                }
                                s.dispatch_stale_memory_action(
                                    MemoryLifecycleAction::Update {
                                        id: save_id.clone(),
                                        expected_seq,
                                        text: updated,
                                    },
                                    cx,
                                );
                            }),
                        ))
                        .child(toolbar_button(
                            p,
                            ("stale-mem-cancel", idx),
                            "Cancel",
                            true,
                            cx.listener(|s, _, _, cx| {
                                if let Some(sheet) = s.portable_sheet.as_mut() {
                                    sheet.editing_memory = None;
                                }
                                cx.notify();
                            }),
                        )),
                )
        } else {
            let rev_id = id.clone();
            let upd_id = id.clone();
            let upd_text = text.clone();
            let keep_id = id.clone();
            let forget_id = id;
            row()
                .flex_wrap()
                .gap(px(SPACE_XS))
                .child(button(
                    p,
                    ("stale-mem-reverify", idx),
                    "Reverify",
                    false,
                    true,
                    cx.listener(move |s, _, _, cx| {
                        s.dispatch_stale_memory_action(
                            MemoryLifecycleAction::Reverify { id: rev_id.clone() },
                            cx,
                        );
                    }),
                ))
                .child(button(
                    p,
                    ("stale-mem-update", idx),
                    "Update",
                    false,
                    true,
                    cx.listener(move |s, _, window, cx| {
                        let editor =
                            kit_field(&upd_text, "Updated memory fact or rule", false, window, cx);
                        let focus = editor.read(cx).focus_handle(cx);
                        window.on_next_frame(move |w, cx| focus.focus(w, cx));
                        if let Some(sheet) = s.portable_sheet.as_mut() {
                            sheet.editing_memory = Some((upd_id.clone(), seq, editor));
                        }
                        cx.notify();
                    }),
                ))
                .child(button(
                    p,
                    ("stale-mem-keep", idx),
                    "Keep",
                    false,
                    true,
                    cx.listener(move |s, _, _, cx| {
                        s.dispatch_stale_memory_action(
                            MemoryLifecycleAction::Keep {
                                id: keep_id.clone(),
                            },
                            cx,
                        );
                    }),
                ))
                .child(danger_button(
                    p,
                    ("stale-mem-forget", idx),
                    "Forget",
                    true,
                    cx.listener(move |s, _, _, cx| {
                        s.dispatch_stale_memory_action(
                            MemoryLifecycleAction::Forget {
                                id: forget_id.clone(),
                            },
                            cx,
                        );
                    }),
                ))
        };

        col()
            .p(px(SPACE_S))
            .gap(px(SPACE_XS))
            .rounded(px(CONTROL_RADIUS))
            .border_1()
            .border_color(rgb(p.warning))
            .bg(rgb(p.bg))
            .child(
                row()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap(px(SPACE_S))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(p.text(Step::Ui))
                            .text_color(rgb(p.fg))
                            .child(text),
                    )
                    .child(status_badge(p, p.warning, "STALE")),
            )
            .child(
                div()
                    .text_size(p.text(Step::Meta))
                    .text_color(rgb(p.warning))
                    .child(format!("! {}", mem.stale_reason)),
            )
            .child(small(p, meta_line))
            .child(controls)
    }

    pub(super) fn portable_task_sheet(
        &mut self,
        max_height: Pixels,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let current_selected = self
            .store
            .as_ref()
            .and_then(|s| s.selected())
            .map(str::to_owned);
        if self
            .portable_sheet
            .as_ref()
            .is_some_and(|s| Some(s.thread.as_str()) != current_selected.as_deref())
        {
            self.portable_sheet = None;
            return None;
        }
        self.portable_sheet.as_ref()?;

        let state = self
            .store
            .as_ref()
            .and_then(|s| s.portable_preflight_state())
            .cloned();

        // Auto-select the first available paired destination host once when initial preflight arrives.
        let mut trigger_auto_host_refresh = false;
        if let Some(pf) = state.as_ref().and_then(|s| s.preflight.as_ref())
            && let Some(sheet) = self.portable_sheet.as_mut()
            && !sheet.auto_selected_initial_host
            && !sheet.user_picked_export
            && sheet.selected_host.is_none()
        {
            sheet.auto_selected_initial_host = true;
            if let Some(first_dest) = pf
                .destinations
                .iter()
                .find(|d| d.online && d.unavailable_reason.is_none())
                .or_else(|| pf.destinations.first())
            {
                sheet.selected_host = Some(first_dest.id.clone());
                trigger_auto_host_refresh = true;
            }
        }
        if trigger_auto_host_refresh {
            self.refresh_portable_task(cx);
        }

        let p = Palette::get(cx);
        let sheet = self.portable_sheet.as_ref()?;
        let thread = sheet.thread.clone();
        let selected_host = sheet.selected_host.clone();
        let editing_memory = sheet.editing_memory.clone();
        let expected_route = self.store.as_ref().map(|s| s.thread_route(Some(&thread)));
        let running = self
            .store
            .as_ref()
            .and_then(|s| s.transcript(&thread))
            .is_some_and(|t| t.active_turn().is_some());

        let header = row()
            .flex_wrap()
            .items_start()
            .justify_between()
            .gap(px(SPACE_S))
            .child(
                col()
                    .flex_1()
                    .min_w_0()
                    .gap(px(2.))
                    .child(micro_label(p, "PORTABLE DEVELOPMENT TASK"))
                    .child(
                        div()
                            .text_size(p.text(Step::Title))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(p.fg))
                            .child("Continue elsewhere"),
                    )
                    .child(small(
                        p,
                        "Carry objective, working-tree snapshot, worker links, and non-sensitive project memories.",
                    )),
            )
            .child(
                row()
                    .flex_shrink_0()
                    .gap(px(SPACE_XS))
                    .child(toolbar_button(
                        p,
                        "portable-refresh",
                        "Refresh",
                        !state.as_ref().is_some_and(|s| s.loading),
                        cx.listener(|s, _, _, cx| s.refresh_portable_task(cx)),
                    ))
                    .child(toolbar_button(
                        p,
                        "portable-close",
                        "Close",
                        true,
                        cx.listener(|s, _, _, cx| s.close_portable_task(cx)),
                    )),
            );

        let mut body = col().w_full().gap(px(SPACE_M));
        let (ready_pf, active_destination, can_continue_on_host, export_json) =
            evaluate_desktop_portable_readiness(
                state.as_ref(),
                &thread,
                selected_host.as_deref(),
                expected_route.as_ref(),
            );

        let render_dest_picker =
            |destinations: &[PortableTaskDestination], cx: &mut Context<Self>| -> Div {
                let mut dest_row = row().flex_wrap().gap(px(SPACE_XS));
                for (idx, dest) in destinations.iter().enumerate() {
                    let dest_id = dest.id.clone();
                    let is_selected = selected_host.as_deref() == Some(dest.id.as_str());
                    let suffix = if !dest.online {
                        " · offline"
                    } else if let Some(os) = &dest.os {
                        match os.as_str() {
                            "macos" => " · macOS",
                            "linux" => " · Linux",
                            _ => "",
                        }
                    } else {
                        ""
                    };
                    let label = format!("{}{suffix}", dest.name);
                    dest_row = dest_row.child(choice_button(
                        p,
                        ("portable-dest-host", idx),
                        label,
                        is_selected,
                        true,
                        cx.listener(move |s, _, _, cx| {
                            if let Some(sh) = s.portable_sheet.as_mut() {
                                sh.selected_host = Some(dest_id.clone());
                                sh.user_picked_export = false;
                            }
                            s.refresh_portable_task(cx);
                        }),
                    ));
                }
                let export_selected = selected_host.is_none();
                dest_row = dest_row.child(choice_button(
                    p,
                    "portable-dest-export",
                    "Export portable bundle",
                    export_selected,
                    true,
                    cx.listener(|s, _, _, cx| {
                        if let Some(sh) = s.portable_sheet.as_mut() {
                            sh.selected_host = None;
                            sh.user_picked_export = true;
                        }
                        s.refresh_portable_task(cx);
                    }),
                ));
                col()
                    .gap(px(SPACE_XS))
                    .child(micro_label(p, "DESTINATION"))
                    .child(dest_row)
            };

        match state.as_ref() {
            None => {
                body = body.child(small(p, "Inspecting portable task bundle…"));
            }
            Some(st) if st.error.is_some() => {
                if !st.known_destinations.is_empty() {
                    body = body.child(render_dest_picker(&st.known_destinations, cx));
                }
                let err = st.error.clone().unwrap_or_default();
                body = body.child(crate::kit::banner_tone(p, "portable-error", p.error, err));
            }
            Some(st) => {
                if let Some(pf) = ready_pf {
                    // 1. Objective & bundle summary chips
                    body = body.child(
                        col()
                            .gap(px(SPACE_XS))
                            .when(!pf.summary.objective.trim().is_empty(), |c| {
                                c.child(
                                    div()
                                        .text_size(p.text(Step::Ui))
                                        .text_color(rgb(p.fg))
                                        .child(format!("Objective: {}", pf.summary.objective)),
                                )
                            })
                            .child(build_summary_chips(p, &pf.summary)),
                    );

                    // 2. Destination host picker
                    body = body.child(render_dest_picker(&pf.destinations, cx));

                    // 3. Live capability preflight checks
                    if !pf.checks.is_empty() {
                        let mut checks_box = col()
                            .p(px(SPACE_S))
                            .gap(px(SPACE_XS))
                            .rounded(px(CONTROL_RADIUS))
                            .border_1()
                            .border_color(rgb(p.line))
                            .bg(rgb(p.bg));
                        for check in &pf.checks {
                            let color = match check.status {
                                PreflightStatus::Ready => p.success,
                                PreflightStatus::Warning => p.warning,
                                PreflightStatus::Blocked => p.error,
                            };
                            let text_color = match check.status {
                                PreflightStatus::Ready => p.fg,
                                PreflightStatus::Warning => p.warning,
                                PreflightStatus::Blocked => p.error,
                            };
                            checks_box = checks_box.child(
                                col()
                                    .gap(px(2.))
                                    .child(
                                        row()
                                            .items_center()
                                            .gap(px(SPACE_S))
                                            .child(
                                                div()
                                                    .w(px(14.))
                                                    .flex_shrink_0()
                                                    .font_family(LABEL_FONT)
                                                    .text_size(p.text(Step::Ui))
                                                    .font_weight(FontWeight::BOLD)
                                                    .text_color(rgb(color))
                                                    .child(check.status.desktop_glyph()),
                                            )
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .min_w_0()
                                                    .text_size(p.text(Step::Ui))
                                                    .text_color(rgb(text_color))
                                                    .child(check.label.clone()),
                                            ),
                                    )
                                    .when_some(check.detail.as_ref(), |c, detail| {
                                        c.child(div().pl(px(22.)).child(small(p, detail.clone())))
                                    }),
                            );
                        }
                        body = body.child(
                            col()
                                .gap(px(SPACE_XS))
                                .child(micro_label(p, "CAPABILITY PREFLIGHT"))
                                .child(checks_box),
                        );
                    }

                    // 4. Stale Evidence-Backed Memory cards
                    if !pf.stale_memories.is_empty() {
                        let mut stale_col = col().gap(px(SPACE_S));
                        for (idx, mem) in pf.stale_memories.iter().enumerate() {
                            stale_col = stale_col.child(self.render_stale_memory_card(
                                p,
                                idx,
                                mem,
                                editing_memory.as_ref(),
                                cx,
                            ));
                        }
                        body = body.child(
                            col()
                                .gap(px(SPACE_XS))
                                .child(
                                    row()
                                        .items_center()
                                        .gap(px(SPACE_S))
                                        .child(micro_label(p, "EVIDENCE-BACKED MEMORY FRESHNESS"))
                                        .child(small(
                                            p,
                                            format!(
                                                "{} stale note(s) need review",
                                                pf.stale_memories.len()
                                            ),
                                        )),
                                )
                                .child(stale_col),
                        );
                    }
                } else {
                    if !st.known_destinations.is_empty() {
                        body = body.child(render_dest_picker(&st.known_destinations, cx));
                    }
                    body = body.child(small(
                        p,
                        "Evaluating workspace snapshot, paired host readiness, and memory freshness…",
                    ));
                }
                if let Some(status_msg) = st.last_memory_status.as_deref() {
                    body = body.child(small(p, status_msg.to_owned()).text_color(rgb(p.accent)));
                }
            }
        }

        let copy_key = format!("portable-bundle:{thread}");
        let copied = copied_recently(&copy_key);

        let (cta_label, cta_enabled) = match (&selected_host, &active_destination) {
            (Some(_), Some(dest)) => {
                let label = if running {
                    format!("Continue on {} after turn", dest.name)
                } else {
                    format!("Continue on {}", dest.name)
                };
                (label, can_continue_on_host)
            }
            (Some(_), None) => ("Checking destination…".to_owned(), false),
            (None, _) => (
                if copied {
                    "Copied bundle ✓".to_owned()
                } else {
                    "Export bundle".to_owned()
                },
                export_json.is_some(),
            ),
        };

        let secondary_export = (active_destination.is_some() && export_json.is_some()).then(|| {
            let json = export_json.clone().unwrap_or_default();
            let key = copy_key.clone();
            toolbar_button(
                p,
                "portable-copy-bundle",
                if copied {
                    "Copied JSON ✓"
                } else {
                    "Copy bundle JSON"
                },
                true,
                move |_, _, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(json.clone()));
                    mark_copied(key.clone(), cx);
                },
            )
        });

        let move_dest = active_destination.map(|d| (d.id, d.name));
        let footer = row()
            .flex_wrap()
            .flex_shrink_0()
            .items_center()
            .justify_between()
            .gap(px(SPACE_S))
            .child(
                row()
                    .flex_wrap()
                    .items_center()
                    .gap(px(SPACE_S))
                    .children(secondary_export)
                    .child(toolbar_button(
                        p,
                        "portable-manage-hosts",
                        "Manage host links",
                        true,
                        cx.listener(|_, _, _, cx| {
                            cx.emit(crate::views::worker_sheet::OpenWorkerHosts)
                        }),
                    )),
            )
            .child(
                row()
                    .flex_shrink_0()
                    .gap(px(SPACE_S))
                    .child(toolbar_button(
                        p,
                        "portable-cancel",
                        "Cancel",
                        true,
                        cx.listener(|s, _, _, cx| s.close_portable_task(cx)),
                    ))
                    .child(button(
                        p,
                        "portable-primary-cta",
                        cta_label,
                        true,
                        cta_enabled,
                        cx.listener(move |s, _, _, cx| {
                            if let Some((dest_id, _dest_name)) = &move_dest {
                                s.close_portable_task(cx);
                                s.action(
                                    cx,
                                    DeskAction::MoveSession(MoveSession {
                                        thread: thread.clone(),
                                        destination: dest_id.clone(),
                                        operation: Uuid::new_v4().to_string(),
                                        after_turn: running,
                                    }),
                                );
                            } else if let Some(json) = &export_json {
                                cx.write_to_clipboard(ClipboardItem::new_string(json.clone()));
                                mark_copied(copy_key.clone(), cx);
                                s.launch_notice =
                                    Some("Copied portable task bundle JSON to clipboard.".into());
                                cx.notify();
                            }
                        }),
                    )),
            );

        Some(
            col()
                .id("continue-elsewhere-sheet")
                .key_context(crate::views::composer_keys::OWN_ESCAPE)
                .w_full()
                .flex_shrink_0()
                .max_h(max_height)
                .p(px(SPACE_M))
                .gap(px(SPACE_M))
                .rounded(px(OVERLAY_RADIUS))
                .border_1()
                .border_color(rgb(p.line_strong))
                .bg(rgb(p.panel))
                .on_key_down(cx.listener(|s, e: &KeyDownEvent, _, cx| {
                    if e.keystroke.key == "escape" {
                        s.dismiss_portable_task_layer(cx);
                        cx.stop_propagation();
                    }
                }))
                .child(header)
                .child(
                    div()
                        .id("continue-elsewhere-body")
                        .min_h_0()
                        .overflow_y_scrollbar()
                        .child(body),
                )
                .child(footer)
                .into_any_element(),
        )
    }
}

fn evaluate_desktop_portable_readiness<'a>(
    state: Option<&'a PortablePreflightState>,
    thread: &str,
    selected_host: Option<&str>,
    expected_route: Option<&Route>,
) -> (
    Option<&'a PortableTaskPreflight>,
    Option<PortableTaskDestination>,
    bool,
    Option<String>,
) {
    let Some(st) = state else {
        return (None, None, false, None);
    };
    let all_destinations = st
        .preflight
        .as_ref()
        .map(|pf| pf.destinations.as_slice())
        .unwrap_or(st.known_destinations.as_slice());
    let active_destination = selected_host
        .and_then(|id| all_destinations.iter().find(|d| d.id == id))
        .cloned();
    let Some(ready_pf) = st.ready_preflight(thread, selected_host, expected_route) else {
        return (None, active_destination, false, None);
    };
    let export_json = ready_pf.bundle.as_ref().map(|b| b.to_pretty_json());
    let can_continue = match (&active_destination, expected_route) {
        (Some(dest), Some(route)) => {
            ready_pf.can_continue && destination_move_block_reason(dest, route).is_none()
        }
        (Some(dest), None) => {
            ready_pf.can_continue
                && dest.online
                && dest.supports_move
                && dest.unavailable_reason.is_none()
        }
        (None, _) => false,
    };
    (
        Some(ready_pf),
        active_destination,
        can_continue,
        export_json,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use ox_desk_core::portable_task::{
        PORTABLE_TASK_SCHEMA_VERSION, PortableTaskBundle, PortableWorkspaceSnapshot,
    };

    #[::core::prelude::v1::test]
    fn switching_from_passing_host_a_to_host_b_disables_continue_and_export_until_host_b_preflight_lands()
     {
        let route = Route::CODEX_SUBSCRIPTION;
        let host_a = PortableTaskDestination {
            id: "host-a".into(),
            name: "Studio A".into(),
            online: true,
            supports_move: true,
            supports_portable_task: true,
            may_sync_memory: true,
            has_project: true,
            os: Some("macos".into()),
            routes: vec![route.clone()],
            routes_known: true,
            capabilities: vec!["macos".into(), "codex".into()],
            capabilities_verified: true,
            unavailable_reason: None,
        };
        let host_b = PortableTaskDestination {
            id: "host-b".into(),
            name: "Linux B".into(),
            online: true,
            supports_move: false,
            supports_portable_task: true,
            may_sync_memory: true,
            has_project: true,
            os: Some("linux".into()),
            routes: vec![route.clone()],
            routes_known: true,
            capabilities: vec!["linux".into()],
            capabilities_verified: true,
            unavailable_reason: Some("Moves disabled".into()),
        };
        let pf_a = PortableTaskPreflight {
            thread: "t1".into(),
            destination_host: Some("host-a".into()),
            summary: PortableTaskSummary::default(),
            destinations: vec![host_a.clone(), host_b.clone()],
            checks: vec![],
            stale_memories: vec![],
            can_continue: true,
            bundle: Some(Box::new(PortableTaskBundle {
                schema_version: PORTABLE_TASK_SCHEMA_VERSION,
                created_at: 1,
                source_host_id: "src".into(),
                source_host_name: "src".into(),
                source_session: "t1".into(),
                source_route: route.clone(),
                title: "T".into(),
                objective: "Obj".into(),
                handoff_excerpt: vec![],
                total_items: 0,
                omitted_items: 0,
                context_chips: vec![],
                queued_prompts: vec![],
                workspace: PortableWorkspaceSnapshot::default(),
                workers: vec![],
                verification_summary: None,
                memories: vec![],
                withheld_sensitive_memories: 0,
                ..Default::default()
            })),
        };
        let state_a = PortablePreflightState {
            request_id: None,
            loading: false,
            thread: "t1".into(),
            requested_destination: Some("host-a".into()),
            destination_host: Some("host-a".into()),
            target_route: Some(route.clone()),
            known_destinations: vec![host_a, host_b],
            last_request: None,
            preflight: Some(pf_a),
            error: None,
            last_memory_status: None,
        };

        // Host A is selected and matches `(thread, destination, route)` -> Continue & export enabled!
        let (ready, _, can_cont, export) =
            evaluate_desktop_portable_readiness(Some(&state_a), "t1", Some("host-a"), Some(&route));
        assert!(ready.is_some());
        assert!(can_cont);
        assert!(export.is_some());

        // User switches selection to Host B before Host B's preflight resolves -> Continue & export disabled!
        let (ready_b, dest_b, can_cont_b, export_b) =
            evaluate_desktop_portable_readiness(Some(&state_a), "t1", Some("host-b"), Some(&route));
        assert!(ready_b.is_none());
        assert_eq!(dest_b.unwrap().id, "host-b");
        assert!(!can_cont_b);
        assert!(export_b.is_none());

        // Route mismatch also invalidates readiness immediately!
        let other_route = Route::codex_api("openai/gpt-5".into());
        let (ready_r, _, can_cont_r, export_r) = evaluate_desktop_portable_readiness(
            Some(&state_a),
            "t1",
            Some("host-a"),
            Some(&other_route),
        );
        assert!(ready_r.is_none());
        assert!(!can_cont_r);
        assert!(export_r.is_none());
    }
}
