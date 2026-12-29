use super::{Mobile, RoutePick, Screen, button, scroll};
use crate::{
    arcade::{self, Palette, Tone},
    conversation_options, keyboard_on_tap, route_picker,
};
use gpui::{
    AnyElement, Context, ElementId, Focusable as _, FontWeight, IntoElement, ParentElement as _,
    SharedString, StatefulInteractiveElement as _, Styled as _, div, prelude::FluentBuilder as _,
    px, rgb,
};
use gpui_component::{ActiveTheme as _, Disableable as _, button::Button, input::Input};
use ox_desk_core::store::{Connection, Store, routes_thread::Choice};

pub(super) use crate::conversation_options::Binding;

pub(super) fn store_for<'a>(app: &'a Mobile, binding: &Binding) -> Option<&'a Store> {
    let client = app.client.as_ref()?;
    let store = app.store()?;
    // A draft is addressed as the draft (`None`) whatever thread the store last showed.
    (binding.matches(client.local_pairing_id(), app.scope.as_ref(), app.owner())
        && binding
            .thread()
            .is_none_or(|thread| store.selected() == Some(thread))
        && store.state() == &Connection::Ready)
        .then_some(store)
}

/// Whether the host takes a model choice for this thread, or for the draft of a
/// new conversation before its first message.
fn editable(store: &Store, owner: Option<&str>) -> bool {
    store.has_owner_capability(owner, "model_options")
        && !owner.is_some_and(|thread| store.changing_options(thread))
}

fn option_rows(
    p: Palette,
    cx: &mut Context<Mobile>,
    binding: &Binding,
    model: &str,
    prefix: &'static str,
    rows: &[conversation_options::Row],
    can_choose: bool,
) -> Vec<AnyElement> {
    rows.iter()
        .enumerate()
        .map(|(index, row)| {
            let selected = row.selected;
            let label = row.label.clone();
            let description = row.description.clone();
            let choice = row.choice.clone();
            let binding = binding.clone();
            let model = model.to_owned();
            let accessibility_label = if selected {
                format!("{label}, current")
            } else {
                label.clone()
            };
            let mut card =
                arcade::tappable_card(ElementId::from(format!("{prefix}-{index}")), p, selected)
                    .when(can_choose && !selected, |card| {
                        card.role(gpui::Role::Button)
                    })
                    .aria_label(accessibility_label)
                    .when(!description.is_empty(), |card| {
                        card.aria_description(description.clone())
                    })
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap(px(8.))
                            .min_w_0()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(p.fg))
                                    .child(label),
                            )
                            .when(selected, |line| {
                                line.child(arcade::status_pill(p, Tone::Accent, "CURRENT", cx))
                            })
                            .when(!selected && can_choose, |line| {
                                line.child(
                                    div()
                                        .flex_shrink_0()
                                        .font_family(cx.theme().mono_font_family.clone())
                                        .text_sm()
                                        .text_color(rgb(p.muted))
                                        .child(SharedString::from("›")),
                                )
                            }),
                    )
                    .when(!description.is_empty(), |card| {
                        card.child(
                            div()
                                .min_w_0()
                                .text_xs()
                                .text_color(rgb(p.muted))
                                .child(description),
                        )
                    });
            if can_choose && !selected {
                card = card.on_click(cx.listener(move |app, _, window, cx| {
                    if app.screen != Screen::Model || app.model_open.as_ref() != Some(&binding) {
                        return;
                    }
                    let Some(store) = store_for(app, &binding) else {
                        return;
                    };
                    let owner = binding.thread();
                    let schema = store.command_caps(owner);
                    let options = store.options(owner);
                    let current = conversation_options::current_model(&options, &schema);
                    if editable(store, owner)
                        && current == model.as_str()
                        && conversation_options::advertised(&schema, current, &choice)
                        && !conversation_options::selected(&options, &choice)
                    {
                        arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                        app.action(
                            ox_desk_core::actions::Action::ModelOptions(
                                owner.map(str::to_owned),
                                choice.clone(),
                            ),
                            window,
                            cx,
                        );
                    }
                }));
            }
            card.into_any_element()
        })
        .collect()
}

