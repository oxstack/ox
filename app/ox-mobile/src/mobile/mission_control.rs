//! Mobile Mission Control (Decision-First Home) & Live Activity fleet summary integration.
//!
//! Strictly adheres to `app/ox-mobile/DESIGN.md`:
//! - >= 44pt touch targets (`arcade::TOUCH_TARGET`), `.min_w_0().truncate()`, `.flex_wrap()`.
//! - Mandatory Lead & Worker hierarchy (`session_tree`): lead identity preserved, nested
//!   worker disclosures (`>` / `v`) under each lead card, waiting children foldable under
//!   expanded waiting leads, and unresolved/parentless workers grouped under `Other workers`.
//! - ASCII / pixel glyphs only (zero `⇤`/`↵`/`⌫`/`▸`).
//! - Zero raw hex literals (`Palette::get(cx)`), zero JNI in render/layout/paint.

use super::{Mobile, button, column, scroll};
use crate::{
    arcade::{self, Palette, Tone},
    mission_control_model::{
        MissionHostSource, MissionSnapshot, MissionTarget, MobileNeedsYouCard, MobileReadyCard,
        MobileWorkerRow, MobileWorkerState, MobileWorkingCard, PendingTurnReview,
        TurnReviewResolution, ascii_worker_disclosure_label, build_mission_snapshot_with_hierarchy,
        compact_elapsed_label,
    },
};
use gpui::{
    AnyElement, App, Context, Div, Entity, FontWeight, InteractiveElement as _, IntoElement,
    ParentElement as _, Stateful, StatefulInteractiveElement as _, Styled as _, Window, div,
    prelude::FluentBuilder as _, px, rgb,
};
use gpui_component::{
    ActiveTheme as _, Disableable as _, Selectable as _, button::ButtonVariants as _,
};
use ox_desk_core::mission_control::NeedsYouKind;

fn now_unix_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

fn needs_you_badge(kind: NeedsYouKind) -> (Tone, &'static str) {
    match kind {
        NeedsYouKind::Approval => (Tone::Warning, "APPROVAL"),
        NeedsYouKind::Question => (Tone::Warning, "QUESTION"),
        NeedsYouKind::QuotaReset => (Tone::Accent, "QUOTA RESET"),
        NeedsYouKind::BlockedTerminal => (Tone::Warning, "TERMINAL"),
    }
}

impl Mobile {
    pub(super) fn mission_control_enabled(&self) -> bool {
        self.overview.prefs.mission_control()
    }

    pub(super) fn set_mission_control_enabled(&mut self, enabled: bool, cx: &mut Context<Self>) {
        if self.overview.prefs.mission_control() == enabled {
            return;
        }
        self.overview.prefs.set_mission_control(enabled);
        self.save_all_hosts_preferences();
        self.reveal_home_header();
        cx.notify();
    }

    /// Build the live Mission Control snapshot across the active host (and included
    /// paired hosts when Home's All hosts scope is active), preserving lead+worker
    /// session families across live and saved rows.
    pub(super) fn current_mission_snapshot(&self, now_secs: i64) -> MissionSnapshot {
        let mut sources = Vec::new();
        if self.catalog.is_ready() {
            sources.push(MissionHostSource {
                pairing: None,
                host_name: self.home_host_name().to_owned(),
                live: self.catalog.live_sessions(),
                saved_history: self.projects_ui.history(),
            });
        }
        if self.all_hosts_selected() {
            sources.extend(self.peer_mission_sources());
        }
        build_mission_snapshot_with_hierarchy(sources, &self.mission_folds, now_secs)
    }

    /// Aggregate fleet counts passed to iOS Live Activity so Lock Screen & Dynamic Island
    /// show `3 working · 1 needs you · 2 ready` when multiple sessions/workers are active.
    #[cfg(all(target_os = "ios", feature = "live-activity"))]
    pub(super) fn live_activity_fleet_summary(&self) -> crate::live_activity::FleetSummary {
        let snap = self.current_mission_snapshot(now_unix_secs());
        crate::live_activity::FleetSummary {
            working_count: snap.counts.working as u32,
            needs_you_count: snap.counts.needs_you as u32,
            ready_count: snap.counts.ready_for_review as u32,
        }
    }

