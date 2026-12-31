//! What opens over the workbench: one thing at a time, and the keyboard goes back
//! to where it was when that closes. Also the list of keyboard shortcuts.
use super::*;
use crate::kit::{OVERLAY_RADIUS, SPACE_L, SPACE_M};
use ox_desk_core::keys::{self, BINDINGS, Command};

/// The heading a shortcut is listed under.
fn group(command: Command) -> &'static str {
    match command {
        Command::Palette
        | Command::New
        | Command::Next
        | Command::Previous
        | Command::Sidebar
        | Command::Settings
        | Command::Shortcuts => "MOVE AROUND",
        Command::Composer
        | Command::TerminalOrComposer
        | Command::Find
        | Command::Stop
        | Command::Changes => "CONVERSATION",
        Command::Answer(_) | Command::SubmitAnswers => "ANSWER A REQUEST",
    }
}

/// Every heading of the list, with its keys and what they do.
fn shortcut_groups() -> Vec<(&'static str, Vec<(String, &'static str)>)> {
    let mut groups: Vec<(&'static str, Vec<(String, &'static str)>)> = Vec::new();
    for binding in BINDINGS {
        let title = group(binding.command);
        // The binding's own chord: one command can have two.
        let keys = keys::keys(binding.chord, cfg!(target_os = "macos"));
        let row = (keys, binding.description);
        match groups.iter_mut().find(|(name, _)| *name == title) {
            Some((_, rows)) => rows.push(row),
            None => groups.push((title, vec![row])),
        }
    }
    let plain = |rows: &[(&str, &'static str)]| {
        rows.iter()
            .map(|(key, action)| (key.to_string(), *action))
            .collect()
    };
    groups.push(("THREAD LIST", plain(keys::THREAD_LIST)));
    groups.push(("EVERYWHERE", plain(keys::EVERYWHERE)));
    groups
}

impl Host {
    /// A picker, a game or the shortcut list is over the workbench and takes its
    /// own Escape.
    pub(super) fn covered(&self) -> bool {
        self.model_picker.is_some()
            || self.cabinet.is_some()
            || self.shortcut_list.is_some()
            || self.pending_worktree_start.is_some()
    }

    /// Close what is open over the workbench and remember where the keyboard was
    /// before it, for `end_overlay`. A game is paused and kept.
    pub(super) fn begin_overlay(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let open = self.covered() || self.palette.is_some();
        if !open || self.before_overlay.is_none() {
            self.before_overlay = window.focused(cx);
        }
        self.hide_palette(cx);
        self.model_picker = None;
        self.agent_picker = false;
        self.shortcut_list = None;
        self.pending_worktree_start = None;
        if let Some((cabinet, _)) = self.cabinet.take() {
            let left = cabinet.read(cx).left();
            self.keep_run(&left);
        }
    }

    /// What was open has closed: put the keyboard back.
    pub(super) fn end_overlay(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(focus) = self.before_overlay.take() {
            window.focus(&focus, cx);
        }
        cx.notify();
    }

    pub(super) fn close_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.model_picker = None;
        self.agent_picker = false;
        self.end_overlay(window, cx);
    }

    /// Close the picker or the game that is on top.
    pub(super) fn close_top_overlay(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.pending_worktree_start.take().is_some() {
            self.end_overlay(window, cx);
        } else if !self.leave_cabinet(window, cx) {
            self.close_picker(window, cx);
        }
    }

    /// Leave a name field in the sidebar without saving, back to the list.
    pub(super) fn cancel_sidebar_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.sidebar_edit = None;
        window.focus(&self.list_focus, cx);
        cx.notify();
    }

    pub(super) fn toggle_shortcut_list(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.shortcut_list.take().is_some() {
            self.end_overlay(window, cx);
            return;
        }
        self.close_drawer(window, cx);
        self.begin_overlay(window, cx);
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        self.shortcut_list = Some(focus);
        cx.notify();
    }

    pub(super) fn shortcut_overlay(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement + use<>> {
        let focus = self.shortcut_list.as_ref()?;
        let p = Palette::get(cx);
        let groups = shortcut_groups().into_iter().map(|(title, rows)| {
            col()
                .gap(px(SPACE_XS))
                .child(crate::kit::micro_label(p, title))
                .children(rows.into_iter().map(|(key, action)| {
                    row()
                        .w_full()
                        .min_w_0()
                        .gap(px(SPACE_M))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(p.text(Step::Ui))
                                .text_color(rgb(p.fg))
                                .child(action),
                        )
                        .child(crate::kit::keycap(p, key))
                }))
        });
        Some(
            div()
                .absolute()
                .inset_0()
                .occlude()
                .bg(black().opacity(0.58))
                .flex()
                .justify_center()
                .items_start()
                .py(px(32.))
                .px_2()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|s, _, w, cx| s.toggle_shortcut_list(w, cx)),
                )
                .child(
                    col()
                        .id("keyboard-shortcuts")
                        .track_focus(focus)
                        .w_full()
                        .max_w(px(600.))
                        .max_h((window.viewport_size().height - px(112.)).max(px(160.)))
                        .overflow_y_scroll()
                        .p(px(SPACE_L))
                        .gap(px(SPACE_L))
                        .bg(rgb(p.panel))
                        .border_1()
                        .border_color(rgb(p.line_strong))
                        .rounded(px(OVERLAY_RADIUS))
                        .shadow_lg()
                        .occlude()
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .child(
                            row()
                                .flex_shrink_0()
                                .justify_between()
                                .child(
                                    div()
                                        .text_size(p.text(Step::Title))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .child("Keyboard shortcuts"),
                                )
                                .child(crate::kit::icon_button(
                                    p,
                                    "close-keyboard-shortcuts",
                                    "×",
                                    "Close",
                                    cx.listener(|s, _, w, cx| s.toggle_shortcut_list(w, cx)),
                                )),
                        )
                        .children(groups),
                ),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::{BINDINGS, shortcut_groups};
    use ox_desk_core::keys::{EVERYWHERE, THREAD_LIST};

    #[test]
    fn the_list_has_every_shortcut_once_under_its_heading() {
        let groups = shortcut_groups();
        let rows: usize = groups.iter().map(|(_, rows)| rows.len()).sum();
        assert_eq!(rows, BINDINGS.len() + THREAD_LIST.len() + EVERYWHERE.len());
        let titles: std::collections::HashSet<_> = groups.iter().map(|(t, _)| *t).collect();
        assert_eq!(titles.len(), groups.len());
        assert!(groups.iter().all(|(_, rows)| {
            rows.iter()
                .all(|(key, action)| !key.is_empty() && !action.is_empty())
        }));
    }
}
