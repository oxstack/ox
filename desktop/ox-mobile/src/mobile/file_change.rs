//! Showing the patch a transcript FileChange row already holds.
//!
//! An inline expansion was the alternative. A patch is wide and multi-line, so
//! inside the virtualized conversation it would need either soft-wrapped code
//! or a nested scroll area, and every row would have to be remeasured when it
//! opened. A full-width screen is the legible phone layout: the code gets the
//! whole width with its own horizontal pan, while the conversation's list
//! state, scroll position and draft stay untouched underneath. Back returns to
//! the same conversation.
//!
//! Nothing here reads the host, the disk or the network. The screen resolves
//! the tapped row from the open `Store` again on every frame, and only while
//! the row's scope and thread are still the ones on screen.
use super::{Mobile, Screen, button, column};
use crate::patch;
use gpui::{
    AnyElement, App, Context, InteractiveElement as _, IntoElement, ParentElement as _,
    SharedString, StatefulInteractiveElement as _, Styled as _, WeakEntity, Window, div, px,
};
use gpui_component::{ActiveTheme as _, Theme};
use ox_desk_core::{
    host_protocol::Scope,
    transcript::{ItemKey, item::FileChange},
};

/// The row that opened the patch screen.
///
/// The scope is part of the selection so a route or project change, or a
/// reconnect to another host, cannot leave a row from the previous session on
/// screen. The row itself is resolved from the current transcript by key; a
/// replacement or a removal drops the selection instead of showing stale data.
#[derive(Clone, PartialEq, Eq)]
pub(super) struct Selection {
    scope: Scope,
    thread: String,
    key: ItemKey,
}

/// The whole patch row: a 44pt minimum tap target with the status, file count
/// and each path as plain text. The full path and patch are on the detail
/// screen, so the conversation row truncates each path rather than growing to
/// an unpredictable height.
pub(super) fn transcript_row(
    app: &Mobile,
    key: &ItemKey,
    status: &str,
    changes: &[FileChange],
    weak: &WeakEntity<Mobile>,
    theme: &Theme,
) -> AnyElement {
    let muted = theme.muted_foreground;
    let files = match changes.len() {
        1 => "1 file".to_owned(),
        count => format!("{count} files"),
    };
    let action = if changes.is_empty() {
        "View details"
    } else {
        "View patch"
    };
    let mut contents = column()
        .gap_1()
        .child(
            div()
                .flex()
                .justify_between()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .text_xs()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .child("Files"),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(muted)
                        .child(format!("{action} ›")),
                ),
        )
        .child(
            div()
                .text_xs()
                .text_color(muted)
                .child(format!("{status} · {files}")),
        );
    if changes.is_empty() {
        contents = contents.child(
            div()
                .text_xs()
                .text_color(muted)
                .child("No files recorded."),
        );
    } else {
        contents = contents.children(changes.iter().map(|change| {
            div()
                .w_full()
                .min_w_0()
                .truncate()
                .text_sm()
                .child(change.path.clone())
        }));
    }

    let selection = app
        .scope
        .clone()
        .zip(app.owner().map(str::to_owned))
        .map(|(scope, thread)| Selection {
            scope,
            thread,
            key: key.clone(),
        });
    let Some(selection) = selection else {
        // A FileChange only appears under a selected thread; without one there
        // is nowhere to navigate and the rows stay readable on their own.
        return contents.into_any_element();
    };

    let id = (
        gpui::ElementId::from("file-change"),
        SharedString::from(format!("{}:{}", selection.key.turn, selection.key.item)),
    );
    let accessible = format!("Files, {files}, {status}. {action}.");
    div()
        .id(id)
        .w_full()
        .min_w_0()
        .min_h(px(44.))
        .p_2()
        .rounded_md()
        .bg(theme.secondary)
        .hover(|this| this.bg(theme.secondary_hover))
        .focus(|this| this.bg(theme.secondary_hover))
        .cursor_pointer()
        .role(gpui::Role::Button)
        .aria_label(accessible)
        .tab_stop(true)
        .focusable()
        .on_click({
            let weak = weak.clone();
            let selection = selection.clone();
            move |_, window: &mut Window, cx: &mut App| {
                open(&weak, &selection, window, cx);
            }
        })
        .on_a11y_action(gpui::AccessibleAction::Click, {
            let weak = weak.clone();
            move |_, window: &mut Window, cx: &mut App| {
                open(&weak, &selection, window, cx);
            }
        })
        .child(contents)
        .into_any_element()
}

fn open(weak: &WeakEntity<Mobile>, selection: &Selection, window: &mut Window, cx: &mut App) {
    if let Some(app) = weak.upgrade() {
        let selection = selection.clone();
        app.update(cx, |app, cx| app.show_file_change(selection, window, cx));
    }
}

impl Mobile {
    /// The row was tapped. Re-check that it still belongs to the paired
    /// session's current scope and thread before showing it.
    pub(super) fn show_file_change(
        &mut self,
        selection: Selection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.file_change_entry(&selection).is_none() {
            return;
        }
        self.file_change = Some(selection);
        self.navigate(Screen::FileChange, window, cx);
    }

