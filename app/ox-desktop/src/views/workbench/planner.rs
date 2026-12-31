//! ★ The Execution Planner — optional pre-run routing sheet uniting gateway routes,
//! subscription quota windows, host hardware/load inventory, and `ox-memory` routing policies.
//!
//! Invariants (`AGENTS.md` & `docs/design-system.md`):
//! - Strictly optional: never blocks default direct Send.
//! - Zero silent billing changes: presets that switch billing carry a high-visibility
//!   `BILLING CHANGE` badge, are never pre-selected silently, and require explicit selection
//!   plus clicking `Apply plan` (which updates the target route without auto-sending).
//! - OX Arcade tokens only (`Palette::get(cx)`, `crate::kit`), zero raw hex colors, and at
//!   most ONE primary key-cap CTA (`Apply plan`).

use super::Workbench;
use crate::{
    appearance::{LABEL_FONT, Palette, Step},
    kit::{
        CONTROL_RADIUS, OVERLAY_RADIUS, SPACE_M, SPACE_S, SPACE_XS, button, col, micro_label, row,
        small, status_badge, toolbar_button,
    },
};
use gpui::{prelude::FluentBuilder, *};
use gpui_component::scroll::ScrollableElement;
use ox_desk_core::{
    actions::Action as DeskAction,
    planner::{
        ExecutionPlan, ExecutionPlanRequest, MAX_DRAFT_HINT_BYTES, PlanOption, PlanPreset,
        PrivacyBadge,
    },
    store::{Connection, routes_thread::Choice},
};

pub(super) struct PlannerSheet {
    pub selected_preset: Option<PlanPreset>,
    pub user_clicked_preset: bool,
}

pub(super) fn truncate_draft_hint(draft: &str) -> Option<String> {
    let trimmed = draft.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.len() <= MAX_DRAFT_HINT_BYTES {
        return Some(trimmed.to_owned());
    }
    let mut end = MAX_DRAFT_HINT_BYTES;
    while end > 0 && !trimmed.is_char_boundary(end) {
        end -= 1;
    }
    Some(trimmed[..end].to_owned())
}

/// Default initial preset selection when opening the Execution Planner:
/// always picks the option that preserves current billing so opening the sheet
/// NEVER pre-selects a billing change without an explicit user click.
pub(super) fn default_safe_preset(plan: &ExecutionPlan) -> Option<PlanPreset> {
    plan.options
        .iter()
        .find(|opt| !opt.billing_changes_from_current && !opt.remote_host)
        .or_else(|| {
            plan.options
                .iter()
                .find(|opt| !opt.billing_changes_from_current)
        })
        .or_else(|| plan.options.first())
        .map(|opt| opt.preset)
}

fn privacy_tone(p: Palette, badge: PrivacyBadge) -> (u32, &'static str) {
    match badge {
        PrivacyBadge::LocalOnly => (p.success, "LOCAL ONLY"),
        PrivacyBadge::Private => (p.accent, "PRIVATE"),
        PrivacyBadge::Standard => (p.muted, "STANDARD"),
    }
}

fn telemetry_pill(p: Palette, text: impl Into<SharedString>, color: u32) -> Div {
    div()
        .px(px(SPACE_S))
        .py(px(2.))
        .rounded(px(CONTROL_RADIUS))
        .border_1()
        .border_color(rgb(p.line))
        .bg(rgb(p.panel))
        .font_family(LABEL_FONT)
        .text_size(p.text(Step::Label))
        .text_color(rgb(color))
        .child(text.into())
}

