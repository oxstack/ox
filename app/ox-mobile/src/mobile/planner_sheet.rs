//! Mobile Execution Planner sheet — optional pre-run routing across subscriptions,
//! API providers, paired fleet hosts, and `ox-memory` routing policies.
//!
//! Strictly adheres to `AGENTS.md` and `app/ox-mobile/DESIGN.md`:
//! - Optional ("Plan run…", never blocks direct Send).
//! - Zero silent billing changes: presets that switch billing show a high-visibility
//!   `BILLING CHANGE` badge, are never pre-selected silently, and require explicit selection
//!   plus tapping `Apply plan` (never auto-sends).
//! - Registered in `back.rs` (`Step::PlannerSheet`) + explicit >= 44pt `Close` button.
//! - At most ONE 48pt `arcade::primary_keycap` CTA (`Apply plan`).

use super::{Mobile, Screen, button, column};
use crate::{
    arcade::{self, Palette, Tone},
    mission_control_model::{
        MobilePlanApplication, default_safe_mobile_preset, plan_mobile_execution_application,
        truncate_mobile_draft_hint,
    },
};
use gpui::{
    AnyElement, Context, FontWeight, InteractiveElement as _, IntoElement, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, Window, div, px, relative, rgb,
};
use gpui_component::{
    ActiveTheme as _, Disableable as _, button::ButtonVariants as _, scroll::ScrollableElement as _,
};
use ox_desk_core::{
    actions::Action,
    planner::{ExecutionPlanRequest, PlanOption, PlanPreset, PrivacyBadge},
    store::{Connection, routes_thread::Choice},
};

pub(super) struct MobilePlannerSheet {
    pub(super) selected_preset: Option<PlanPreset>,
    pub(super) user_tapped_preset: bool,
}

fn privacy_pill(badge: PrivacyBadge) -> (Tone, &'static str) {
    match badge {
        PrivacyBadge::LocalOnly => (Tone::Success, "LOCAL ONLY"),
        PrivacyBadge::Private => (Tone::Accent, "PRIVATE"),
        PrivacyBadge::Standard => (Tone::Muted, "STANDARD"),
    }
}

impl Mobile {
    pub(super) fn can_open_execution_planner(&self) -> bool {
        let Some(store) = self.store() else {
            return false;
        };
        let owner = self.owner();
        store.state() == &Connection::Ready
            && store.supports_execution_planner_for(owner)
            && !owner.is_some_and(|id| store.in_terminal(id))
    }

    pub(super) fn open_mobile_planner(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_open_execution_planner() {
            return;
        }
        window.blur(cx);
        self.conversation_tools_open = false;
        self.session_actions.close();
        self.access_picker.close();
        self.close_mobile_portable_task(cx);
        self.planner_sheet = Some(MobilePlannerSheet {
            selected_preset: None,
            user_tapped_preset: false,
        });
        self.refresh_mobile_planner(cx);
    }

    pub(super) fn refresh_mobile_planner(&mut self, cx: &mut Context<Self>) {
        let thread = self.owner().map(str::to_owned);
        let draft_hint = self
            .store()
            .map(|s| s.draft(thread.as_deref()).to_owned())
            .and_then(|d| truncate_mobile_draft_hint(&d));
        if let Some(store) = self.store_mut()
            && let Err(err) =
                store.request_execution_plan(ExecutionPlanRequest { thread, draft_hint })
        {
            self.error = Some(err.to_string());
        }
        cx.notify();
    }

    pub(super) fn close_mobile_planner(&mut self, cx: &mut Context<Self>) {
        if self.planner_sheet.take().is_some() {
            if let Some(store) = self.store_mut() {
                store.clear_execution_plan();
            }
            cx.notify();
        }
    }

    fn apply_mobile_execution_plan(
        &mut self,
        option: PlanOption,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let owner = self.owner().map(str::to_owned);
        let current_route = self.scope.as_ref().map(|s| &s.route);
        let matched_pairing = self.resolve_paired_host_for_plan(&option);
        let decision = plan_mobile_execution_application(
            &option,
            owner.as_deref(),
            self.creating,
            current_route,
            matched_pairing,
        );
        self.close_mobile_planner(cx);

        match decision {
            MobilePlanApplication::OpenPortableTask { host_id } => {
                self.remote_plan_action = None;
                self.open_mobile_portable_task(host_id, window, cx);
            }
            MobilePlanApplication::RemoteDraft(action) => {
                self.error = None;
                self.notice = Some(action.notice.clone());
                self.remote_plan_action = Some(action);
            }
            MobilePlanApplication::SwitchLocalRoute(route) => {
                self.remote_plan_action = None;
                self.open_new_thread_on(route, window, cx);
            }
            MobilePlanApplication::SelectModel(model) => {
                self.remote_plan_action = None;
                if let Some(store) = self.store_mut() {
                    let _ = store.dispatch(Action::ModelOptions(owner, Choice::Model(model)));
                }
            }
            MobilePlanApplication::KeepCurrentRoute { notice } => {
                self.remote_plan_action = None;
                self.notice = Some(notice);
            }
        }
        cx.notify();
    }

