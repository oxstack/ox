//! Shared harness-first route selector UI for OX Mobile.
//!
//! Renders the same two-step flow as OX Desktop:
//! 1. Choose a harness (`Codex`, `Claude Code`, `Antigravity`).
//! 2. Choose Subscription / native account, or OX API with live search,
//!    provider filter chips, and host-synced Starred models.

use super::{Mobile, button, column, keyboard};
use crate::{
    arcade::{self, Palette, Tone},
    keyboard_on_tap,
    route_picker::{self, BillingMode, PickerState},
};
use gpui::{
    AppContext as _, Context, ElementId, Entity, Focusable as _, FontWeight, IntoElement,
    ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _, Subscription,
    Window, div, prelude::FluentBuilder as _, px, rgb,
};
use gpui_component::{
    ActiveTheme as _, Disableable as _, Selectable as _,
    input::{Input, InputEvent, InputState},
};
use ox_desk_core::{cartridge::Cartridge, runtime::Route};
use std::rc::Rc;

/// How tapping a route item behaves on the hosting screen.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ActionMode {
    /// Tapping a route opens it immediately (`Choose a route`).
    Open,
    /// Tapping a route selects it as the single chosen value (`Continue in…`,
    /// `Start worker`, `Default route`).
    SelectSingle,
    /// Tapping a route toggles membership in a multi-select set (`Allowed routes`).
    ToggleMulti,
}

/// Callback invoked when the user chooses or toggles a route.
pub(super) type RouteCallback = Rc<dyn Fn(&mut Mobile, Route, &mut Window, &mut Context<Mobile>)>;

/// Persistent GPUI state for the mobile route selector's search input and
/// active harness/billing/provider filters.
pub(super) struct RoutePickerWidget {
    pub(super) state: PickerState,
    pub(super) search: Entity<InputState>,
    _subscription: Subscription,
}

impl RoutePickerWidget {
    pub(super) fn new(window: &mut Window, cx: &mut Context<Mobile>) -> Self {
        let search =
            cx.new(|cx| InputState::new(window, cx).placeholder("Search models or providers…"));
        let subscription = cx.subscribe_in(&search, window, |app, _, event, window, cx| {
            keyboard(event, window, cx);
            if matches!(event, InputEvent::Change) {
                app.route_picker.state.on_query_changed();
                cx.notify();
            }
        });
        Self {
            state: PickerState::default(),
            search,
            _subscription: subscription,
        }
    }

    pub(super) fn seed(
        &mut self,
        preferred: Option<&Route>,
        window: &mut Window,
        cx: &mut Context<Mobile>,
    ) {
        self.state = PickerState::from_route(preferred);
        self.search
            .update(cx, |input, cx| input.set_value("", window, cx));
    }

    pub(super) fn clear_search(&mut self, window: &mut Window, cx: &mut Context<Mobile>) {
        self.state.on_query_changed();
        self.search
            .update(cx, |input, cx| input.set_value("", window, cx));
    }
}