impl Workbench {
    pub(in crate::views) fn plan_run_button(
        &self,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> Option<gpui_component::button::Button> {
        let store = self.store.as_ref()?;
        let thread = store.selected();
        if store.state() != &Connection::Ready
            || !store.supports_execution_planner_for(thread)
            || thread.is_some_and(|id| store.in_terminal(id))
        {
            return None;
        }
        let open = self.planner_sheet.is_some();
        let btn = toolbar_button(
            p,
            "plan-run",
            "Plan run…",
            true,
            cx.listener(|s, _, _, cx| {
                if s.planner_sheet.is_some() {
                    s.close_execution_planner(cx);
                } else {
                    s.open_execution_planner(cx);
                }
            }),
        )
        .tooltip("Compare routes, quota headroom, host load, and routing policies");
        Some(if open {
            btn.bg(rgb(p.raised)).text_color(rgb(p.fg))
        } else {
            btn
        })
    }

    pub(super) fn open_execution_planner(&mut self, cx: &mut Context<Self>) {
        self.close_launch(cx);
        self.move_picker = None;
        self.close_portable_task(cx);
        self.planner_sheet = Some(PlannerSheet {
            selected_preset: None,
            user_clicked_preset: false,
        });
        self.refresh_execution_planner(cx);
    }

    pub(super) fn refresh_execution_planner(&mut self, cx: &mut Context<Self>) {
        let Some(store) = self.store.as_mut() else {
            return;
        };
        let thread = store.selected().map(str::to_owned);
        let draft_hint = truncate_draft_hint(store.draft(thread.as_deref()));
        if let Err(err) = store.request_execution_plan(ExecutionPlanRequest { thread, draft_hint })
        {
            self.launch_error = Some(err.to_string());
        }
        cx.notify();
    }

    pub(super) fn close_execution_planner(&mut self, cx: &mut Context<Self>) {
        self.planner_sheet = None;
        if let Some(store) = self.store.as_mut() {
            store.clear_execution_plan();
        }
        cx.notify();
    }

    fn apply_execution_plan(&mut self, option: PlanOption, cx: &mut Context<Self>) {
        let owner = self
            .store
            .as_ref()
            .and_then(|s| s.selected())
            .map(str::to_owned);
        let active_thread_route = owner
            .as_deref()
            .and_then(|thread| self.store.as_ref().map(|s| s.thread_route(Some(thread))));

        // Remote fleet host target: open Continue Elsewhere preflight (for an active thread
        // whose route matches `option.route`) or surface clear guidance without silently auto-sending.
        if option.remote_host {
            self.close_execution_planner(cx);
            if let Some(ref thread_route) = active_thread_route {
                if &option.route == thread_route {
                    self.open_portable_task(option.host_id.clone(), cx);
                    self.launch_notice = Some(format!(
                        "Selected {} on {}. Review destination preflight below to continue there.",
                        option.preset.title(),
                        option.host
                    ));
                } else {
                    self.launch_notice = Some(format!(
                        "{} on {} uses {}, while this session uses {} and cannot change routes mid-thread. Open {} from the sidebar to start a new session on {}.",
                        option.preset.title(),
                        option.host,
                        option.route.label(),
                        thread_route.label(),
                        option.host,
                        option.route.label()
                    ));
                }
            } else {
                self.launch_notice = Some(format!(
                    "Selected {} on {} ({}). Open that host from the sidebar or start a worker to run remotely.",
                    option.preset.title(),
                    option.host,
                    option.route.label()
                ));
            }
            cx.notify();
            return;
        }

        self.close_execution_planner(cx);
        let route_changed = option.route != self.route;
        if route_changed {
            cx.emit(crate::views::route_chip::NewModelRoute(
                option.route.clone(),
            ));
        } else if let Some(model) = option.model.as_ref().filter(|m| !m.trim().is_empty()) {
            let current_model = self
                .store
                .as_ref()
                .map(|s| s.options(owner.as_deref()).model)
                .unwrap_or_default();
            if &current_model != model {
                self.action(
                    cx,
                    DeskAction::ModelOptions(owner, Choice::Model(model.clone())),
                );
            }
        }
        self.launch_notice = Some(format!(
            "Applied {} ({}). Review your prompt and press Send when ready.",
            option.preset.title(),
            option.route.label()
        ));
        cx.notify();
    }

    pub(super) fn execution_planner_sheet(
        &mut self,
        max_height: Pixels,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        self.planner_sheet.as_ref()?;
        let p = Palette::get(cx);
        let state = self
            .store
            .as_ref()
            .and_then(|s| s.execution_plan_state())
            .cloned();

        if let Some(plan) = state.as_ref().and_then(|s| s.plan.as_ref())
            && let Some(sheet) = self.planner_sheet.as_mut()
            && sheet.selected_preset.is_none()
        {
            sheet.selected_preset = default_safe_preset(plan);
        }

        let selected_preset = self.planner_sheet.as_ref().and_then(|s| s.selected_preset);
        let user_clicked = self
            .planner_sheet
            .as_ref()
            .is_some_and(|s| s.user_clicked_preset);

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
                    .child(micro_label(p, "EXECUTION PLANNER"))
                    .child(
                        div()
                            .text_size(p.text(Step::Title))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(p.fg))
                            .child("Plan this run"),
                    )
                    .child(small(
                        p,
                        "Optional pre-run routing across subscriptions, API providers, paired fleet hosts, and local policies.",
                    )),
            )
            .child(
                row()
                    .flex_shrink_0()
                    .gap(px(SPACE_XS))
                    .child(toolbar_button(
                        p,
                        "planner-refresh",
                        "Refresh",
                        !state.as_ref().is_some_and(|s| s.loading),
                        cx.listener(|s, _, _, cx| s.refresh_execution_planner(cx)),
                    ))
                    .child(toolbar_button(
                        p,
                        "planner-close",
                        "Close",
                        true,
                        cx.listener(|s, _, _, cx| s.close_execution_planner(cx)),
                    )),
            );