    fn jump_to_mission_target(
        &mut self,
        target: MissionTarget,
        open_review: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy || self.catalog.pending().is_some() {
            return;
        }
        if open_review {
            let transcript_ready = target.pairing.is_none()
                && self.scope.as_ref() == Some(&target.scope)
                && self.owner() == Some(target.thread.as_str())
                && self
                    .store()
                    .and_then(|s| s.transcript(&target.thread))
                    .is_some_and(|t| t.is_ready() && !t.is_loading());
            if transcript_ready {
                self.pending_turn_review = None;
                self.open_catalog_row(target.scope, target.thread.clone(), window, cx);
                let latest_turn = self
                    .store()
                    .and_then(|s| s.transcript(&target.thread))
                    .and_then(|t| {
                        t.reviews
                            .content_turns()
                            .next()
                            .map(|(_, id, _)| id.to_owned())
                            .or_else(|| t.last_finished().map(str::to_owned))
                    });
                if let Some(binding) = self.turn_review_binding(latest_turn.as_deref()) {
                    self.open_turn_review(&binding, window, cx);
                }
                return;
            }
            let desired_pairing = target.pairing.clone().or_else(|| self.pairing.clone());
            self.pending_turn_review = Some(PendingTurnReview {
                pairing: desired_pairing,
                scope: target.scope.clone(),
                thread: target.thread.clone(),
            });
        } else {
            self.pending_turn_review = None;
        }

        if let Some(pairing) = target.pairing {
            self.open_overview_row(pairing, target.scope, target.thread, window, cx);
            return;
        }
        self.open_catalog_row(target.scope, target.thread, window, cx);
    }

    /// Complete a pending `Turn review` jump once the target local or paired-host
    /// conversation has finished opening and loading its transcript.
    pub(super) fn try_fulfill_pending_turn_review(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(pending) = self.pending_turn_review.clone() else {
            return;
        };
        let owner = self.owner();
        let (transcript_ready, transcript_loading, latest_turn) = owner
            .and_then(|id| self.store()?.transcript(id))
            .map_or((false, true, None), |t| {
                let turn = t
                    .reviews
                    .content_turns()
                    .next()
                    .map(|(_, id, _)| id.to_owned())
                    .or_else(|| t.last_finished().map(str::to_owned));
                (t.is_ready(), t.is_loading(), turn)
            });
        let nav_in_flight = self.busy || self.navigation_locked || self.catalog.pending().is_some();

        match pending.resolve(
            self.pairing.as_deref(),
            self.scope.as_ref(),
            owner,
            nav_in_flight,
            transcript_ready,
            transcript_loading,
        ) {
            TurnReviewResolution::Wait => {}
            TurnReviewResolution::Cancel => {
                self.pending_turn_review = None;
            }
            TurnReviewResolution::OpenReview => {
                self.pending_turn_review = None;
                if let Some(binding) = self.turn_review_binding(latest_turn.as_deref()) {
                    self.open_turn_review(&binding, window, cx);
                }
            }
        }
    }

