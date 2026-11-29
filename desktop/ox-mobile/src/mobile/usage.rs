//! The phone's Usage screen for the open conversation.
//!
//! The screen reads only the replica's signed transcript usage and the
//! account-limit windows the host already reported. It sends nothing, so it
//! neither refreshes limits nor writes a setting. A fixed binding to the
//! pairing, scope and thread that opened it keeps a later selection, route
//! change or unpair from showing another conversation's numbers.

use super::{Mobile, Screen, button, column, scroll};
use crate::session_usage::{self, Snapshot};
use gpui::{
    Context, IntoElement, ParentElement as _, Styled as _, Window, div, prelude::FluentBuilder as _,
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

fn metric(label: impl Into<gpui::SharedString>, value: impl Into<gpui::SharedString>) -> gpui::Div {
    div()
        .flex()
        .justify_between()
        .items_center()
        .gap_2()
        .child(div().text_sm().child(label.into()))
        .child(
            div()
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .child(value.into()),
        )
}

pub(crate) fn screen(app: &Mobile, cx: &mut Context<Mobile>) -> impl IntoElement {
    let now = epoch_seconds();
    let snapshot = snapshot(app, now);
    let title = title(app);
    let route = app
        .store()
        .map(|store| session_usage::bounded(&store.profile().route.label(), 48));
    let mut view = scroll("session-usage");
    let Some(snapshot) = snapshot else {
        return view.child(muted("This conversation is no longer open.", cx));
    };
    if let Some(title) = title {
        view = view.child(
            div()
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .truncate()
                .child(title),
        );
    }
    if let Some(route) = route {
        view = view.child(muted(route, cx));
    }
    if let Some(tokens) = &snapshot.tokens {
        if let Some(context) = &tokens.context {
            view = view.child(
                column()
                    .p_2()
                    .rounded_md()
                    .bg(cx.theme().secondary)
                    .gap_2()
                    .child(
                        div()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .child("Context"),
                    )
                    .child(metric("Used", format!("{:.0}%", context.percent)))
                    .child(
                        Progress::new("usage-context")
                            .color(cx.theme().primary)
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
        view = view.child(
            column()
                .p_2()
                .rounded_md()
                .bg(cx.theme().secondary)
                .gap_1()
                .child(metric("Total tokens", tokens.total.to_string()))
                .child(metric("Input", tokens.input.to_string()))
                .child(metric("Output", tokens.output.to_string())),
        );
    } else {
        view = view.child(muted(
            "No token usage reported for this conversation yet.",
            cx,
        ));
    }
    if !snapshot.limits.is_empty() {
        view = view.child(
            div()
                .mt_2()
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .child("Account limits"),
        );
        for (index, limit) in snapshot.limits.iter().enumerate() {
            view = view
                .child(metric(
                    limit.label.clone(),
                    format!("{}%", limit.used_percent),
                ))
                .child(
                    Progress::new(("usage-limit", index))
                        .color(cx.theme().primary)
                        .value(limit.used_percent as f32),
                )
                .when_some(limit.resets.clone(), |view, resets| {
                    view.child(muted(resets, cx))
                });
        }
    }
    view
}