impl Mobile {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn route_selector(
        &self,
        prefix: &'static str,
        routes: &[Route],
        preferred: Option<&Route>,
        selected: &[Route],
        mode: ActionMode,
        disabled: bool,
        empty_message: &'static str,
        on_pick: RouteCallback,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let p = Palette::get(cx);
        let mut view = column();

        let available_runtimes = route_picker::runtimes(routes);
        let Some(active_runtime) = self.route_picker.state.resolved_runtime(routes, preferred)
        else {
            return view.child(arcade::banner(
                p,
                Tone::Muted,
                "NO ROUTES",
                empty_message,
                cx,
            ));
        };

        // 1. Harness selector (always pinned at the top so Codex, Claude Code, and
        //    Antigravity ACP are each 1 tap away regardless of API catalog size).
        let routes_owned = routes.to_vec();
        let harness_row = div().flex().flex_wrap().gap_2().children(
            available_runtimes
                .into_iter()
                .enumerate()
                .map(|(index, runtime)| {
                    let active = runtime == active_runtime;
                    let summary = route_picker::runtime_summary(routes, runtime);
                    let cartridge = arcade::cartridge_for_route(&runtime.route(None));
                    let routes_for_click = routes_owned.clone();
                    let on_pick = on_pick.clone();
                    arcade::tappable_card(
                        ElementId::from(format!("{prefix}-harness-{index}")),
                        p,
                        active,
                    )
                    .min_w(px(128.))
                    .flex_1()
                    .on_click(cx.listener(move |app, _, window, cx| {
                        if disabled {
                            return;
                        }
                        arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                        let changed = app.route_picker.state.runtime != Some(runtime);
                        app.route_picker
                            .state
                            .select_runtime(runtime, &routes_for_click);
                        if changed {
                            app.route_picker.clear_search(window, cx);
                        }
                        if mode == ActionMode::SelectSingle
                            && app
                                .route_picker
                                .state
                                .resolved_billing(&routes_for_click, runtime)
                                == BillingMode::Subscription
                            && let Some(sub) =
                                route_picker::subscription_route(&routes_for_click, runtime)
                        {
                            on_pick(app, sub, window, cx);
                        }
                        cx.notify();
                    }))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .min_w_0()
                            .child(arcade::cartridge(p, cartridge, active))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(p.fg))
                                    .child(runtime.name()),
                            ),
                    )
                    .child(
                        div()
                            .pl(px(22.))
                            .min_w_0()
                            .truncate()
                            .font_family(cx.theme().mono_font_family.clone())
                            .text_xs()
                            .text_color(rgb(if active { p.accent } else { p.muted }))
                            .child(summary),
                    )
                }),
        );
        view = view
            .child(arcade::section_rule(p, "HARNESS", cx))
            .child(harness_row);

        // 2. Billing branch (Subscription / native account vs OX API).
        let sub_route = route_picker::subscription_route(routes, active_runtime);
        let api_count = route_picker::api_aliases(routes, active_runtime).len();
        let active_billing = self
            .route_picker
            .state
            .resolved_billing(routes, active_runtime);

        if sub_route.is_some() && api_count > 0 {
            let sub_for_click = sub_route.clone();
            let on_pick_sub = on_pick.clone();
            let billing_row = div()
                .flex()
                .flex_wrap()
                .gap_2()
                .child(
                    button(
                        ElementId::from(format!("{prefix}-billing-sub")),
                        "Subscription",
                    )
                    .flex_1()
                    .selected(active_billing == BillingMode::Subscription)
                    .disabled(disabled)
                    .on_click(cx.listener(move |app, _, window, cx| {
                        arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                        app.route_picker
                            .state
                            .select_billing(BillingMode::Subscription);
                        if mode == ActionMode::SelectSingle
                            && let Some(sub) = sub_for_click.clone()
                        {
                            on_pick_sub(app, sub, window, cx);
                        }
                        cx.notify();
                    })),
                )
                .child(
                    button(
                        ElementId::from(format!("{prefix}-billing-api")),
                        format!("OX API ({api_count})"),
                    )
                    .flex_1()
                    .selected(active_billing == BillingMode::Api)
                    .disabled(disabled)
                    .on_click(cx.listener(|app, _, _, cx| {
                        arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                        app.route_picker.state.select_billing(BillingMode::Api);
                        cx.notify();
                    })),
                );
            view = view
                .child(arcade::section_rule(p, "ACCOUNT OR API", cx))
                .child(billing_row);
        } else if sub_route.is_some() {
            view = view.child(arcade::section_rule(p, "ACCOUNT", cx));
        } else {
            view = view.child(arcade::section_rule(p, "OX API MODELS", cx));
        }

        // 3. Active billing branch content.
        match active_billing {
            BillingMode::Subscription => {
                if let Some(route) = sub_route {
                    let is_selected = selected.contains(&route);
                    let marked = self.route_default_mark(&route);
                    let label = route.label();
                    let subtitle = route_picker::subscription_subtitle(active_runtime);
                    let cartridge = arcade::cartridge_for_route(&route);
                    let pick_route = route.clone();
                    let on_pick = on_pick.clone();
                    view = view.child(
                        arcade::tappable_card(
                            ElementId::from(format!("{prefix}-sub-route")),
                            p,
                            is_selected,
                        )
                        .on_click(cx.listener(move |app, _, window, cx| {
                            if disabled {
                                return;
                            }
                            arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                            on_pick(app, pick_route.clone(), window, cx);
                        }))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(8.))
                                .min_w_0()
                                .child(arcade::cartridge(p, cartridge, true))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(rgb(p.fg))
                                        .child(label),
                                )
                                .when(marked, |row| {
                                    row.child(arcade::status_pill(p, Tone::Accent, "DEFAULT", cx))
                                })
                                .child(Self::route_trailing(p, mode, is_selected, cx)),
                        )
                        .child(
                            div()
                                .pl(px(22.))
                                .min_w_0()
                                .truncate()
                                .text_xs()
                                .text_color(rgb(p.muted))
                                .child(subtitle),
                        ),
                    );
                }
            }
            BillingMode::Api => {
                let query = self.route_picker.search.read(cx).value().to_string();
                let active_provider = self
                    .route_picker
                    .state
                    .resolved_provider(routes, active_runtime)
                    .map(str::to_owned);
                let providers = route_picker::providers(routes, active_runtime);
                let catalog = route_picker::api_catalog(
                    routes,
                    active_runtime,
                    &self.favorite_models,
                    active_provider.as_deref(),
                    &query,
                    self.route_picker.state.api_limit,
                );

                // Search box + optional clear button.
                let search_row = div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div().flex_1().min_w_0().child(keyboard_on_tap(
                            Input::new(&self.route_picker.search)
                                .min_h(px(arcade::TOUCH_TARGET))
                                .disabled(disabled),
                            self.route_picker.search.read(cx).focus_handle(cx),
                        )),
                    )
                    .when(!query.trim().is_empty(), |row| {
                        row.child(
                            button(ElementId::from(format!("{prefix}-clear-search")), "Clear")
                                .disabled(disabled)
                                .on_click(cx.listener(|app, _, window, cx| {
                                    app.route_picker.clear_search(window, cx);
                                    cx.notify();
                                })),
                        )
                    });
                view = view.child(search_row);

                // Provider filter chips when multiple providers exist.
                if providers.len() > 1 {
                    let mut chips = div().flex().flex_wrap().gap_2().child(
                        button(
                            ElementId::from(format!("{prefix}-provider-all")),
                            format!("All ({})", catalog.total_api),
                        )
                        .selected(active_provider.is_none())
                        .disabled(disabled)
                        .on_click(cx.listener(|app, _, _, cx| {
                            arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                            app.route_picker.state.select_provider(None);
                            cx.notify();
                        })),
                    );
                    for (index, (provider, count)) in providers.into_iter().enumerate() {
                        let chosen = active_provider.as_deref() == Some(provider.as_str());
                        let provider_click = provider.clone();
                        chips = chips.child(
                            button(
                                ElementId::from(format!("{prefix}-provider-{index}")),
                                format!("{provider} ({count})"),
                            )
                            .selected(chosen)
                            .disabled(disabled)
                            .on_click(cx.listener(
                                move |app, _, _, cx| {
                                    arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                                    app.route_picker
                                        .state
                                        .select_provider(Some(provider_click.clone()));
                                    cx.notify();
                                },
                            )),
                        );
                    }
                    view = view.child(chips);
                }

                // Starred models (synced from host settings).
                if !catalog.starred.is_empty() {
                    view = view.child(arcade::section_rule(
                        p,
                        format!("STARRED · {}", catalog.starred.len()),
                        cx,
                    ));
                    for (index, item) in catalog.starred.into_iter().enumerate() {
                        view = view.child(self.api_route_row(
                            p,
                            ElementId::from(format!("{prefix}-starred-{index}")),
                            item,
                            selected,
                            mode,
                            disabled,
                            on_pick.clone(),
                            cx,
                        ));
                    }
                }

                // Provider-grouped API models.
                let mut item_index = 0usize;
                for section in catalog.sections {
                    view = view.child(arcade::section_rule(p, section.provider.to_uppercase(), cx));
                    for item in section.items {
                        let id = ElementId::from(format!("{prefix}-api-{item_index}"));
                        item_index += 1;
                        view = view.child(self.api_route_row(
                            p,
                            id,
                            item,
                            selected,
                            mode,
                            disabled,
                            on_pick.clone(),
                            cx,
                        ));
                    }
                }

                if catalog.matched_count == 0 {
                    let message = if query.trim().is_empty() {
                        format!("No {} API models are available.", active_runtime.name())
                    } else {
                        format!(
                            "No {} API models match \"{}\".",
                            active_runtime.name(),
                            query.trim()
                        )
                    };
                    view = view.child(arcade::banner(p, Tone::Muted, "NO MATCHES", message, cx));
                }

                if catalog.remaining > 0 {
                    view = view.child(
                        button(
                            ElementId::from(format!("{prefix}-show-more")),
                            format!("Show more · {} remaining", catalog.remaining),
                        )
                        .w_full()
                        .disabled(disabled)
                        .on_click(cx.listener(|app, _, _, cx| {
                            app.route_picker.state.show_more();
                            cx.notify();
                        })),
                    );
                }
            }
        }

        view
    }

    #[allow(clippy::too_many_arguments)]
    fn api_route_row(
        &self,
        p: Palette,
        id: ElementId,
        item: route_picker::ApiItem,
        selected: &[Route],
        mode: ActionMode,
        disabled: bool,
        on_pick: RouteCallback,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let is_selected = selected.contains(&item.route);
        let marked = self.route_default_mark(&item.route);
        let route = item.route;
        arcade::tappable_card(id, p, is_selected)
            .on_click(cx.listener(move |app, _, window, cx| {
                if disabled {
                    return;
                }
                arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                on_pick(app, route.clone(), window, cx);
            }))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .min_w_0()
                    .child(arcade::cartridge(
                        p,
                        Cartridge::Api,
                        is_selected || item.starred,
                    ))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(p.fg))
                            .child(item.label),
                    )
                    .when(
                        item.starred && !is_selected && mode == ActionMode::Open,
                        |row| row.child(arcade::status_pill(p, Tone::Accent, "STARRED", cx)),
                    )
                    .when(marked, |row| {
                        row.child(arcade::status_pill(p, Tone::Accent, "DEFAULT", cx))
                    })
                    .child(Self::route_trailing(p, mode, is_selected, cx)),
            )
            .child(
                div()
                    .pl(px(22.))
                    .min_w_0()
                    .truncate()
                    .font_family(cx.theme().mono_font_family.clone())
                    .text_xs()
                    .text_color(rgb(p.muted))
                    .child(item.alias),
            )
    }

    fn route_trailing(
        p: Palette,
        mode: ActionMode,
        selected: bool,
        cx: &gpui::App,
    ) -> gpui::AnyElement {
        match (mode, selected) {
            (ActionMode::Open, true) => {
                arcade::status_pill(p, Tone::Accent, "CURRENT", cx).into_any_element()
            }
            (ActionMode::Open, false) => div()
                .flex_shrink_0()
                .font_family(cx.theme().mono_font_family.clone())
                .text_sm()
                .text_color(rgb(p.muted))
                .child(SharedString::from("›"))
                .into_any_element(),
            (ActionMode::SelectSingle, true) => {
                arcade::status_pill(p, Tone::Accent, "SELECTED", cx).into_any_element()
            }
            (ActionMode::ToggleMulti, true) => {
                arcade::status_pill(p, Tone::Success, "ALLOWED", cx).into_any_element()
            }
            (ActionMode::SelectSingle, false) => div()
                .flex_shrink_0()
                .font_family(cx.theme().mono_font_family.clone())
                .text_sm()
                .text_color(rgb(p.muted))
                .child(SharedString::from("○"))
                .into_any_element(),
            (ActionMode::ToggleMulti, false) => div()
                .flex_shrink_0()
                .font_family(cx.theme().mono_font_family.clone())
                .text_sm()
                .text_color(rgb(p.muted))
                .child(SharedString::from("☐"))
                .into_any_element(),
        }
    }
}
