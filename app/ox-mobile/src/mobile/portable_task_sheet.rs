//! Mobile Portable Development Task ("Continue elsewhere…") sheet with bundle summary chips,
//! destination host picker, ASCII-safe `[OK]` / `[!]` capability preflight checks, and
//! inline Evidence-Backed Memory freshness controls (`Reverify`, `Update`, `Keep`, `Forget`).
//!
//! Strictly adheres to `app/ox-mobile/DESIGN.md`:
//! - >= 44pt touch targets (`arcade::TOUCH_TARGET`), single 48pt `arcade::primary_keycap` CTA.
//! - Explicit >= 44pt `Close` button + registered in `back.rs` (`Step::PortableTaskSheet`).
//! - ASCII-only check glyphs (`[OK]` / `[!]`) safe on all Android Roboto/Noto fonts.

use super::{Mobile, Screen, button, column, keyboard};
use crate::{
    arcade::{self, Palette, Tone},
    keyboard_on_tap,
    mission_control_model::evaluate_mobile_portable_readiness,
};
use gpui::{
    AnyElement, AppContext as _, Context, Entity, Focusable as _, FontWeight,
    InteractiveElement as _, IntoElement, ParentElement as _, Styled as _, Subscription, Window,
    div, prelude::FluentBuilder as _, px, relative, rgb,
};
use gpui_component::{
    Disableable as _, Selectable as _,
    button::ButtonVariants as _,
    input::{Input, InputEvent, InputState},
    scroll::ScrollableElement as _,
};
use ox_desk_core::{
    actions::MoveSession,
    mentions::ComposerContext,
    portable_task::{
        MemoryLifecycleAction, PortablePreflightRequest, PortableStaleMemory,
        PortableTaskDestination, PortableTaskSummary, PreflightStatus,
    },
    store::Connection,
};
use uuid::Uuid;

pub(super) struct MobileMemoryEdit {
    pub(super) id: String,
    pub(super) expected_seq: u64,
    pub(super) input: Entity<InputState>,
    pub(super) _sub: Subscription,
}

pub(super) struct MobilePortableTaskSheet {
    pub(super) thread: String,
    pub(super) selected_host: Option<String>,
    pub(super) editing_memory: Option<MobileMemoryEdit>,
    pub(super) copied_feedback: bool,
}

fn render_summary_pills(
    palette: Palette,
    summary: &PortableTaskSummary,
    cx: &gpui::App,
) -> gpui::Div {
    let mut row = div().flex().flex_wrap().items_center().gap(px(6.));
    row = row.child(arcade::status_pill(
        palette,
        Tone::Accent,
        format!(
            "{}/{} EXCHANGES",
            summary.carried_items, summary.total_items
        ),
        cx,
    ));
    if summary.dirty_files > 0 {
        row = row.child(arcade::status_pill(
            palette,
            Tone::Warning,
            format!(
                "{} DIRTY (+{} -{})",
                summary.dirty_files, summary.additions, summary.deletions
            ),
            cx,
        ));
    } else {
        row = row.child(arcade::status_pill(
            palette,
            Tone::Success,
            "CLEAN TREE",
            cx,
        ));
    }
    if summary.checkpoint_ref.is_some() {
        row = row.child(arcade::status_pill(
            palette,
            Tone::Success,
            "CHECKPOINT",
            cx,
        ));
    }
    if summary.included_memories > 0 {
        row = row.child(arcade::status_pill(
            palette,
            Tone::Muted,
            format!("{} MEMORIES", summary.included_memories),
            cx,
        ));
    }
    if summary.withheld_sensitive_memories > 0 {
        row = row.child(arcade::status_pill(
            palette,
            Tone::Warning,
            format!(
                "{} LOCAL-ONLY WITHHELD",
                summary.withheld_sensitive_memories
            ),
            cx,
        ));
    }
    row
}

impl Mobile {
    pub(super) fn can_open_portable_task(&self) -> bool {
        let Some(store) = self.store() else {
            return false;
        };
        let Some(thread) = self.owner() else {
            return false;
        };
        !self.creating
            && store.state() == &Connection::Ready
            && store.supports_portable_task_for(thread)
            && !store.in_terminal(thread)
    }