    pub(super) fn mobile_planner_button(
        &self,
        cx: &mut Context<Self>,
    ) -> Option<gpui_component::button::Button> {
        if self.screen != Screen::Conversation || !self.can_open_execution_planner() {
            return None;
        }
        let open = self.planner_sheet.is_some();
        Some(
            button("mobile-plan-run", "Plan run…")
                .ghost()
                .min_h(px(arcade::TOUCH_TARGET))
                .on_click(cx.listener(move |app, _, window, cx| {
                    arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                    if open {
                        app.close_mobile_planner(cx);
                    } else {
                        app.open_mobile_planner(window, cx);
                    }
                })),
        )
    }

    pub(super) fn mobile_planner_sheet_card(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.screen != Screen::Conversation {
            return None;
        }
        let sheet = self.planner_sheet.as_ref()?;
        let palette = Palette::get(cx);
        let state = self.store().and_then(|s| s.execution_plan_state()).cloned();

        let selected_preset = sheet.selected_preset.or_else(|| {
            state
                .as_ref()
                .and_then(|s| s.plan.as_ref())
                .and_then(default_safe_mobile_preset)
        });
        let user_tapped = sheet.user_tapped_preset;
        let loading = state.as_ref().is_some_and(|s| s.loading);

        let mut sheet_col = arcade::card(palette)
            .id("mobile-planner-sheet")
            .min_h_0()
            .max_h(relative(0.62))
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
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(arcade::section_rule(palette, "EXECUTION PLANNER", cx)),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .child(
                                button("mobile-planner-refresh", "Refresh")
                                    .min_h(px(arcade::TOUCH_TARGET))
                                    .disabled(loading)
                                    .on_click(cx.listener(|app, _, _, cx| {
                                        arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                                        app.refresh_mobile_planner(cx);
                                    })),
                            )
                            .child(
                                button("mobile-planner-close", "Close")
                                    .min_h(px(arcade::TOUCH_TARGET))
                                    .on_click(cx.listener(|app, _, _, cx| {
                                        arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                                        app.close_mobile_planner(cx);
                                    })),
                            ),
                    ),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(palette.muted))
                    .child("Compare routes, remaining quota, host load, and routing policies. Direct Send stays unchanged."),
            );

        let mut selected_option: Option<PlanOption> = None;

        match state {
            None => {
                sheet_col = sheet_col.child(arcade::banner(
                    palette,
                    Tone::Accent,
                    "PLANNING",
                    "Building execution plan…",
                    cx,
                ));
            }
            Some(ref st) if st.loading && st.plan.is_none() => {
                sheet_col = sheet_col.child(arcade::banner(
                    palette,
                    Tone::Accent,
                    "PLANNING",
                    "Inspecting routes, quota headroom, host load, and policies…",
                    cx,
                ));
            }
            Some(ref st) if st.error.is_some() => {
                sheet_col = sheet_col.child(arcade::banner(
                    palette,
                    Tone::Error,
                    "PLANNER ERROR",
                    st.error.clone().unwrap_or_default(),
                    cx,
                ));
            }
            Some(ref st) => {
                if let Some(plan) = &st.plan {
                    let mut list = column().gap(px(8.));
                    for (idx, opt) in plan.options.iter().enumerate() {
                        let preset = opt.preset;
                        let is_selected = selected_preset == Some(preset);
                        if is_selected {
                            selected_option = Some(opt.clone());
                        }
                        let (priv_tone, priv_label) = privacy_pill(opt.privacy_badge);
                        let route_line = format!("{} · {}", opt.route.label(), opt.host);

                        let mut badges = div().flex().flex_wrap().items_center().gap(px(6.));
                        if opt.billing_changes_from_current {
                            badges = badges.child(arcade::status_pill(
                                palette,
                                Tone::Warning,
                                "BILLING CHANGE",
                                cx,
                            ));
                        }
                        badges =
                            badges.child(arcade::status_pill(palette, priv_tone, priv_label, cx));
                        if let Some(pct) = opt.quota_remaining_pct {
                            let q_tone = if pct <= 20 {
                                Tone::Warning
                            } else if pct >= 50 {
                                Tone::Success
                            } else {
                                Tone::Muted
                            };
                            badges = badges.child(arcade::status_pill(
                                palette,
                                q_tone,
                                format!("{pct}% QUOTA"),
                                cx,
                            ));
                        }

                        let mut detail_parts =
                            vec![opt.billing_label.clone(), opt.host_load_label.clone()];
                        detail_parts.extend(opt.tradeoff_badges.iter().cloned());

                        let card =
                            arcade::tappable_card(("mobile-plan-opt", idx), palette, is_selected)
                                .gap(px(6.))
                                .on_click(cx.listener(move |app, _, _, cx| {
                                    arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                                    if let Some(sh) = app.planner_sheet.as_mut() {
                                        sh.selected_preset = Some(preset);
                                        sh.user_tapped_preset = true;
                                    }
                                    cx.notify();
                                }))
                                .child(
                                    div()
                                        .flex()
                                        .flex_wrap()
                                        .items_center()
                                        .justify_between()
                                        .gap(px(8.))
                                        .min_w_0()
                                        .child(
                                            div()
                                                .flex()
                                                .items_center()
                                                .gap(px(8.))
                                                .min_w_0()
                                                .child(arcade::choice_mark(
                                                    palette,
                                                    is_selected,
                                                    false,
                                                ))
                                                .child(
                                                    div()
                                                        .min_w_0()
                                                        .truncate()
                                                        .font_weight(FontWeight::SEMIBOLD)
                                                        .text_color(rgb(palette.fg))
                                                        .child(preset.title()),
                                                ),
                                        )
                                        .child(badges),
                                )
                                .child(
                                    div()
                                        .min_w_0()
                                        .truncate()
                                        .font_family(cx.theme().mono_font_family.clone())
                                        .text_xs()
                                        .text_color(rgb(palette.fg))
                                        .child(route_line),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(rgb(palette.muted))
                                        .child(detail_parts.join(" · ")),
                                )
                                .children(opt.policy_matches.iter().map(|pol| {
                                    div()
                                        .text_xs()
                                        .text_color(rgb(palette.accent))
                                        .child(format!("Policy: {pol}"))
                                }))
                                .children(opt.warnings.iter().map(|w| {
                                    div()
                                        .text_xs()
                                        .text_color(rgb(palette.warning))
                                        .child(format!("! {w}"))
                                }));
                        list = list.child(card);
                    }

                    for item in &plan.unavailable {
                        list = list.child(
                            arcade::card(palette)
                                .gap(px(4.))
                                .child(
                                    div()
                                        .text_xs()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(rgb(palette.muted))
                                        .child(format!("{} (Unavailable)", item.preset.title())),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(rgb(palette.muted))
                                        .child(item.reason.clone()),
                                ),
                        );
                    }
                    sheet_col = sheet_col.child(list);
                }
            }
        }

        let requires_explicit_tap = selected_option
            .as_ref()
            .is_some_and(|opt| opt.billing_changes_from_current && !user_tapped);
        let can_apply = selected_option.is_some() && !requires_explicit_tap;
        let note_text = match &selected_option {
            Some(opt) if opt.billing_changes_from_current => {
                if requires_explicit_tap {
                    "Tap a Billing change preset explicitly to confirm switching billing."
                        .to_owned()
                } else {
                    format!(
                        "Billing change: switches to {}. Will not auto-send.",
                        opt.billing_label
                    )
                }
            }
            Some(_) => "Updates target route without sending.".to_owned(),
            None => "Select an execution preset above.".to_owned(),
        };
        let note_color = if selected_option
            .as_ref()
            .is_some_and(|o| o.billing_changes_from_current)
        {
            palette.warning
        } else {
            palette.muted
        };
        let apply_opt = selected_option;
        let cta_btn = button("mobile-planner-apply", "Apply plan").w_full();
        let cta_btn = if can_apply {
            arcade::primary_keycap(cta_btn, palette)
        } else {
            arcade::disabled_keycap(cta_btn, palette)
        };

        sheet_col = sheet_col
            .child(div().text_xs().text_color(rgb(note_color)).child(note_text))
            .child(cta_btn.disabled(!can_apply).on_click(cx.listener(
                move |app, _, window, cx| {
                    if let Some(opt) = apply_opt.clone() {
                        arcade::haptics::trigger(arcade::haptics::Haptic::Success);
                        app.apply_mobile_execution_plan(opt, window, cx);
                    }
                },
            )));

        Some(sheet_col.into_any_element())
    }
}