    /// Resolve the selection against the live store, never a copy made when
    /// the row was tapped.
    pub(super) fn file_change_entry<'a>(
        &'a self,
        selection: &Selection,
    ) -> Option<(&'a str, &'a [FileChange])> {
        if self.scope.as_ref() != Some(&selection.scope) {
            return None;
        }
        if self.owner() != Some(selection.thread.as_str()) {
            return None;
        }
        let transcript = self.store()?.transcript(&selection.thread)?;
        match &transcript.entry(&selection.key)?.item {
            ox_desk_core::transcript::item::Item::FileChange { status, changes } => {
                Some((status.as_str(), changes.as_slice()))
            }
            _ => None,
        }
    }

    pub(super) fn selected_file_change(&self) -> Option<(&str, &[FileChange])> {
        self.file_change_entry(self.file_change.as_ref()?)
    }

    /// Called after a store update. A changed scope, thread, archive or
    /// replaced entry drops the screen instead of leaving stale patch data
    /// under the header.
    pub(super) fn reconcile_file_change(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.screen != Screen::FileChange {
            return;
        }
        let current = self
            .file_change
            .as_ref()
            .is_some_and(|selection| self.file_change_entry(selection).is_some());
        if !current {
            self.file_change = None;
            self.navigate(Screen::Conversation, window, cx);
        }
    }

    pub(super) fn close_file_change(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.file_change = None;
        self.navigate(Screen::Conversation, window, cx);
    }

    /// The patch screen. The detail is a plain, full-width text layout: a long
    /// line pans horizontally, and the whole screen scrolls vertically. The
    /// conversation list and draft are not touched, so Back returns to them.
    pub(super) fn file_change_screen(&self, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let screen_id = self.file_change.as_ref().map_or_else(
            || "empty".to_owned(),
            |selection| format!("{}:{}", selection.thread, selection.key.item),
        );
        let mut view = column()
            .id((
                gpui::ElementId::from("file-change-screen"),
                SharedString::from(screen_id),
            ))
            .flex_1()
            .overflow_y_scroll();
        if let Some((status, changes)) = self.selected_file_change() {
            view = view.child(
                div()
                    .text_sm()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .child(format!("Files · {status}")),
            );
            if changes.is_empty() {
                view = view.child(
                    div()
                        .text_sm()
                        .text_color(muted)
                        .child("This change records no files."),
                );
            } else {
                view = view.children(
                    changes
                        .iter()
                        .enumerate()
                        .map(|(index, change)| patch_card(index, change, cx, muted)),
                );
            }
        } else {
            view = view
                .child(
                    div()
                        .text_sm()
                        .text_color(muted)
                        .child("This file change is no longer in the open session."),
                )
                .child(
                    button("file-change-close", "Back to conversation").on_click(
                        cx.listener(|app, _, window, cx| app.close_file_change(window, cx)),
                    ),
                );
        }
        view.into_any_element()
    }
}

fn patch_card(
    index: usize,
    change: &FileChange,
    cx: &mut Context<Mobile>,
    muted: gpui::Hsla,
) -> AnyElement {
    let excerpt = patch::excerpt(&change.diff);
    let hidden = excerpt.hidden;
    let mono = cx.theme().mono_font_family.clone();
    let background = cx.theme().background;
    let path = div()
        .id((
            gpui::ElementId::from("file-change-path"),
            SharedString::from(format!("{index}:{}", change.path)),
        ))
        .w_full()
        .min_w_0()
        .overflow_x_scroll()
        .p_2()
        .rounded_md()
        .bg(background)
        .font_family(mono.clone())
        .text_sm()
        .whitespace_nowrap()
        .child(change.path.clone());
    let mut card = column()
        .p_2()
        .rounded_md()
        .bg(cx.theme().secondary)
        .child(path);
    if excerpt.text.is_empty() {
        card = card.child(
            div()
                .text_xs()
                .text_color(muted)
                .child("No patch text for this file."),
        );
    } else {
        // A patch that fits is handed over as an Arc clone, not copied. Only a
        // truncated patch has already been copied into its bounded excerpt.
        let patch_text = if hidden.is_some() {
            SharedString::from(excerpt.text.into_owned())
        } else {
            SharedString::from(change.diff.clone())
        };
        card = card.child(
            div()
                .id((
                    gpui::ElementId::from("file-change-patch"),
                    SharedString::from(format!("{index}:{}", change.path)),
                ))
                .w_full()
                .min_w_0()
                .overflow_x_scroll()
                .p_2()
                .rounded_md()
                .bg(background)
                .font_family(mono)
                .text_sm()
                .whitespace_nowrap()
                .child(patch_text),
        );
    }
    if let Some(hidden) = hidden {
        card = card.child(
            div()
                .text_xs()
                .text_color(muted)
                .child(format!("Showing the start and end of the patch; {hidden}.")),
        );
    }
    card.into_any_element()
}