    /// Compact Mission Control status strip (`N working · M need you · K ready for review`)
    /// and opt-in `Standard` / `Mission Control` mode toggle shown at the top of Mobile Home.
    pub(super) fn home_mission_bar(
        &self,
        entity: &Entity<Self>,
        window: &Window,
        cx: &App,
    ) -> Stateful<Div> {
        let palette = Palette::get(cx);
        let snap = self.current_mission_snapshot(now_unix_secs());
        let status_line = snap.counts.home_status_line();
        let active = self.mission_control_enabled();
        let tone = if snap.counts.needs_you > 0 {
            Tone::Warning
        } else if snap.counts.working > 0 {
            Tone::Success
        } else if snap.counts.ready_for_review > 0 {
            Tone::Accent
        } else {
            Tone::Muted
        };

        arcade::card(palette)
            .id("mobile-mission-control-bar")
            .gap(px(8.))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .min_w_0()
                    .child(arcade::eyebrow(palette, tone, "MISSION CONTROL", cx))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .font_family(cx.theme().mono_font_family.clone())
                            .text_xs()
                            .text_color(rgb(palette.fg))
                            .child(status_line),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        button("home-mode-standard", "Standard")
                            .flex_1()
                            .min_h(px(arcade::TOUCH_TARGET))
                            .selected(!active)
                            .toggled(!active)
                            .on_click(window.listener_for(entity, |app, _, _, cx| {
                                arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                                app.set_mission_control_enabled(false, cx);
                            })),
                    )
                    .child(
                        button("home-mode-mission-control", "Mission Control")
                            .flex_1()
                            .min_h(px(arcade::TOUCH_TARGET))
                            .selected(active)
                            .toggled(active)
                            .on_click(window.listener_for(entity, |app, _, _, cx| {
                                arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                                app.set_mission_control_enabled(true, cx);
                            })),
                    ),
            )
    }

    /// Decision-First Home screen surfacing actionable `Needs you`, `Ready for review`,
    /// `Working` lead families, and unresolved `Other workers` with 1-tap jumps.
    pub(super) fn mission_control_screen(
        &self,
        entity: &Entity<Self>,
        window: &Window,
        cx: &App,
    ) -> AnyElement {
        let palette = Palette::get(cx);
        let now = now_unix_secs();
        let snap = self.current_mission_snapshot(now);
        let disabled = self.busy || self.catalog.pending().is_some();

        let mut view = scroll("mission-control")
            .children(self.home_scene(entity, window, cx))
            .children(self.home_tools(entity, window, cx))
            .child(self.catalog.search_bar(entity, window, cx))
            .child(self.home_mission_bar(entity, window, cx));

        if snap.counts.total_active_or_actionable() == 0 && snap.other_workers.is_empty() {
            view = view.child(
                arcade::card(palette)
                    .gap(px(6.))
                    .child(arcade::eyebrow(palette, Tone::Muted, "ALL QUIET", cx))
                    .child(
                        div()
                            .text_sm()
                            .text_color(rgb(palette.muted))
                            .child("No pending approvals, completed turns waiting for review, or running sessions right now."),
                    ),
            );
            return view.into_any_element();
        }

        let other_workers_header =
            (!snap.other_workers.is_empty()).then(|| snap.other_workers_header());
        let other_workers_open = snap.other_workers_open;
        let other_workers = snap.other_workers;

        // 1. NEEDS YOU
        if !snap.needs_you.is_empty() {
            view = view.child(arcade::section_rule(
                palette,
                format!("NEEDS YOU · {}", snap.needs_you.len()),
                cx,
            ));
            for (idx, item) in snap.needs_you.into_iter().enumerate() {
                view =
                    view.child(self.render_needs_you_card(
                        idx, item, now, disabled, palette, entity, window, cx,
                    ));
            }
        }

        // 2. READY FOR REVIEW
        if !snap.ready.is_empty() {
            view = view.child(arcade::section_rule(
                palette,
                format!("READY FOR REVIEW · {}", snap.ready.len()),
                cx,
            ));
            for (idx, item) in snap.ready.into_iter().enumerate() {
                view = view.child(
                    self.render_ready_card(idx, item, now, disabled, palette, entity, window, cx),
                );
            }
        }

        // 3. WORKING
        if !snap.working.is_empty() {
            view = view.child(arcade::section_rule(
                palette,
                format!("WORKING · {}", snap.working.len()),
                cx,
            ));
            for (idx, item) in snap.working.into_iter().enumerate() {
                view = view.child(
                    self.render_working_card(idx, item, now, disabled, palette, entity, window, cx),
                );
            }
        }

        // 4. OTHER WORKERS (unresolved / parentless / linked-host worker families)
        if let Some(header_label) = other_workers_header {
            view = view.child(arcade::section_rule(palette, "OTHER WORKERS", cx));
            let mut other_card = arcade::card(palette).gap(px(8.)).child(
                button("mc-other-workers-toggle", header_label)
                    .ghost()
                    .w_full()
                    .min_h(px(arcade::TOUCH_TARGET))
                    .on_click(window.listener_for(entity, |app, _, _, cx| {
                        arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                        app.mission_folds.toggle_other_workers();
                        cx.notify();
                    })),
            );
            if other_workers_open {
                for (w_idx, worker) in other_workers.into_iter().enumerate() {
                    other_card = other_card.child(self.render_worker_disclosure_row(
                        "mc-other-worker",
                        0,
                        w_idx,
                        worker,
                        now,
                        disabled,
                        palette,
                        entity,
                        window,
                        cx,
                    ));
                }
            }
            view = view.child(other_card);
        }

        view.into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn render_worker_disclosure_section(
        &self,
        id_prefix: &'static str,
        lead_idx: usize,
        lead_target: MissionTarget,
        rollup: crate::session_tree::TreeRollup,
        expanded: bool,
        workers: Vec<MobileWorkerRow>,
        now: i64,
        disabled: bool,
        palette: Palette,
        entity: &Entity<Self>,
        window: &Window,
        cx: &App,
    ) -> Option<Div> {
        let label = ascii_worker_disclosure_label(rollup, workers.len(), expanded)?;
        let mut section = column().gap(px(6.)).child(
            button((id_prefix, lead_idx), label)
                .ghost()
                .w_full()
                .min_h(px(arcade::TOUCH_TARGET))
                .on_click(window.listener_for(entity, move |app, _, _, cx| {
                    arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                    app.mission_folds.toggle_lead(&lead_target, expanded);
                    cx.notify();
                })),
        );
        if expanded {
            for (w_idx, worker) in workers.into_iter().enumerate() {
                section = section.child(self.render_worker_disclosure_row(
                    id_prefix, lead_idx, w_idx, worker, now, disabled, palette, entity, window, cx,
                ));
            }
        }
        Some(section)
    }

    #[allow(clippy::too_many_arguments)]
    fn render_worker_disclosure_row(
        &self,
        prefix: &'static str,
        lead_idx: usize,
        worker_idx: usize,
        worker: MobileWorkerRow,
        now: i64,
        disabled: bool,
        palette: Palette,
        entity: &Entity<Self>,
        window: &Window,
        cx: &App,
    ) -> Div {
        let indent = px(((worker.depth.saturating_sub(1)).min(3) as f32) * 10.0);
        let role_badge = worker.role_badge();
        let (state_tone, state_label) = match &worker.state {
            MobileWorkerState::NeedsYou(kind) => needs_you_badge(*kind),
            MobileWorkerState::Working => (Tone::Success, "LIVE"),
            MobileWorkerState::Ready { .. } => (Tone::Accent, "READY"),
            MobileWorkerState::Saved => (Tone::Muted, "SAVED"),
        };
        let is_ready = matches!(worker.state, MobileWorkerState::Ready { .. });
        let age = compact_elapsed_label(worker.updated_at, now);
        let subtitle = match &worker.parent_label {
            Some(parent) => format!(
                "{parent} · {} · {}",
                worker.target.host_name,
                worker.target.scope.route.label()
            ),
            None => format!(
                "{} · {}",
                worker.target.host_name,
                worker.target.scope.route.label()
            ),
        };
        let open_target = worker.target.clone();
        let review_target = worker.target;
        let row_id = gpui::ElementId::from(gpui::SharedString::from(format!(
            "{prefix}-row-{lead_idx}-{worker_idx}"
        )));

        let mut pills = div().flex().flex_wrap().items_center().gap(px(6.));
        pills = pills
            .child(arcade::status_pill(palette, Tone::Muted, role_badge, cx))
            .child(arcade::status_pill(palette, state_tone, state_label, cx));
        if let MobileWorkerState::Ready {
            diff_label: Some(diff),
            has_screenshots,
            ..
        } = &worker.state
        {
            pills = pills.child(arcade::status_pill(
                palette,
                Tone::Success,
                diff.clone(),
                cx,
            ));
            if *has_screenshots {
                pills = pills.child(arcade::status_pill(palette, Tone::Muted, "SCREENSHOT", cx));
            }
        }

        let mut row_box = div().pl(indent).child(
            arcade::mono_well(palette, cx)
                .gap(px(6.))
                .child(
                    div()
                        .id(row_id)
                        .flex()
                        .flex_col()
                        .justify_center()
                        .min_h(px(arcade::TOUCH_TARGET))
                        .gap(px(4.))
                        .min_w_0()
                        .on_click(window.listener_for(entity, move |app, _, window, cx| {
                            if !disabled {
                                arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                                app.jump_to_mission_target(open_target.clone(), false, window, cx);
                            }
                        }))
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .justify_between()
                                .gap(px(6.))
                                .min_w_0()
                                .child(pills)
                                .child(
                                    div()
                                        .font_family(cx.theme().mono_font_family.clone())
                                        .text_xs()
                                        .text_color(rgb(palette.muted))
                                        .child(format!("{age} >")),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(8.))
                                .min_w_0()
                                .child(arcade::cartridge(
                                    palette,
                                    ox_desk_core::cartridge::Cartridge::Worker,
                                    true,
                                ))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(rgb(palette.fg))
                                        .child(worker.title),
                                ),
                        )
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .font_family(cx.theme().mono_font_family.clone())
                                .text_xs()
                                .text_color(rgb(palette.muted))
                                .child(subtitle),
                        ),
                )
                .when(is_ready, |well| {
                    let rev_id = gpui::ElementId::from(gpui::SharedString::from(format!(
                        "{prefix}-review-{lead_idx}-{worker_idx}"
                    )));
                    well.child(
                        button(rev_id, "Turn review")
                            .w_full()
                            .min_h(px(arcade::TOUCH_TARGET))
                            .disabled(disabled)
                            .on_click(window.listener_for(entity, move |app, _, window, cx| {
                                arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                                app.jump_to_mission_target(review_target.clone(), true, window, cx);
                            })),
                    )
                }),
        );
        row_box = row_box.min_w_0();
        row_box
    }

    #[allow(clippy::too_many_arguments)]
    fn render_needs_you_card(
        &self,
        idx: usize,
        card: MobileNeedsYouCard,
        now: i64,
        disabled: bool,
        palette: Palette,
        entity: &Entity<Self>,
        window: &Window,
        cx: &App,
    ) -> Div {
        let (tone, badge_label) = needs_you_badge(card.kind);
        let cartridge = if card.role.is_subordinate() {
            ox_desk_core::cartridge::Cartridge::Worker
        } else {
            arcade::cartridge_for_route(&card.target.scope.route)
        };
        let age = compact_elapsed_label(card.updated_at, now);
        let open_target = card.target.clone();
        let fold_target = card.target;
        let mut pills = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(6.))
            .child(arcade::status_pill(palette, tone, badge_label, cx));
        if card.is_automated_review {
            pills = pills.child(arcade::status_pill(palette, Tone::Muted, "REVIEW", cx));
        } else if let Some(role_lbl) = card.role.eyebrow() {
            pills = pills.child(arcade::status_pill(palette, Tone::Muted, role_lbl, cx));
        }

        let main_tap = div()
            .id(("mc-needs-you-open", idx))
            .flex()
            .flex_col()
            .justify_center()
            .min_h(px(arcade::TOUCH_TARGET))
            .gap(px(6.))
            .min_w_0()
            .on_click(window.listener_for(entity, move |app, _, window, cx| {
                if !disabled {
                    arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                    app.jump_to_mission_target(open_target.clone(), false, window, cx);
                }
            }))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .min_w_0()
                    .child(pills)
                    .child(
                        div()
                            .font_family(cx.theme().mono_font_family.clone())
                            .text_xs()
                            .text_color(rgb(palette.muted))
                            .child(format!("{age} >")),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .min_w_0()
                    .child(arcade::cartridge(palette, cartridge, true))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(palette.fg))
                            .child(card.title),
                    ),
            )
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .font_family(cx.theme().mono_font_family.clone())
                    .text_xs()
                    .text_color(rgb(palette.muted))
                    .child(card.detail),
            );

        let mut outer = arcade::card(palette)
            .border_color(rgb(palette.warning))
            .gap(px(8.))
            .child(main_tap);
        if let Some(disclosure) = self.render_worker_disclosure_section(
            "mc-needs-workers",
            idx,
            fold_target,
            card.rollup,
            card.expanded,
            card.workers,
            now,
            disabled,
            palette,
            entity,
            window,
            cx,
        ) {
            outer = outer.child(disclosure);
        }
        outer
    }

    #[allow(clippy::too_many_arguments)]
    fn render_ready_card(
        &self,
        idx: usize,
        card: MobileReadyCard,
        now: i64,
        disabled: bool,
        palette: Palette,
        entity: &Entity<Self>,
        window: &Window,
        cx: &App,
    ) -> Div {
        let cartridge = if card.is_worker {
            ox_desk_core::cartridge::Cartridge::Worker
        } else {
            arcade::cartridge_for_route(&card.target.scope.route)
        };
        let age = compact_elapsed_label(card.completed_at, now);
        let route_line = format!(
            "{} · {}",
            card.target.host_name,
            card.target.scope.route.label()
        );
        let open_target = card.target.clone();
        let review_target = card.target.clone();
        let fold_target = card.target;

        let mut pills = div().flex().flex_wrap().items_center().gap(px(6.));
        pills = pills.child(arcade::status_pill(palette, Tone::Accent, "READY", cx));
        if let Some(diff) = card.diff_label {
            pills = pills.child(arcade::status_pill(palette, Tone::Success, diff, cx));
        }
        if card.has_screenshots {
            pills = pills.child(arcade::status_pill(palette, Tone::Muted, "SCREENSHOT", cx));
        }

        let mut item = arcade::card(palette)
            .border_color(rgb(palette.accent))
            .gap(px(8.))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .child(pills)
                    .child(
                        div()
                            .font_family(cx.theme().mono_font_family.clone())
                            .text_xs()
                            .text_color(rgb(palette.muted))
                            .child(age),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .min_w_0()
                    .child(arcade::cartridge(palette, cartridge, true))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(palette.fg))
                            .child(card.title),
                    ),
            )
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .font_family(cx.theme().mono_font_family.clone())
                    .text_xs()
                    .text_color(rgb(palette.muted))
                    .child(route_line),
            );

        let actions = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(8.))
            .child(
                button(("mc-ready-open", idx), "Open session")
                    .flex_1()
                    .min_h(px(arcade::TOUCH_TARGET))
                    .disabled(disabled)
                    .on_click(window.listener_for(entity, move |app, _, window, cx| {
                        arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                        app.jump_to_mission_target(open_target.clone(), false, window, cx);
                    })),
            )
            .child(
                button(("mc-ready-review", idx), "Turn review")
                    .flex_1()
                    .min_h(px(arcade::TOUCH_TARGET))
                    .disabled(disabled)
                    .on_click(window.listener_for(entity, move |app, _, window, cx| {
                        arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                        app.jump_to_mission_target(review_target.clone(), true, window, cx);
                    })),
            );
        item = item.child(actions);

        if let Some(disclosure) = self.render_worker_disclosure_section(
            "mc-ready-workers",
            idx,
            fold_target,
            card.rollup,
            card.expanded,
            card.workers,
            now,
            disabled,
            palette,
            entity,
            window,
            cx,
        ) {
            item = item.child(disclosure);
        }
        item
    }

    #[allow(clippy::too_many_arguments)]
    fn render_working_card(
        &self,
        idx: usize,
        card: MobileWorkingCard,
        now: i64,
        disabled: bool,
        palette: Palette,
        entity: &Entity<Self>,
        window: &Window,
        cx: &App,
    ) -> Div {
        let cartridge = if card.is_worker {
            ox_desk_core::cartridge::Cartridge::Worker
        } else {
            arcade::cartridge_for_route(&card.target.scope.route)
        };
        let elapsed = compact_elapsed_label(card.updated_at, now);
        let subtitle = format!("{} · {}", card.target.host_name, card.runtime_label);
        let open_target = card.target.clone();
        let fold_target = card.target;
        let status_label = if card.is_worker {
            "WORKER"
        } else if card.lead_is_live {
            "LIVE"
        } else {
            "LIVE WORKERS"
        };

        let main_tap = div()
            .id(("mc-working-open", idx))
            .flex()
            .flex_col()
            .justify_center()
            .min_h(px(arcade::TOUCH_TARGET))
            .gap(px(6.))
            .min_w_0()
            .on_click(window.listener_for(entity, move |app, _, window, cx| {
                if !disabled {
                    arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                    app.jump_to_mission_target(open_target.clone(), false, window, cx);
                }
            }))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .child(arcade::status_pill(
                        palette,
                        Tone::Success,
                        status_label,
                        cx,
                    ))
                    .child(
                        div()
                            .font_family(cx.theme().mono_font_family.clone())
                            .text_xs()
                            .text_color(rgb(palette.muted))
                            .child(format!("{elapsed} >")),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .min_w_0()
                    .child(arcade::cartridge(palette, cartridge, true))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(palette.fg))
                            .child(card.title),
                    ),
            )
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .font_family(cx.theme().mono_font_family.clone())
                    .text_xs()
                    .text_color(rgb(palette.muted))
                    .child(subtitle),
            );

        let mut outer = arcade::card(palette)
            .border_color(rgb(palette.success))
            .gap(px(8.))
            .child(main_tap);
        if let Some(disclosure) = self.render_worker_disclosure_section(
            "mc-working-workers",
            idx,
            fold_target,
            card.rollup,
            card.expanded,
            card.workers,
            now,
            disabled,
            palette,
            entity,
            window,
            cx,
        ) {
            outer = outer.child(disclosure);
        }
        outer
    }
}