/// The composer's model button, for an open thread and for the draft of a new
/// conversation alike: what is chosen before the first message is what the
/// host launches the first turn on.
pub(super) fn entry(app: &Mobile, cx: &mut Context<Mobile>) -> Option<Button> {
    let owner = app.owner();
    let client = app.client.as_ref()?;
    let scope = app.scope.clone()?;
    let binding = Binding::new(
        client.local_pairing_id().to_owned(),
        scope.clone(),
        owner.map(str::to_owned),
    );
    let store = store_for(app, &binding)?;
    if app.screen != Screen::Conversation
        || !store.has_owner_capability(owner, "model_options")
        || !store
            .command_caps(owner)
            .models
            .keys()
            .any(|model| store.same_model_route(model))
    {
        return None;
    }
    let schema = store.command_caps(owner);
    let options = store.options(owner);
    let current = conversation_options::current_model(&options, &schema);
    let display = (!current.is_empty()).then(|| schema.model_name(current));
    let label = route_picker::conversation_model_label(&scope.route, display.as_deref());
    Some(
        button("conversation-model", label)
            .accessibility_label(if owner.is_some() {
                "Choose conversation model"
            } else {
                "Choose the model for the first message"
            })
            .on_click(cx.listener(move |app, _, window, cx| {
                if app.screen == Screen::Conversation && store_for(app, &binding).is_some() {
                    app.model_open = Some(binding.clone());
                    app.navigate(Screen::Model, window, cx);
                }
            })),
    )
}