    pub(super) fn open_mobile_portable_task(
        &mut self,
        preferred_host: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(thread) = self.owner().map(str::to_owned) else {
            return;
        };
        if !self.can_open_portable_task() {
            return;
        }
        window.blur(cx);
        self.conversation_tools_open = false;
        self.session_actions.close();
        self.access_picker.close();
        self.close_mobile_planner(cx);
        self.portable_task_sheet = Some(MobilePortableTaskSheet {
            thread,
            selected_host: preferred_host,
            editing_memory: None,
            copied_feedback: false,
        });
        self.refresh_mobile_portable_task(cx);
    }

    pub(super) fn refresh_mobile_portable_task(&mut self, cx: &mut Context<Self>) {
        let Some(sheet) = self.portable_task_sheet.as_ref() else {
            return;
        };
        let thread = sheet.thread.clone();
        let destination_host = sheet.selected_host.clone();
        let target_route = self.scope.as_ref().map(|s| s.route.clone());
        let context_chips = self
            .store()
            .map(|s| {
                s.contexts(Some(&thread))
                    .iter()
                    .map(ComposerContext::label)
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        if let Some(store) = self.store_mut()
            && let Err(err) = store.request_portable_preflight(PortablePreflightRequest {
                thread,
                destination_host,
                target_route,
                context_chips,
                include_export_bundle: true,
            })
        {
            self.error = Some(err.to_string());
        }
        cx.notify();
    }

    pub(super) fn close_mobile_portable_task(&mut self, cx: &mut Context<Self>) {
        if self.portable_task_sheet.take().is_some() {
            if let Some(store) = self.store_mut() {
                store.clear_portable_preflight();
            }
            cx.notify();
        }
    }

    pub(super) fn dismiss_mobile_portable_task_layer(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(sheet) = self.portable_task_sheet.as_mut()
            && sheet.editing_memory.take().is_some()
        {
            window.blur(cx);
            cx.notify();
            return;
        }
        self.close_mobile_portable_task(cx);
    }

    fn dispatch_mobile_memory_lifecycle(
        &mut self,
        op: MemoryLifecycleAction,
        cx: &mut Context<Self>,
    ) {
        let thread = self.portable_task_sheet.as_ref().map(|s| s.thread.clone());
        if let Some(store) = self.store_mut()
            && let Err(err) = store.manage_memory_lifecycle(thread, op)
        {
            self.error = Some(err.to_string());
        }
        cx.notify();
    }

    fn render_mobile_stale_memory(
        &self,
        idx: usize,
        mem: &PortableStaleMemory,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let id = mem.id.clone();
        let seq = mem.seq;
        let text = mem.text.clone();
        let mut meta = vec![mem.kind.clone(), mem.sensitivity.clone()];
        if let Some(cap) = &mem.applies_to_capability {
            meta.push(format!("requires {cap}"));
        }
        if let Some(vhost) = &mem.verified_host {
            meta.push(format!("verified on {vhost}"));
        }

        let editing_this = self
            .portable_task_sheet
            .as_ref()
            .and_then(|s| s.editing_memory.as_ref())
            .filter(|e| e.id == mem.id);

        let actions = if let Some(edit) = editing_this {
            let input_entity = edit.input.clone();
            let focus = input_entity.read(cx).focus_handle(cx);
            let save_id = edit.id.clone();
            let expected_seq = edit.expected_seq;
            column()
                .gap(px(8.))
                .child(keyboard_on_tap(
                    Input::new(&input_entity).min_h(px(arcade::TOUCH_TARGET)),
                    focus,
                ))
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap(px(8.))
                        .child(
                            button(("mob-stale-save", idx), "Save update")
                                .flex_1()
                                .min_h(px(arcade::TOUCH_TARGET))
                                .on_click(cx.listener(move |app, _, window, cx| {
                                    let next = input_entity.read(cx).value().trim().to_owned();
                                    if next.is_empty() {
                                        return;
                                    }
                                    window.blur(cx);
                                    if let Some(sh) = app.portable_task_sheet.as_mut() {
                                        sh.editing_memory = None;
                                    }
                                    arcade::haptics::trigger(arcade::haptics::Haptic::Success);
                                    app.dispatch_mobile_memory_lifecycle(
                                        MemoryLifecycleAction::Update {
                                            id: save_id.clone(),
                                            expected_seq,
                                            text: next,
                                        },
                                        cx,
                                    );
                                })),
                        )
                        .child(
                            button(("mob-stale-cancel", idx), "Cancel")
                                .min_h(px(arcade::TOUCH_TARGET))
                                .on_click(cx.listener(|app, _, window, cx| {
                                    window.blur(cx);
                                    if let Some(sh) = app.portable_task_sheet.as_mut() {
                                        sh.editing_memory = None;
                                    }
                                    cx.notify();
                                })),
                        ),
                )
        } else {
            let rev_id = id.clone();
            let upd_id = id.clone();
            let upd_text = text.clone();
            let keep_id = id.clone();
            let forget_id = id;
            div()
                .flex()
                .flex_wrap()
                .gap(px(8.))
                .child(
                    button(("mob-stale-reverify", idx), "Reverify")
                        .min_h(px(arcade::TOUCH_TARGET))
                        .on_click(cx.listener(move |app, _, _, cx| {
                            arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                            app.dispatch_mobile_memory_lifecycle(
                                MemoryLifecycleAction::Reverify { id: rev_id.clone() },
                                cx,
                            );
                        })),
                )
                .child(
                    button(("mob-stale-update", idx), "Update")
                        .min_h(px(arcade::TOUCH_TARGET))
                        .on_click(cx.listener(move |app, _, window, cx| {
                            arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                            let initial = upd_text.clone();
                            let input = cx.new(|cx| {
                                InputState::new(window, cx)
                                    .placeholder("Updated memory note")
                                    .default_value(initial)
                            });
                            let sub = cx.subscribe_in(&input, window, |_, _, event, window, cx| {
                                keyboard(event, window, cx);
                                if matches!(event, InputEvent::Change) {
                                    cx.notify();
                                }
                            });
                            if let Some(sh) = app.portable_task_sheet.as_mut() {
                                sh.editing_memory = Some(MobileMemoryEdit {
                                    id: upd_id.clone(),
                                    expected_seq: seq,
                                    input,
                                    _sub: sub,
                                });
                            }
                            cx.notify();
                        })),
                )
                .child(
                    button(("mob-stale-keep", idx), "Keep")
                        .min_h(px(arcade::TOUCH_TARGET))
                        .on_click(cx.listener(move |app, _, _, cx| {
                            arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                            app.dispatch_mobile_memory_lifecycle(
                                MemoryLifecycleAction::Keep {
                                    id: keep_id.clone(),
                                },
                                cx,
                            );
                        })),
                )
                .child(
                    button(("mob-stale-forget", idx), "Forget")
                        .danger()
                        .min_h(px(arcade::TOUCH_TARGET))
                        .on_click(cx.listener(move |app, _, _, cx| {
                            arcade::haptics::trigger(arcade::haptics::Haptic::Warning);
                            app.dispatch_mobile_memory_lifecycle(
                                MemoryLifecycleAction::Forget {
                                    id: forget_id.clone(),
                                },
                                cx,
                            );
                        })),
                )
        };

        arcade::card(palette)
            .border_color(rgb(palette.warning))
            .gap(px(6.))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_sm()
                            .text_color(rgb(palette.fg))
                            .child(text),
                    )
                    .child(arcade::status_pill(palette, Tone::Warning, "STALE", cx)),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(palette.warning))
                    .child(format!("! {}", mem.stale_reason)),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(palette.muted))
                    .child(meta.join(" · ")),
            )
            .child(actions)
    }

    pub(super) fn mobile_portable_task_sheet_card(
        &self,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if self.screen != Screen::Conversation {
            return None;
        }
        let owner = self.owner();
        let sheet = self
            .portable_task_sheet
            .as_ref()
            .filter(|s| Some(s.thread.as_str()) == owner)?;

        let state = self
            .store()
            .and_then(|s| s.portable_preflight_state())
            .cloned();

        let palette = Palette::get(cx);
        let thread = sheet.thread.clone();
        let selected_host = sheet.selected_host.clone();
        let expected_route = self.scope.as_ref().map(|s| s.route.clone());
        let copied_feedback = sheet.copied_feedback;
        let loading = state.as_ref().is_some_and(|s| s.loading);
        let running = self
            .store()
            .and_then(|s| s.transcript(&thread))
            .is_some_and(|t| t.active_turn().is_some());

        let mut sheet_col = arcade::card(palette)
            .id("mobile-portable-task-sheet")
            .min_h_0()
            .max_h(relative(0.65))
            .overflow_y_scrollbar()
            .border_color(rgb(palette.line_strong))
            .gap(px(10.))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .min_w_0()
                    .child(div().flex_1().min_w_0().child(arcade::section_rule(
                        palette,
                        "CONTINUE ELSEWHERE",
                        cx,
                    )))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .child(
                                button("mobile-portable-refresh", "Refresh")
                                    .min_h(px(arcade::TOUCH_TARGET))
                                    .disabled(loading)
                                    .on_click(cx.listener(|app, _, _, cx| {
                                        arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                                        app.refresh_mobile_portable_task(cx);
                                    })),
                            )
                            .child(
                                button("mobile-portable-close", "Close")
                                    .min_h(px(arcade::TOUCH_TARGET))
                                    .on_click(cx.listener(|app, _, _, cx| {
                                        arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                                        app.close_mobile_portable_task(cx);
                                    })),
                            ),
                    ),
            );

        let (ready_pf, active_destination, can_continue_on_host, export_json) =
            evaluate_mobile_portable_readiness(
                state.as_ref(),
                &thread,
                selected_host.as_deref(),
                expected_route.as_ref(),
            );

        let render_dest_row =
            |destinations: &[PortableTaskDestination], cx: &mut Context<Self>| -> gpui::Div {
                let mut dest_row = div().flex().flex_wrap().gap(px(8.));
                for (idx, dest) in destinations.iter().enumerate() {
                    let dest_id = dest.id.clone();
                    let is_selected = selected_host.as_deref() == Some(dest.id.as_str());
                    let label = if dest.online {
                        dest.name.clone()
                    } else {
                        format!("{} (offline)", dest.name)
                    };
                    dest_row = dest_row.child(
                        button(("mob-portable-dest", idx), label)
                            .min_h(px(arcade::TOUCH_TARGET))
                            .selected(is_selected)
                            .toggled(is_selected)
                            .on_click(cx.listener(move |app, _, _, cx| {
                                arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                                if let Some(sh) = app.portable_task_sheet.as_mut() {
                                    sh.selected_host = Some(dest_id.clone());
                                    sh.copied_feedback = false;
                                }
                                app.refresh_mobile_portable_task(cx);
                            })),
                    );
                }
                let export_selected = selected_host.is_none();
                dest_row = dest_row.child(
                    button("mob-portable-export", "Export bundle")
                        .min_h(px(arcade::TOUCH_TARGET))
                        .selected(export_selected)
                        .toggled(export_selected)
                        .on_click(cx.listener(|app, _, _, cx| {
                            arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                            if let Some(sh) = app.portable_task_sheet.as_mut() {
                                sh.selected_host = None;
                                sh.copied_feedback = false;
                            }
                            app.refresh_mobile_portable_task(cx);
                        })),
                );
                dest_row
            };

        match state.as_ref() {
            None => {
                sheet_col = sheet_col.child(arcade::banner(
                    palette,
                    Tone::Accent,
                    "INSPECTING",
                    "Building portable task bundle…",
                    cx,
                ));
            }
            Some(st) if st.error.is_some() => {
                if !st.known_destinations.is_empty() {
                    sheet_col = sheet_col
                        .child(arcade::eyebrow(palette, Tone::Muted, "DESTINATION", cx))
                        .child(render_dest_row(&st.known_destinations, cx));
                }
                sheet_col = sheet_col.child(arcade::banner(
                    palette,
                    Tone::Error,
                    "PREFLIGHT ERROR",
                    st.error.clone().unwrap_or_default(),
                    cx,
                ));
            }
            Some(st) => {
                if let Some(pf) = ready_pf {
                    if !pf.summary.objective.trim().is_empty() {
                        sheet_col = sheet_col.child(
                            div()
                                .text_sm()
                                .text_color(rgb(palette.fg))
                                .child(format!("Objective: {}", pf.summary.objective)),
                        );
                    }
                    sheet_col = sheet_col.child(render_summary_pills(palette, &pf.summary, cx));

                    // Destination host picker
                    sheet_col = sheet_col
                        .child(arcade::eyebrow(palette, Tone::Muted, "DESTINATION", cx))
                        .child(render_dest_row(&pf.destinations, cx));

                    // Capability preflight checks (ASCII-safe `[OK]` / `[!]` on Android & iOS)
                    if !pf.checks.is_empty() {
                        let mut well = arcade::mono_well(palette, cx).gap(px(6.));
                        for check in &pf.checks {
                            let (glyph, color) = match check.status {
                                PreflightStatus::Ready => ("[OK]", palette.success),
                                PreflightStatus::Warning => ("[!]", palette.warning),
                                PreflightStatus::Blocked => ("[!]", palette.error),
                            };
                            well = well.child(
                                column()
                                    .gap(px(2.))
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap(px(8.))
                                            .min_w_0()
                                            .child(
                                                div()
                                                    .flex_shrink_0()
                                                    .font_weight(FontWeight::BOLD)
                                                    .text_color(rgb(color))
                                                    .child(glyph),
                                            )
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .min_w_0()
                                                    .text_color(rgb(
                                                        if check.status == PreflightStatus::Ready {
                                                            palette.fg
                                                        } else {
                                                            color
                                                        },
                                                    ))
                                                    .child(check.label.clone()),
                                            ),
                                    )
                                    .when_some(check.detail.as_ref(), |c, detail| {
                                        c.child(
                                            div()
                                                .text_xs()
                                                .text_color(rgb(palette.muted))
                                                .child(detail.clone()),
                                        )
                                    }),
                            );
                        }
                        sheet_col = sheet_col
                            .child(arcade::eyebrow(
                                palette,
                                Tone::Muted,
                                "CAPABILITY PREFLIGHT",
                                cx,
                            ))
                            .child(well);
                    }

                    // Stale Evidence-Backed Memory review cards
                    if !pf.stale_memories.is_empty() {
                        sheet_col = sheet_col.child(arcade::eyebrow(
                            palette,
                            Tone::Warning,
                            "STALE EVIDENCE-BACKED MEMORIES",
                            cx,
                        ));
                        for (idx, mem) in pf.stale_memories.iter().enumerate() {
                            sheet_col = sheet_col
                                .child(self.render_mobile_stale_memory(idx, mem, palette, cx));
                        }
                    }
                } else {
                    if !st.known_destinations.is_empty() {
                        sheet_col = sheet_col
                            .child(arcade::eyebrow(palette, Tone::Muted, "DESTINATION", cx))
                            .child(render_dest_row(&st.known_destinations, cx));
                    }
                    sheet_col = sheet_col.child(arcade::banner(
                        palette,
                        Tone::Accent,
                        "PREFLIGHT",
                        "Checking workspace snapshot, destination readiness, and memory freshness…",
                        cx,
                    ));
                }
                if let Some(msg) = st.last_memory_status.as_deref() {
                    sheet_col = sheet_col.child(
                        div()
                            .text_xs()
                            .text_color(rgb(palette.accent))
                            .child(msg.to_owned()),
                    );
                }
            }
        }

        if copied_feedback {
            sheet_col = sheet_col.child(arcade::banner(
                palette,
                Tone::Success,
                "COPIED",
                "Portable task bundle JSON copied to clipboard.",
                cx,
            ));
        }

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
                if copied_feedback {
                    "Copied bundle".to_owned()
                } else {
                    "Export bundle".to_owned()
                },
                export_json.is_some(),
            ),
        };

        let move_dest_id = active_destination.map(|d| d.id);
        let cta = button("mobile-portable-primary-cta", cta_label).w_full();
        let cta = if cta_enabled {
            arcade::primary_keycap(cta, palette)
        } else {
            arcade::disabled_keycap(cta, palette)
        };

        sheet_col = sheet_col.child(cta.disabled(!cta_enabled).on_click(cx.listener(
            move |app, _, _, cx| {
                if let Some(dest_id) = &move_dest_id {
                    arcade::haptics::trigger(arcade::haptics::Haptic::Success);
                    app.close_mobile_portable_task(cx);
                    if let Some(store) = app.store() {
                        if let Err(err) = store.start_replica_move(MoveSession {
                            thread: thread.clone(),
                            destination: dest_id.clone(),
                            operation: Uuid::new_v4().to_string(),
                            after_turn: running,
                        }) {
                            app.error = Some(err.to_string());
                        }
                    }
                    cx.notify();
                } else if let Some(json) = &export_json {
                    if crate::turn_review::write_clipboard(json) {
                        arcade::haptics::trigger(arcade::haptics::Haptic::Success);
                        if let Some(sh) = app.portable_task_sheet.as_mut() {
                            sh.copied_feedback = true;
                        }
                    } else {
                        app.error = Some("Could not copy the portable task bundle.".into());
                    }
                    cx.notify();
                }
            },
        )));

        Some(sheet_col.into_any_element())
    }
}