        let mut body = col().w_full().gap(px(SPACE_S));
        let mut selected_option: Option<PlanOption> = None;

        match state {
            None => {
                body = body.child(small(p, "Building execution plan…"));
            }
            Some(ref st) if st.loading && st.plan.is_none() => {
                body = body.child(small(
                    p,
                    "Inspecting routes, quota windows, host load, and routing policies…",
                ));
            }
            Some(ref st) if st.error.is_some() => {
                let msg = st.error.clone().unwrap_or_default();
                body = body.child(crate::kit::banner_tone(p, "planner-error", p.error, msg));
            }
            Some(ref st) => {
                if let Some(plan) = &st.plan {
                    for (idx, opt) in plan.options.iter().enumerate() {
                        let preset = opt.preset;
                        let is_selected = selected_preset == Some(preset);
                        if is_selected {
                            selected_option = Some(opt.clone());
                        }
                        let (privacy_color, privacy_label) = privacy_tone(p, opt.privacy_badge);
                        let model_text = opt
                            .model
                            .as_deref()
                            .filter(|m| !m.is_empty())
                            .map(|m| format!(" · {}", ox_desk_core::slash::readable_model(m)))
                            .unwrap_or_default();
                        let route_line =
                            format!("{}{} · {}", opt.route.label(), model_text, opt.host);
                        let probe_id: ElementId = ("planner-preset", idx).into();
                        let probe_label: SharedString =
                            format!("{} — {}", preset.title(), route_line).into();

                        let mut pills = row().flex_wrap().gap(px(SPACE_XS));
                        pills = pills.child(telemetry_pill(p, opt.billing_label.clone(), p.fg));
                        if let Some(pct) = opt.quota_remaining_pct {
                            let q_color = if pct <= 20 {
                                p.warning
                            } else if pct >= 50 {
                                p.success
                            } else {
                                p.muted
                            };
                            pills = pills.child(telemetry_pill(
                                p,
                                format!("{pct}% quota left"),
                                q_color,
                            ));
                        }
                        pills =
                            pills.child(telemetry_pill(p, opt.host_load_label.clone(), p.muted));
                        for badge in &opt.tradeoff_badges {
                            pills = pills.child(telemetry_pill(p, badge.clone(), p.muted));
                        }

                        let card = col()
                            .id(probe_id.clone())
                            .w_full()
                            .min_w_0()
                            .cursor_pointer()
                            .p(px(SPACE_M))
                            .gap(px(SPACE_XS))
                            .rounded(px(CONTROL_RADIUS))
                            .border_1()
                            .border_color(rgb(if is_selected { p.accent } else { p.line }))
                            .bg(rgb(if is_selected { p.raised } else { p.bg }))
                            .hover(|s| s.bg(rgb(if is_selected { p.raised } else { p.hover })))
                            .on_click(cx.listener(move |s, _, _, cx| {
                                if let Some(sheet) = s.planner_sheet.as_mut() {
                                    sheet.selected_preset = Some(preset);
                                    sheet.user_clicked_preset = true;
                                }
                                cx.notify();
                            }))
                            .child(
                                row()
                                    .flex_wrap()
                                    .items_center()
                                    .justify_between()
                                    .gap(px(SPACE_S))
                                    .child(
                                        col()
                                            .flex_1()
                                            .min_w_0()
                                            .child(
                                                div()
                                                    .text_size(p.text(Step::Ui))
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(rgb(p.fg))
                                                    .child(preset.title()),
                                            )
                                            .child(small(p, route_line).min_w_0().truncate()),
                                    )
                                    .child(
                                        row()
                                            .flex_wrap()
                                            .items_center()
                                            .gap(px(SPACE_XS))
                                            .when(opt.billing_changes_from_current, |r| {
                                                r.child(status_badge(
                                                    p,
                                                    p.warning,
                                                    "BILLING CHANGE",
                                                ))
                                            })
                                            .child(status_badge(p, privacy_color, privacy_label)),
                                    ),
                            )
                            .child(small(p, preset.subtitle()))
                            .child(pills)
                            .children(opt.policy_matches.iter().map(|pol| {
                                div()
                                    .text_size(p.text(Step::Meta))
                                    .text_color(rgb(p.accent))
                                    .child(format!("Routing policy: {pol}"))
                            }))
                            .children(opt.warnings.iter().map(|warn| {
                                div()
                                    .text_size(p.text(Step::Meta))
                                    .text_color(rgb(p.warning))
                                    .child(format!("! {warn}"))
                            }));

                        body = body.child(crate::platform::layout_probe::mark_element(
                            card,
                            &probe_id,
                            &probe_label,
                            true,
                        ));
                    }

                    if !plan.unavailable.is_empty() {
                        let mut unavail_col = col().gap(px(SPACE_XS)).pt(px(SPACE_XS));
                        unavail_col =
                            unavail_col.child(micro_label(p, "UNAVAILABLE ON THIS SETUP"));
                        for item in &plan.unavailable {
                            unavail_col = unavail_col.child(
                                row()
                                    .flex_wrap()
                                    .justify_between()
                                    .gap(px(SPACE_S))
                                    .px(px(SPACE_S))
                                    .py(px(SPACE_XS))
                                    .rounded(px(CONTROL_RADIUS))
                                    .border_1()
                                    .border_color(rgb(p.line))
                                    .bg(rgb(p.bg))
                                    .child(
                                        div()
                                            .text_size(p.text(Step::Meta))
                                            .text_color(rgb(p.muted))
                                            .child(item.preset.title()),
                                    )
                                    .child(small(p, item.reason.clone())),
                            );
                        }
                        body = body.child(unavail_col);
                    }
                }
            }
        }

