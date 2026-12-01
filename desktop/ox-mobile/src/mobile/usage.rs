//! The phone's Usage screen for the open conversation.
//!
//! The screen reads only the replica's signed transcript usage and the
//! account-limit windows the host already reported. It sends nothing, so it
//! neither refreshes limits nor writes a setting. A fixed binding to the
//! pairing, scope and thread that opened it keeps a later selection, route
//! change or unpair from showing another conversation's numbers.

use super::{Mobile, Screen, button, scroll};
use crate::{
    arcade::{self, Palette, Tone},
    session_usage::{self, Snapshot},
};
use gpui::{
    AnyElement, Context, IntoElement, ParentElement as _, Styled as _, Window, div,
    prelude::FluentBuilder as _, rgb,
};
use gpui_component::{ActiveTheme as _, button::Button, progress::Progress};

pub(crate) use crate::session_usage::Binding;

fn epoch_seconds() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs() as i64)
}

/// The store this screen is bound to still describes the conversation it was
/// opened from.
fn bound(app: &Mobile) -> Option<&Binding> {
    let binding = app.usage_open.as_ref()?;
    let pairing_id = app.client.as_ref()?.local_pairing_id();
    binding
        .matches(pairing_id, app.scope.as_ref(), app.owner())
        .then_some(binding)
}

fn snapshot(app: &Mobile, now: i64) -> Option<Snapshot> {
    let binding = bound(app)?;
    let store = app.store()?;
    let usage = store
        .transcript(binding.thread())
        .and_then(|transcript| transcript.usage.as_ref());
    Some(session_usage::read(
        usage,
        &store.profile().route,
        &store.usage.limits,
        now,
    ))
}

fn title(app: &Mobile) -> Option<String> {
    let binding = bound(app)?;
    let store = app.store()?;
    Some(store.catalog_row(binding.thread()).map_or_else(
        || "Current conversation".into(),
        |row| session_usage::bounded(row.title(), 60),
    ))
}

/// The compact entry above the transcript. It is always present for an open
/// conversation. At large text sizes on a narrow screen, keep the visual
/// label short enough to fit alongside the other conversation details.
pub(super) fn entry(app: &Mobile, compact: bool, cx: &mut Context<Mobile>) -> Option<Button> {
    if app.screen != Screen::Conversation || app.owner().is_none() {
        return None;
    }
    let store = app.store()?;
    let thread = app.owner()?;
    let usage = store
        .transcript(thread)
        .and_then(|transcript| transcript.usage.as_ref());
    let label = session_usage::read(
        usage,
        &store.profile().route,
        &store.usage.limits,
        epoch_seconds(),
    )
    .entry_label();
    let entry = if compact {
        button("session-usage", "Usage").accessibility_label(label)
    } else {
        button("session-usage", label)
    };
    Some(entry.on_click(cx.listener(|app, _, window, cx| open(app, window, cx))))
}

pub(crate) fn open(app: &mut Mobile, window: &mut Window, cx: &mut Context<Mobile>) {
    let (Some(scope), Some(thread)) = (app.scope.clone(), app.owner().map(str::to_owned)) else {
        return;
    };
    let Some(client) = &app.client else { return };
    app.usage_open = Some(Binding::new(
        client.local_pairing_id().to_owned(),
        scope,
        thread,
    ));
    app.navigate(Screen::Usage, window, cx);
}

fn muted(text: impl Into<gpui::SharedString>, cx: &Context<Mobile>) -> gpui::Div {
    div()
        .text_sm()
        .text_color(cx.theme().muted_foreground)
        .child(text.into())
}

fn metric(
    label: impl Into<gpui::SharedString>,
    value: impl Into<gpui::SharedString>,
    cx: &Context<Mobile>,
) -> gpui::Div {
    let palette = Palette::get(cx);
    div()
        .flex()
        .flex_wrap()
        .justify_between()
        .items_center()
        .gap_2()
        .child(
            div()
                .text_sm()
                .text_color(rgb(palette.muted))
                .child(label.into()),
        )
        .child(
            div()
                .font_family(cx.theme().mono_font_family.clone())
                .text_sm()
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .child(value.into()),
        )
}

pub(crate) fn screen(app: &Mobile, cx: &mut Context<Mobile>) -> impl IntoElement {
    let palette = Palette::get(cx);
    let now = epoch_seconds();
    let snapshot = snapshot(app, now);
    let title = title(app);
    let route = app
        .store()
        .map(|store| session_usage::bounded(&store.profile().route.label(), 48));
    let mut view = scroll("session-usage");
    let Some(snapshot) = snapshot else {
        return view
            .child(arcade::card(palette).child(muted("This conversation is no longer open.", cx)));
    };
    if title.is_some() || route.is_some() {
        view = view.child(
            arcade::card(palette)
                .when_some(title, |card, title| {
                    card.child(
                        div()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .truncate()
                            .child(title),
                    )
                })
                .when_some(route, |card, route| {
                    card.child(
                        div()
                            .font_family(cx.theme().mono_font_family.clone())
                            .text_xs()
                            .truncate()
                            .text_color(rgb(palette.muted))
                            .child(route),
                    )
                }),
        );
    }
    if let Some(tokens) = &snapshot.tokens {
        if let Some(context) = &tokens.context {
            let tone = if context.percent >= 85.0 {
                Tone::Warning
            } else {
                Tone::Accent
            };
            view = view
                .child(arcade::section_rule(palette, "CONTEXT WINDOW", cx))
                .child(
                    arcade::card(palette)
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .justify_between()
                                .gap_2()
                                .child(arcade::eyebrow(palette, tone, "CONTEXT", cx))
                                .child(arcade::status_pill(
                                    palette,
                                    tone,
                                    format!("{:.0}% USED", context.percent),
                                    cx,
                                )),
                        )
                        .child(
                            Progress::new("usage-context")
                                .color(rgb(tone.color(palette)))
                                .value(context.percent as f32),
                        )
                        .child(muted(
                            format!(
                                "{} of {} tokens",
                                session_usage::compact(context.used),
                                session_usage::compact(context.window)
                            ),
                            cx,
                        )),
                );
        }
        view = view
            .child(arcade::section_rule(palette, "TOKEN USAGE", cx))
            .child(
                arcade::card(palette)
                    .child(metric(
                        "Total tokens",
                        session_usage::format_count(tokens.total),
                        cx,
                    ))
                    .child(metric(
                        "Input",
                        session_usage::format_count(tokens.input),
                        cx,
                    ))
                    .child(metric(
                        "Output",
                        session_usage::format_count(tokens.output),
                        cx,
                    )),
            );
    } else {
        view = view.child(arcade::card(palette).child(muted(
            "No token usage reported for this conversation yet.",
            cx,
        )));
    }
    if !snapshot.limits.is_empty() {
        view = view.child(arcade::section_rule(palette, "ACCOUNT LIMITS", cx));
        for (index, limit) in snapshot.limits.iter().enumerate() {
            let tone = if limit.used_percent >= 85 {
                Tone::Warning
            } else {
                Tone::Accent
            };
            view = view.child(
                arcade::card(palette)
                    .child(metric(
                        limit.label.clone(),
                        format!("{}%", limit.used_percent),
                        cx,
                    ))
                    .child(
                        Progress::new(("usage-limit", index))
                            .color(rgb(tone.color(palette)))
                            .value(limit.used_percent as f32),
                    )
                    .when_some(limit.resets.clone(), |card, resets| {
                        card.child(muted(resets, cx))
                    }),
            );
        }
    }
    view
}