pub(super) fn screen(app: &Mobile, cx: &mut Context<Mobile>) -> impl IntoElement {
    let p = Palette::get(cx);
    let view = scroll("conversation-models");
    let Some((binding, store)) = app
        .model_open
        .as_ref()
        .and_then(|binding| store_for(app, binding).map(|store| (binding, store)))
    else {
        return view.child(arcade::banner(
            p,
            Tone::Warning,
            "OFFLINE",
            "Reconnect the conversation to see its model choices.",
            cx,
        ));
    };
    let owner = binding.thread();
    let schema = store.command_caps(owner);
    let options = store.options(owner);
    let current = conversation_options::current_model(&options, &schema);
    let changing = owner.is_some_and(|thread| store.changing_options(thread));
    let route = store.profile().route.clone();
    let cartridge = arcade::cartridge_for_route(&route);
    let (route_title, route_subtitle) = route_picker::compact_route_parts(&route);
    let project_for_switch = app.scope.as_ref().map(|scope| scope.project.clone());

    let mut rows: Vec<_> = schema
        .models
        .iter()
        .filter(|(model, _)| store.same_model_route(model))
        .collect();
    rows.sort_by(|(left_id, left), (right_id, right)| {
        left.rank
            .unwrap_or(u32::MAX)
            .cmp(&right.rank.unwrap_or(u32::MAX))
            .then_with(|| left_id.cmp(right_id))
    });

    let total_rows = rows.len();
    let query = app.model_search.read(cx).value().to_string();
    let show_search = total_rows > 6 || !query.trim().is_empty();
    let filtered: Vec<_> = rows
        .into_iter()
        .filter(|(id, _)| {
            let display = schema.model_display(id);
            route_picker::matches_model_choice(id, &display, &query)
        })
        .collect();

    let can_choose = editable(store, owner);
    let effort_rows = conversation_options::efforts(&schema, current, &options);
    let speed_rows = conversation_options::speeds(&schema, current, &options);
    let mut view = view
        .child(
            arcade::card(p)
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .child(arcade::eyebrow(
                            p,
                            Tone::Accent,
                            "CURRENT ROUTE & MODEL",
                            cx,
                        ))
                        .when(changing, |row| {
                            row.child(arcade::status_pill(p, Tone::Accent, "SYNCING", cx))
                        }),
                )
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
                                .child(if current.is_empty() {
                                    route_title
                                } else {
                                    schema.model_display(current)
                                }),
                        ),
                )
                .child(
                    div()
                        .pl(px(22.))
                        .min_w_0()
                        .truncate()
                        .font_family(cx.theme().mono_font_family.clone())
                        .text_xs()
                        .text_color(rgb(p.muted))
                        .child(route_subtitle),
                )
                .when(changing, |card| {
                    card.child(
                        div()
                            .pl(px(22.))
                            .text_sm()
                            .text_color(rgb(p.muted))
                            .child("Waiting for the host…"),
                    )
                })
                .when_some(project_for_switch, |card, project| {
                    let draft = owner.is_none();
                    card.child(
                        button("switch-conversation-route", "Switch harness or route")
                            .w_full()
                            .disabled(app.busy)
                            .on_click(cx.listener(move |app, _, window, cx| {
                                app.interrupt_tap();
                                app.project = Some(project.clone());
                                if draft && app.owner().is_none() {
                                    app.route_pick = RoutePick::Draft;
                                }
                                app.navigate(Screen::Routes, window, cx);
                            })),
                    )
                }),
        )
        .when_some(store.command_notice(), |view, notice| {
            view.child(arcade::banner_dismiss(
                p,
                Tone::Warning,
                "HOST NOTICE",
                notice.to_owned(),
                "dismiss-model-picker-notice",
                cx.listener(|app, _, window, cx| {
                    app.action(ox_desk_core::actions::Action::DismissNotice, window, cx);
                }),
                cx,
            ))
        });

    view = view
        .when(!effort_rows.is_empty(), |view| {
            view.child(arcade::section_rule(p, "REASONING EFFORT", cx))
                .children(option_rows(
                    p,
                    cx,
                    binding,
                    current,
                    "conversation-effort",
                    &effort_rows,
                    can_choose,
                ))
        })
        .when(!speed_rows.is_empty(), |view| {
            view.child(arcade::section_rule(p, "SPEED", cx))
                .children(option_rows(
                    p,
                    cx,
                    binding,
                    current,
                    "conversation-speed",
                    &speed_rows,
                    can_choose,
                ))
        });

    if total_rows == 0 {
        return view.child(arcade::banner(
            p,
            Tone::Muted,
            "NO MODELS",
            "The host has no model choices for this conversation’s route.",
            cx,
        ));
    }

    view.child(arcade::section_rule(
        p,
        format!("AVAILABLE MODELS · {}", filtered.len()),
        cx,
    ))
    .when(show_search, |view| {
        view.child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(div().flex_1().min_w_0().child(keyboard_on_tap(
                    Input::new(&app.model_search).min_h(px(arcade::TOUCH_TARGET)),
                    app.model_search.read(cx).focus_handle(cx),
                )))
                .when(!query.trim().is_empty(), |row| {
                    row.child(button("clear-model-search", "Clear").on_click(cx.listener(
                        |app, _, window, cx| {
                            app.model_search
                                .update(cx, |input, cx| input.set_value("", window, cx));
                            cx.notify();
                        },
                    )))
                }),
        )
    })
    .when(filtered.is_empty(), |view| {
        view.child(arcade::banner(
            p,
            Tone::Muted,
            "NO MATCHES",
            format!("No models on this route match \"{}\".", query.trim()),
            cx,
        ))
    })
    .children(filtered.into_iter().enumerate().map(|(index, (id, _))| {
        let label = schema.model_display(id);
        let show_raw = label != *id;
        let raw_id = id.clone();
        let selected = schema.is_current_model(current, id);
        let model = id.clone();
        let binding = binding.clone();
        arcade::tappable_card(
            ElementId::from(format!("choose-conversation-model-{index}")),
            p,
            selected,
        )
        .on_click(cx.listener(move |app, _, window, cx| {
            if selected
                || !can_choose
                || app.screen != Screen::Model
                || app.model_open.as_ref() != Some(&binding)
            {
                return;
            }
            let Some(store) = store_for(app, &binding) else {
                return;
            };
            let owner = binding.thread();
            let schema = store.command_caps(owner);
            let options = store.options(owner);
            if editable(store, owner)
                && store.same_model_route(&model)
                && schema.models.contains_key(&model)
                && !schema.is_current_model(
                    conversation_options::current_model(&options, &schema),
                    &model,
                )
            {
                arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                app.action(
                    ox_desk_core::actions::Action::ModelOptions(
                        owner.map(str::to_owned),
                        Choice::Model(model.clone()),
                    ),
                    window,
                    cx,
                );
            }
        }))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .min_w_0()
                .child(arcade::cartridge(p, cartridge, selected))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(p.fg))
                        .child(label),
                )
                .when(selected, |row| {
                    row.child(arcade::status_pill(p, Tone::Accent, "CURRENT", cx))
                })
                .when(!selected && can_choose, |row| {
                    row.child(
                        div()
                            .flex_shrink_0()
                            .font_family(cx.theme().mono_font_family.clone())
                            .text_sm()
                            .text_color(rgb(p.muted))
                            .child(SharedString::from("›")),
                    )
                }),
        )
        .when(show_raw, |card| {
            card.child(
                div()
                    .pl(px(22.))
                    .min_w_0()
                    .truncate()
                    .font_family(cx.theme().mono_font_family.clone())
                    .text_xs()
                    .text_color(rgb(p.muted))
                    .child(raw_id),
            )
        })
    }))
}