        // Require explicit selection click when switching billing!
        let requires_explicit_click = selected_option
            .as_ref()
            .is_some_and(|opt| opt.billing_changes_from_current && !user_clicked);
        let can_apply = selected_option.is_some() && !requires_explicit_click;
        let footer_note = match &selected_option {
            Some(opt) if opt.billing_changes_from_current => {
                if requires_explicit_click {
                    "Click a Billing change preset explicitly to confirm switching billing."
                        .to_owned()
                } else {
                    format!(
                        "Billing change: switches to {}. Composer will not auto-send.",
                        opt.billing_label
                    )
                }
            }
            Some(_) => "Updates target route without sending.".to_owned(),
            None => "Select an execution plan above.".to_owned(),
        };
        let note_color = if selected_option
            .as_ref()
            .is_some_and(|o| o.billing_changes_from_current)
        {
            p.warning
        } else {
            p.muted
        };
        let apply_opt = selected_option;

        let footer = row()
            .flex_wrap()
            .flex_shrink_0()
            .items_center()
            .justify_between()
            .gap(px(SPACE_S))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_size(p.text(Step::Meta))
                    .text_color(rgb(note_color))
                    .child(footer_note),
            )
            .child(
                row()
                    .flex_shrink_0()
                    .gap(px(SPACE_S))
                    .child(toolbar_button(
                        p,
                        "planner-cancel",
                        "Cancel",
                        true,
                        cx.listener(|s, _, _, cx| s.close_execution_planner(cx)),
                    ))
                    .child(button(
                        p,
                        "planner-apply",
                        "Apply plan",
                        true,
                        can_apply,
                        cx.listener(move |s, _, _, cx| {
                            if let Some(opt) = apply_opt.clone() {
                                s.apply_execution_plan(opt, cx);
                            }
                        }),
                    )),
            );

        Some(
            col()
                .id("execution-planner-sheet")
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
                        s.close_execution_planner(cx);
                        cx.stop_propagation();
                    }
                }))
                .child(header)
                .child(
                    div()
                        .id("execution-planner-options")
                        .min_h_0()
                        .overflow_y_scrollbar()
                        .child(body),
                )
                .child(footer)
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::{default_safe_preset, truncate_draft_hint};
    use ox_desk_core::{
        planner::{ExecutionPlan, MAX_DRAFT_HINT_BYTES, PlanOption, PlanPreset, PrivacyBadge},
        runtime::Route,
    };

    fn sample_option(preset: PlanPreset, billing_changes: bool, remote: bool) -> PlanOption {
        PlanOption {
            preset,
            route: Route::CODEX_SUBSCRIPTION,
            model: None,
            host: "this computer".into(),
            host_id: None,
            remote_host: remote,
            billing_label: "Claude subscription".into(),
            quota_remaining_pct: Some(74),
            quota_reset_at: None,
            host_load_label: "Local · idle".into(),
            privacy_badge: PrivacyBadge::Private,
            tradeoff_badges: vec![],
            policy_matches: vec![],
            billing_changes_from_current: billing_changes,
            warnings: vec![],
        }
    }

    #[test]
    fn default_safe_preset_never_silently_selects_billing_change_when_current_exists() {
        let plan = ExecutionPlan {
            current_route: Route::CODEX_SUBSCRIPTION,
            current_model: None,
            current_host: "this computer".into(),
            generated_at: 1,
            options: vec![
                sample_option(PlanPreset::FastApi, true, false),
                sample_option(PlanPreset::CurrentSubscription, false, false),
            ],
            unavailable: vec![],
        };
        assert_eq!(
            default_safe_preset(&plan),
            Some(PlanPreset::CurrentSubscription)
        );
    }

    #[test]
    fn truncate_draft_hint_preserves_utf8_boundaries() {
        assert_eq!(truncate_draft_hint("   "), None);
        let text = "é".repeat(MAX_DRAFT_HINT_BYTES);
        let truncated = truncate_draft_hint(&text).unwrap();
        assert!(truncated.len() <= MAX_DRAFT_HINT_BYTES);
        assert!(truncated.is_char_boundary(truncated.len()));
    }
}
