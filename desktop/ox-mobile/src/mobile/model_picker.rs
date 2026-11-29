use super::{Mobile, Screen, button, scroll};
use crate::arcade::{self, Palette, Tone};
use gpui::{
    AnyElement, Context, FontWeight, IntoElement, ParentElement as _, Styled as _, div,
    prelude::FluentBuilder as _, rgb,
};
use gpui_component::{Disableable as _, Selectable as _};
use ox_desk_core::{
    slash::Capabilities,
    store::{
        Connection, Store,
        routes_thread::{Choice, Options},
    },
};

pub(super) use crate::session_usage::Binding;

fn store_for<'a>(app: &'a Mobile, binding: &Binding) -> Option<&'a Store> {
    let client = app.client.as_ref()?;
    let store = app.store()?;
    (binding.matches(client.local_pairing_id(), app.scope.as_ref(), app.owner())
        && store.selected() == Some(binding.thread())
        && store.state() == &Connection::Ready)
        .then_some(store)
}

fn editable(store: &Store, thread: &str) -> bool {
    store.has_capability(thread, "model_options") && !store.changing_options(thread)
}

fn current_model<'a>(options: &'a Options, schema: &'a Capabilities) -> &'a str {
    if options.model.is_empty() {
        &schema.model
    } else {
        &options.model
    }
}

pub(super) fn entry(app: &Mobile, cx: &mut Context<Mobile>) -> Option<AnyElement> {
    let thread = app.owner()?;
    let client = app.client.as_ref()?;
    let binding = Binding::new(
        client.local_pairing_id().to_owned(),
        app.scope.clone()?,
        thread.to_owned(),
    );
    let store = store_for(app, &binding)?;
    if app.screen != Screen::Conversation
        || !store.has_capability(thread, "model_options")
        || !store
            .command_caps(Some(thread))
            .models
            .keys()
            .any(|model| store.same_model_route(model))
    {
        return None;
    }
    Some(
        button("conversation-model", "Model")
            .on_click(cx.listener(move |app, _, window, cx| {
                if app.screen == Screen::Conversation && store_for(app, &binding).is_some() {
                    app.model_open = Some(binding.clone());
                    app.navigate(Screen::Model, window, cx);
                }
            }))
            .into_any_element(),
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
    let thread = binding.thread();
    let schema = store.command_caps(Some(thread));
    let options = store.options(Some(thread));
    let current = current_model(&options, &schema);
    let changing = store.changing_options(thread);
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
    let view = view
        .when(!current.is_empty() || changing, |view| {
            view.child(
                arcade::card(p)
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .child(arcade::eyebrow(p, Tone::Accent, "CURRENT MODEL", cx))
                            .when(changing, |row| {
                                row.child(arcade::status_pill(p, Tone::Accent, "SYNCING", cx))
                            }),
                    )
                    .when(!current.is_empty(), |card| {
                        card.child(
                            div()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(p.fg))
                                .child(schema.model_display(current)),
                        )
                    })
                    .when(changing, |card| {
                        card.child(
                            div()
                                .text_sm()
                                .text_color(rgb(p.muted))
                                .child("Waiting for the host…"),
                        )
                    }),
            )
        })
        .when_some(store.command_notice(), |view, notice| {
            view.child(arcade::banner(
                p,
                Tone::Warning,
                "HOST NOTICE",
                notice.to_owned(),
                cx,
            ))
        });
    if rows.is_empty() {
        return view.child(arcade::banner(
            p,
            Tone::Muted,
            "NO MODELS",
            "The host has no model choices for this conversation’s route.",
            cx,
        ));
    }
    let can_choose = editable(store, thread);
    view.child(arcade::section_rule(p, "AVAILABLE MODELS", cx))
        .child(
            arcade::card(p).children(rows.into_iter().enumerate().map(|(index, (id, _))| {
                let label = schema.model_display(id);
                let selected = schema.is_current_model(current, id);
                let model = id.clone();
                let binding = binding.clone();
                button(("choose-conversation-model", index), label)
                    .w_full()
                    .selected(selected)
                    .disabled(selected || !can_choose)
                    .on_click(cx.listener(move |app, _, window, cx| {
                        if app.screen != Screen::Model || app.model_open.as_ref() != Some(&binding)
                        {
                            return;
                        }
                        let Some(store) = store_for(app, &binding) else {
                            return;
                        };
                        let thread = binding.thread();
                        let schema = store.command_caps(Some(thread));
                        let options = store.options(Some(thread));
                        if editable(store, thread)
                            && store.same_model_route(&model)
                            && schema.models.contains_key(&model)
                            && !schema.is_current_model(current_model(&options, &schema), &model)
                        {
                            app.action(
                                ox_desk_core::actions::Action::ModelOptions(
                                    Some(thread.to_owned()),
                                    Choice::Model(model.clone()),
                                ),
                                window,
                                cx,
                            );
                        }
                    }))
            })),
        )
}
