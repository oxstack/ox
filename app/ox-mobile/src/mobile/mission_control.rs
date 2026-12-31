//! Mobile Mission Control (Decision-First Home) & Live Activity fleet summary integration.
//!
//! Strictly adheres to `app/ox-mobile/DESIGN.md`:
//! - >= 44pt touch targets (`arcade::TOUCH_TARGET`), `.min_w_0().truncate()`, `.flex_wrap()`.
//! - ASCII / pixel glyphs only (zero `⇤`/`↵`/`⌫`/`▸`).
//! - Zero raw hex literals (`Palette::get(cx)`), zero JNI in render/layout/paint.

use super::{Mobile, button, scroll};
use crate::{
    arcade::{self, Palette, Tone},
    mission_control_model::{
        MissionSnapshot, MissionTarget, MobileNeedsYouCard, MobileReadyCard, MobileWorkingCard,
        build_mission_snapshot, compact_elapsed_label,
    },
};
use gpui::{
    AnyElement, App, Context, Div, Entity, FontWeight, InteractiveElement as _, IntoElement,
    ParentElement as _, Stateful, StatefulInteractiveElement as _, Styled as _, Window, div,
    prelude::FluentBuilder as _, px, rgb,
};
use gpui_component::{ActiveTheme as _, Disableable as _, Selectable as _};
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
    /// paired hosts when Home's All hosts scope is active).
    pub(super) fn current_mission_snapshot(&self, now_secs: i64) -> MissionSnapshot {
        let mut sources = Vec::new();
        if self.catalog.is_ready() {
            sources.push((
                None,
                self.home_host_name().to_owned(),
                self.catalog.live_sessions(),
            ));
        }
        if self.all_hosts_selected() {
            for (pairing, name, live) in self.peer_live_sessions() {
                sources.push((Some(pairing), name, live));
            }
        }
        let snapshot = build_mission_snapshot(sources, now_secs);
        snapshot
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
        if let Some(pairing) = target.pairing {
            self.open_overview_row(pairing, target.scope, target.thread, window, cx);
            return;
        }
        let already_open = self.scope.as_ref() == Some(&target.scope)
            && self.owner() == Some(target.thread.as_str());
        self.open_catalog_row(target.scope, target.thread, window, cx);
        if open_review
            && already_open
            && let Some(binding) = self.turn_review_binding(None)
        {
            self.open_turn_review(&binding, window, cx);
        }
    }

    /// Compact Mission Control status strip (`N working · M need you · K ready for review`)
    /// and opt-in `Projects` / `Mission Control` mode toggle shown at the top of Mobile Home.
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
    /// and `Working` cards with 1-tap jumps.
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

        if snap.counts.total_active_or_actionable() == 0 {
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

        view.into_any_element()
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
    ) -> Stateful<Div> {
        let (tone, badge_label) = needs_you_badge(card.kind);
        let cartridge = arcade::cartridge_for_route(&card.target.scope.route);
        let age = compact_elapsed_label(card.updated_at, now);
        let target = card.target;

        arcade::tappable_card(("mc-needs-you", idx), palette, false)
            .border_color(rgb(palette.warning))
            .gap(px(6.))
            .on_click(window.listener_for(entity, move |app, _, window, cx| {
                if !disabled {
                    arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                    app.jump_to_mission_target(target.clone(), false, window, cx);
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
                    .child(arcade::status_pill(palette, tone, badge_label, cx))
                    .child(
                        div()
                            .font_family(cx.theme().mono_font_family.clone())
                            .text_xs()
                            .text_color(rgb(palette.muted))
                            .child(format!("{age} ›")),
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
            )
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
        let can_direct_review = card.target.pairing.is_none()
            && self.scope.as_ref() == Some(&card.target.scope)
            && self.owner() == Some(card.target.thread.as_str())
            && self.turn_review_binding(None).is_some();
        let open_target = card.target.clone();
        let review_target = card.target;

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
            .when(can_direct_review, |r| {
                r.child(
                    button(("mc-ready-review", idx), "Turn review")
                        .flex_1()
                        .min_h(px(arcade::TOUCH_TARGET))
                        .disabled(disabled)
                        .on_click(window.listener_for(entity, move |app, _, window, cx| {
                            arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                            app.jump_to_mission_target(review_target.clone(), true, window, cx);
                        })),
                )
            });
        item = item.child(actions);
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
    ) -> Stateful<Div> {
        let cartridge = if card.is_worker {
            ox_desk_core::cartridge::Cartridge::Worker
        } else {
            arcade::cartridge_for_route(&card.target.scope.route)
        };
        let elapsed = compact_elapsed_label(card.updated_at, now);
        let subtitle = format!("{} · {}", card.target.host_name, card.runtime_label);
        let target = card.target;

        arcade::tappable_card(("mc-working", idx), palette, false)
            .border_color(rgb(palette.success))
            .gap(px(6.))
            .on_click(window.listener_for(entity, move |app, _, window, cx| {
                if !disabled {
                    arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                    app.jump_to_mission_target(target.clone(), false, window, cx);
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
                        if card.is_worker { "WORKER" } else { "WORKING" },
                        cx,
                    ))
                    .child(
                        div()
                            .font_family(cx.theme().mono_font_family.clone())
                            .text_xs()
                            .text_color(rgb(palette.muted))
                            .child(format!("{elapsed} ›")),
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
            )
    }
}
