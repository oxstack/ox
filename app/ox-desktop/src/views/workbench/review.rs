//! OX Arcade code review workspace: Turn · Uncommitted · Branch · Workers scopes,
//! Unified / Split side-by-side diff, bounded syntax highlighting, external IDE
//! `:line:col` + SSH openers, and multi-hunk inline review notes.
use super::Workbench;
use crate::appearance::Step;
use crate::{
    appearance::{Palette, mix},
    kit::{
        DropdownMenu, button, choice_button, col, field, input, micro_label, row,
        selectable::{self, Surface},
        small,
    },
};
use gpui::{prelude::FluentBuilder, *};
use gpui_component::{ActiveTheme, input::InputState, menu::PopupMenu};
use ox_desk_core::{
    actions::Action,
    host_protocol::{GitDiffFile, GitDiffScope},
    transcript::item::FileChange,
};
use std::{collections::HashMap, path::PathBuf};
mod boards;
mod patch;
mod tour;
use patch::{Excerpt, Selection, SplitCell, SplitKind, SplitRow};

type FileKey = (String, String, String);

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) enum ReviewScope {
    #[default]
    Turn,
    Uncommitted,
    Branch,
    Workers,
}

impl ReviewScope {
    const ALL: [(Self, &'static str, &'static str); 4] = [
        (Self::Turn, "review-scope-turn", "Turn"),
        (Self::Uncommitted, "review-scope-uncommitted", "Uncommitted"),
        (Self::Branch, "review-scope-branch", "Branch"),
        (Self::Workers, "review-scope-workers", "Workers"),
    ];
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) enum DiffLayout {
    #[default]
    Unified,
    Split,
}

fn turn_label(ordinal: usize, partial: bool, files: usize, plan: bool) -> String {
    let turn = if partial { "Loaded turn" } else { "Turn" };
    match files {
        0 => format!("{turn} {ordinal} · Plan"),
        count => {
            let noun = if count == 1 { "file" } else { "files" };
            let plan = if plan { " + plan" } else { "" };
            format!("{turn} {ordinal} · {count} {noun}{plan}")
        }
    }
}

/// One review diff line's ink and row tint, matching the transcript's diff.
fn diff_line_style(line: &str, p: Palette) -> (Option<u32>, Option<u32>) {
    if line.starts_with("+++") || line.starts_with("---") {
        (None, None)
    } else if line.starts_with('+') {
        (Some(p.success), Some(mix(p.panel, p.success, 12)))
    } else if line.starts_with('-') {
        (Some(p.error), Some(mix(p.panel, p.error, 12)))
    } else if line.starts_with("@@") {
        (Some(p.muted), None)
    } else {
        (None, None)
    }
}

fn working_tree_note_key(turn: Option<&str>) -> String {
    turn.map_or_else(
        || "git:uncommitted".into(),
        |turn| format!("git:checkpoint:{turn}"),
    )
}

#[cfg(test)]
mod tests {
    #[test]
    fn checkpoint_notes_are_distinct_from_head_and_from_other_turns() {
        use super::working_tree_note_key as key;
        assert_ne!(key(Some("a")), key(None));
        assert_ne!(key(Some("a")), key(Some("b")));
    }
    use super::{Palette, diff_line_style};

    #[test]
    fn review_diff_uses_the_transcript_semantic_inks_and_tints() {
        let p = Palette::default();
        assert_eq!(
            diff_line_style("+added", p),
            (
                Some(p.success),
                Some(crate::appearance::mix(p.panel, p.success, 12))
            )
        );
        assert_eq!(
            diff_line_style("-removed", p),
            (
                Some(p.error),
                Some(crate::appearance::mix(p.panel, p.error, 12))
            )
        );
        assert_eq!(diff_line_style("@@ -1 +1 @@", p), (Some(p.muted), None));
        assert_eq!(diff_line_style("+++ b/file", p), (None, None));
        assert_eq!(diff_line_style("--- a/file", p), (None, None));
        assert_eq!(diff_line_style(" context", p), (None, None));
    }
}

struct FileSelection {
    key: FileKey,
    staged: Vec<Excerpt>,
    range: Option<Selection>,
}

#[derive(Default)]
pub(super) struct ReviewPane {
    scroll: ScrollHandle,
    pub(super) watch: Option<Task<()>>,
    jump: Option<(
        String,
        ox_desk_core::review_guide::ReviewGuideStep,
        ScrollAnchor,
    )>,
    fleet_input: HashMap<String, Entity<InputState>>,
    chat_input: HashMap<String, Entity<InputState>>,
    pub(super) open: bool,
    pub(super) scope: ReviewScope,
    pub(super) diff_layout: DiffLayout,
    checkpoint: Option<(String, String)>,
    pub(super) restore_target: Option<(String, String)>,
    inspecting: bool,
    branch_base: Option<String>,
    worker_job: Option<String>,
    close_button: Option<FocusHandle>,
    previous_focus: Option<FocusHandle>,
    pinned: HashMap<String, String>,
    /// Open files, with how many pages of each patch are shown.
    expanded: HashMap<FileKey, usize>,
    selection: Option<FileSelection>,
    note_input: Option<Entity<InputState>>,
}

struct DisplayFile<'a> {
    path: &'a str,
    patches: Vec<&'a FileChange>,
    status: Option<&'a str>,
    summary: Option<&'a str>,
    stats_override: Option<(usize, usize)>,
}

fn review_turn_menu(
    mut menu: PopupMenu,
    owner: &str,
    selected: &str,
    view: &WeakEntity<Workbench>,
    cx: &App,
) -> PopupMenu {
    let Some(entity) = view.upgrade() else {
        return menu;
    };
    let Some(transcript) = entity
        .read(cx)
        .store
        .as_ref()
        .filter(|store| store.selected() == Some(owner))
        .and_then(|store| store.transcript(owner))
    else {
        return menu;
    };
    menu = menu.scrollable(true);
    for (ordinal, id, review) in transcript.reviews.content_turns() {
        let label = turn_label(
            ordinal,
            transcript.has_older(),
            review.file_groups().len(),
            review.has_plan(),
        );
        let thread = owner.to_owned();
        let turn = id.to_owned();
        let view = view.clone();
        menu = menu.item(
            crate::kit::menu_item(label)
                .checked(id == selected)
                .on_click(move |_, _, cx| {
                    let _ = view.update(cx, |s, cx| {
                        s.select_review_turn(&thread, &turn, cx);
                    });
                }),
        );
    }
    menu
}

impl Workbench {
    fn ensure_review_note_input(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<InputState> {
        if let Some(existing) = &self.review.note_input {
            return existing.clone();
        }
        let created = field("", "Add review note…", false, window, cx);
        self.review.note_input = Some(created.clone());
        created
    }

    fn clear_review_note(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.review.selection = None;
        if let Some(editor) = &self.review.note_input {
            editor.update(cx, |state, cx| {
                state.set_value(String::new(), window, cx);
            });
        }
    }

    /// Dismiss an active inline review note / line selection before closing the
    /// review workspace itself on `Escape`.
    pub(super) fn dismiss_active_review_note(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let active = self.review.selection.is_some()
            || self
                .review
                .note_input
                .as_ref()
                .is_some_and(|ed| !ed.read(cx).value().is_empty());
        if !active {
            return false;
        }
        let note_had_focus = self
            .review
            .note_input
            .as_ref()
            .is_some_and(|ed| ed.read(cx).focus_handle(cx).is_focused(window));
        self.clear_review_note(window, cx);
        if note_had_focus && let Some(close) = &self.review.close_button {
            close.focus(window, cx);
        }
        cx.notify();
        true
    }

    fn current_git_diff_request(&self) -> Option<GitDiffScope> {
        match self.review.scope {
            ReviewScope::Turn => None,
            ReviewScope::Uncommitted if self.review.inspecting => self
                .review
                .checkpoint
                .as_ref()
                .map(|(_, turn)| GitDiffScope::Checkpoint { turn: turn.clone() }),
            ReviewScope::Uncommitted => Some(GitDiffScope::Uncommitted),
            ReviewScope::Branch => Some(GitDiffScope::Branch {
                base: self.review.branch_base.clone(),
            }),
            ReviewScope::Workers => Some(GitDiffScope::WorkerResult {
                job_id: self.review.worker_job.clone(),
            }),
        }
    }

    fn select_review_scope(
        &mut self,
        next: ReviewScope,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let supports = self
            .store
            .as_ref()
            .is_some_and(|s| s.supports_git_diff_scopes());
        let effective = if supports { next } else { ReviewScope::Turn };
        self.review.restore_target = None;
        self.review.inspecting = false;
        self.review.jump = None;
        self.review.scope = effective;
        self.clear_review_note(window, cx);
        if let Some(req) = self.current_git_diff_request() {
            self.fetch_review_git_diff(req, cx);
        }
        cx.notify();
    }

    fn fetch_review_git_diff(&mut self, req: GitDiffScope, cx: &mut Context<Self>) {
        let Some(store) = self.store.as_mut() else {
            return;
        };
        if !store.supports_git_diff_scopes() {
            return;
        }
        let owner = store.selected().map(str::to_owned);
        let _ = store.request_git_diff(owner, req);
        cx.notify();
    }

    fn set_diff_layout(&mut self, layout: DiffLayout, cx: &mut Context<Self>) {
        if self.review.diff_layout == layout {
            return;
        }
        self.review.diff_layout = layout;
        if layout == DiffLayout::Split && self.review_width < 520 {
            let max_width = f32::from(self.pane_width - px(465.)).clamp(230., 860.) as u32;
            if max_width >= 480 {
                self.review_width = 580.min(max_width);
                self.review_layout_changed(cx);
            }
        }
        cx.notify();
    }

    fn select_review_turn(&mut self, owner: &str, turn: &str, cx: &mut Context<Self>) {
        let Some((_, latest, _)) = self
            .store
            .as_ref()
            .filter(|store| store.selected() == Some(owner))
            .and_then(|store| store.transcript(owner))
            .and_then(|transcript| transcript.reviews.content_turns().next())
        else {
            return;
        };
        // A newer review may have arrived while the menu was open. Honor the
        // row the user clicked, and follow live changes when it is still latest.
        self.review.restore_target = None;
        if latest == turn {
            self.review.pinned.remove(owner);
        } else {
            self.review.pinned.insert(owner.to_owned(), turn.to_owned());
        }
        self.review.selection = None;
        cx.notify();
    }

    pub(super) fn review_layout_changed(&self, cx: &mut Context<Self>) {
        cx.emit(super::CatalogChanged);
    }

    pub(in crate::views) fn toggle_review(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self
            .store
            .as_ref()
            .is_some_and(|s| s.selected().and_then(|id| s.transcript(id)).is_some())
        {
            self.review.restore_target = None;
            self.review.open = !self.review.open;
            if self.review.open {
                let _ = self.ensure_review_note_input(window, cx);
                self.review.previous_focus = window.focused(cx);
                let close = self
                    .review
                    .close_button
                    .get_or_insert_with(|| cx.focus_handle());
                close.focus(window, cx);
                if let Some(req) = self.current_git_diff_request() {
                    self.fetch_review_git_diff(req, cx);
                }
            } else if let Some(previous) = self.review.previous_focus.take() {
                previous.focus(window, cx);
            }
            self.review.selection = None;
            self.review_layout_changed(cx);
            cx.notify();
        }
    }

    pub(in crate::views) fn open_turn_review(
        &mut self,
        owner: &str,
        turn: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(store) = &self.store else {
            return;
        };
        if store.selected() != Some(owner)
            || store
                .transcript(owner)
                .and_then(|t| t.reviews.get(turn))
                .is_none()
        {
            return;
        }
        self.review.restore_target = None;
        self.review.inspecting = false;
        self.review.scope = ReviewScope::Turn;
        self.review.pinned.insert(owner.into(), turn.into());
        self.review.selection = None;
        if !self.review.open {
            self.toggle_review(window, cx);
        } else {
            let _ = self.ensure_review_note_input(window, cx);
            cx.notify();
        }
    }

    fn active_review_checkout_root(&self) -> PathBuf {
        if let Some(store) = self.store.as_ref() {
            if self.review.scope == ReviewScope::Workers
                && let Some(owner) = store.selected()
            {
                let expected_req = GitDiffScope::WorkerResult {
                    job_id: self.review.worker_job.clone(),
                };
                if let Some(state) = store
                    .git_diff_state()
                    .filter(|st| st.thread.as_deref() == Some(owner) && st.request == expected_req)
                    && let Some(view) = state.view.as_ref()
                {
                    if let Some(root) = view.checkout_root.as_ref() {
                        return root.clone();
                    }
                    if let Some(worker_id) = self
                        .review
                        .worker_job
                        .as_deref()
                        .or(view.selected_worker.as_deref())
                        && let Some(worker_row) = store.threads().iter().find(|row| {
                            row.parent_thread_id.as_deref() == Some(owner)
                                && store
                                    .origin(&row.id)
                                    .is_some_and(|o| o.job_id.to_string() == worker_id)
                        })
                    {
                        return worker_row.cwd.clone();
                    }
                }
            }
            if let Some(selected) = store.selected()
                && let Some(row) = store.catalog_row(selected)
            {
                return row.cwd.clone();
            }
        }
        self.project.clone()
    }

    fn open_review_file_in_ide(&self, rel_or_abs: &str, line: Option<usize>, cx: &mut App) {
        let ide = crate::app::ide::current(cx);
        let editor = ide.editor;
        let base_root = self.active_review_checkout_root();
        let resolved =
            match crate::platform::ide::resolve_workspace_target_path(&base_root, rel_or_abs) {
                Ok(path) => path,
                Err(err) => {
                    eprintln!("ox-desktop: {err}");
                    return;
                }
            };
        if let Some(remote) = self.link.remote() {
            if let Some(ssh_host) = ide.ssh_alias(&remote.id)
                && editor.supports_remote_ssh()
                && let Err(err) = crate::platform::ide::open_remote_ssh(
                    editor,
                    ssh_host,
                    &resolved,
                    line,
                    Some(1),
                    cx,
                )
            {
                eprintln!("ox-desktop: {err}");
            }
            return;
        }
        if let Err(err) = crate::platform::ide::open_local(editor, &resolved, line, Some(1), cx) {
            eprintln!("ox-desktop: {err}");
        }
    }

    pub(super) fn review_toggle(&self, cx: &Context<Self>) -> Option<AnyElement> {
        let store = self.store.as_ref()?;
        let owner = store.selected()?;
        store.transcript(owner)?;
        let p = Palette::get(cx);
        let open = self.review.open;
        Some(
            crate::kit::toolbar_button(
                p,
                "toggle-review",
                "Changes & plan",
                true,
                cx.listener(|s, _, window, cx| {
                    s.toggle_review(window, cx);
                }),
            )
            .toggled(open)
            .when(open, |b| b.bg(rgb(p.hover)).text_color(rgb(p.fg)))
            .into_any_element(),
        )
    }

    pub(super) fn review_panel(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let body = self.review_body(cx)?;
        Some(
            col()
                .size_full()
                .bg(rgb(Palette::get(cx).panel))
                .tab_group()
                .on_key_down(|event, window, cx| {
                    if event.keystroke.key == "tab" {
                        match event.keystroke.modifiers {
                            mods if mods == Modifiers::default() => window.focus_next(cx),
                            mods if mods == Modifiers::shift() => window.focus_prev(cx),
                            _ => return,
                        }
                        window.prevent_default();
                        cx.stop_propagation();
                    }
                })
                .child({
                    let p = Palette::get(cx);
                    row()
                        .flex_shrink_0()
                        .justify_between()
                        .gap_2()
                        .px_3()
                        .py_2()
                        .border_b_1()
                        .border_color(rgb(p.line))
                        .child(
                            div()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child("Changes & plan"),
                        )
                        .child(
                            crate::kit::icon_button(
                                p,
                                "close-review",
                                "×",
                                "Close changes and plan",
                                cx.listener(|s, _, window, cx| s.toggle_review(window, cx)),
                            )
                            .when_some(self.review.close_button.as_ref(), |button, focus| {
                                button.track_focus(focus)
                            }),
                        )
                })
                .child(body)
                .into_any_element(),
        )
    }

    fn review_scope_bar(
        &self,
        p: Palette,
        supports_git_scopes: bool,
        active_scope: ReviewScope,
        cx: &Context<Self>,
    ) -> Option<Div> {
        if !supports_git_scopes {
            return None;
        }
        Some(
            row()
                .flex_wrap()
                .gap_1()
                .children(ReviewScope::ALL.into_iter().map(|(scope, id, label)| {
                    choice_button(
                        p,
                        id,
                        label,
                        !self.review.inspecting && active_scope == scope,
                        true,
                        cx.listener(move |s, _, window, cx| {
                            s.select_review_scope(scope, window, cx);
                        }),
                    )
                })),
        )
    }

    fn provenance_badge(p: Palette, tag: &'static str, detail: impl Into<SharedString>) -> Div {
        row()
            .flex_wrap()
            .items_center()
            .gap_2()
            .child(
                div()
                    .px(px(6.))
                    .py(px(2.))
                    .rounded(px(4.))
                    .bg(rgb(p.raised))
                    .border_1()
                    .border_color(rgb(p.line))
                    .child(micro_label(p, tag)),
            )
            .child(small(p, detail))
    }

    fn checkpoint_controls(
        &self,
        p: Palette,
        owner: &str,
        points: &[(String, String)],
        cx: &mut Context<Self>,
    ) -> Div {
        use ox_desk_core::host_protocol::CheckpointOperation as Op;
        let selected = self.review.checkpoint.as_ref().filter(|(o, _)| o == owner);
        let pos = selected.and_then(|(_, turn)| points.iter().position(|(t, _)| t == turn));
        let mut controls = col().gap_2();
        let owner = owner.to_owned();
        let pick = |at: usize| {
            let key = (owner.clone(), points[at].0.clone());
            cx.listener(move |s: &mut Self, _: &ClickEvent, _, cx| {
                s.review.restore_target = None;
                s.review.checkpoint = Some(key.clone());
                cx.notify();
            })
        };
        let Some(i) = pos else {
            let at = self
                .review
                .pinned
                .get(&owner)
                .and_then(|t| points.iter().position(|(id, _)| id == t))
                .unwrap_or(0);
            return controls.child(row().child(button(
                p,
                "open-checkpoint",
                "Checkpoint",
                false,
                true,
                pick(at),
            )));
        };
        let (turn, summary) = &points[i];
        let safety = turn.starts_with("safety-");
        let action = |op| {
            let request = Action::Checkpoint(owner.clone(), turn.clone(), op);
            cx.listener(move |s: &mut Self, _: &ClickEvent, _, cx| s.action(cx, request.clone()))
        };
        let allow_shared = cx
            .global::<crate::preferences::behavior::Active>()
            .allow_shared_checkout_rewind;
        controls = controls
            .child(
                row()
                    .flex_wrap()
                    .gap_2()
                    .child(micro_label(
                        p,
                        format!("CHECKPOINT {} / {}", i + 1, points.len()),
                    ))
                    .child(button(
                        p,
                        "checkpoint-older",
                        "Older",
                        false,
                        i + 1 < points.len(),
                        pick((i + 1).min(points.len() - 1)),
                    ))
                    .child(button(
                        p,
                        "checkpoint-newer",
                        "Newer",
                        false,
                        i > 0,
                        pick(i.saturating_sub(1)),
                    ))
                    .child(button(
                        p,
                        "checkpoint-close",
                        "Hide",
                        false,
                        true,
                        cx.listener(|s, _, _, cx| {
                            s.review.restore_target = None;
                            s.review.checkpoint = None;
                            cx.notify();
                        }),
                    )),
            )
            .child(small(p, summary.clone()).min_w_0().truncate())
            .child(
                row()
                    .flex_wrap()
                    .gap_2()
                    .child(button(
                        p,
                        "checkpoint-inspect",
                        if safety {
                            "Inspect files"
                        } else {
                            "Inspect before turn"
                        },
                        false,
                        true,
                        cx.listener(|s, _, w, cx| {
                            s.clear_review_note(w, cx);
                            s.review.scope = ReviewScope::Uncommitted;
                            s.review.inspecting = true;
                            if let Some(req) = s.current_git_diff_request() {
                                s.fetch_review_git_diff(req, cx);
                            }
                        }),
                    ))
                    .when(!safety, |r| {
                        r.child(button(
                            p,
                            "checkpoint-fork",
                            "Fork into worktree",
                            false,
                            true,
                            action(Op::Fork),
                        ))
                    }),
            )
            .child(micro_label(p, "REWIND"))
            .child(small(
                p,
                if safety {
                    "Restore files without changing the conversation."
                } else {
                    "Continue in a new thread with the history before this turn."
                },
            ))
            .child(
                row()
                    .flex_wrap()
                    .gap_2()
                    .when(!safety, |r| {
                        r.child(button(
                            p,
                            "checkpoint-chat",
                            "Conversation only",
                            false,
                            true,
                            action(Op::Conversation),
                        ))
                    })
                    .child(crate::kit::danger_button(
                        p,
                        "checkpoint-restore",
                        if safety {
                            "Restore files"
                        } else {
                            "Conversation + restore files"
                        },
                        true,
                        action(Op::Restore { allow_shared }),
                    )),
            )
            .child(
                small(
                    p,
                    if allow_shared {
                        "Shared restore enabled. Other sessions can lose edits."
                    } else {
                        "File restore stops if another session shares this checkout."
                    },
                )
                .text_color(rgb(p.warning)),
            );
        if !allow_shared
            && self.review.restore_target.as_ref() == selected
            && self
                .store
                .as_ref()
                .is_some_and(|s| s.shared_restore_refused())
        {
            controls = controls.child(crate::kit::danger_button(
                p,
                "confirm-shared-restore",
                "Restore shared files once",
                true,
                action(Op::Restore { allow_shared: true }),
            ));
        }
        controls
    }

    fn review_body(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.review.open {
            return None;
        }
        let store = self.store.as_ref()?;
        let owner = store.selected()?;
        let transcript = store.transcript(owner)?;
        let p = Palette::get(cx);
        let supports_git_scopes = store.supports_git_diff_scopes();
        let active_scope = if supports_git_scopes {
            self.review.scope
        } else {
            ReviewScope::Turn
        };

        let mut pane = col()
            .id(SharedString::from(format!("turn-review-{owner}")))
            .track_scroll(&self.review.scroll)
            .overflow_y_scroll()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .gap_3()
            .p_3()
            .text_color(rgb(p.fg));

        if let Some(scope_bar) = self.review_scope_bar(p, supports_git_scopes, active_scope, cx) {
            pane = pane.child(scope_bar);
        }

        if let Some(scope) = self.current_git_diff_request() {
            pane = pane.children(self.tour(p, owner, scope, false, cx));
        }
        let points = store.checkpoints(owner);
        if !points.is_empty() && active_scope == ReviewScope::Turn {
            pane = pane.child(self.checkpoint_controls(p, owner, points, cx));
        }
        if active_scope != ReviewScope::Turn {
            return Some(self.render_git_scope_body(p, pane, owner, active_scope, cx));
        }

        if transcript.has_older() {
            let id = owner.to_owned();
            pane = pane.child(button(
                p,
                "older-review-turns",
                "Load earlier turns",
                false,
                !transcript.is_loading(),
                cx.listener(move |s, _, _, cx| s.action(cx, Action::LoadOlder(id.clone()))),
            ));
        }
        let mut turns = transcript.reviews.content_turns().peekable();
        let Some(latest) = turns.next() else {
            let message = if let Some(error) = transcript.error() {
                error
            } else if transcript.is_loading() || !transcript.is_ready() {
                "Loading changes and plan…"
            } else if transcript.has_older() {
                "No changes or plan in the loaded turns."
            } else {
                "No file changes or plan recorded for this session."
            };
            return Some(
                pane.child(Self::provenance_badge(
                    p,
                    "HARNESS DIFF",
                    "Reported by the agent runtime per turn",
                ))
                .child(small(p, message))
                .into_any_element(),
            );
        };
        let multiple = turns.peek().is_some();
        let (ordinal, turn, review) = self
            .review
            .pinned
            .get(owner)
            .and_then(|pin| turns.find(|(_, id, _)| id == pin))
            .unwrap_or(latest);
        pane = pane.children(self.tour(
            p,
            owner,
            GitDiffScope::Checkpoint {
                turn: turn.to_owned(),
            },
            true,
            cx,
        ));
        let raw_groups = review.file_groups();
        let label = turn_label(
            ordinal,
            transcript.has_older(),
            raw_groups.len(),
            review.has_plan(),
        );
        pane = pane.child(Self::provenance_badge(
            p,
            "HARNESS DIFF",
            format!("Reported by harness · Turn {ordinal}"),
        ));
        if multiple {
            let view = cx.weak_entity();
            let owner_id = owner.to_owned();
            let selected = turn.to_owned();
            pane = pane.child(
                crate::kit::chip(
                    p,
                    "choose-review-turn",
                    "",
                    label,
                    false,
                    true,
                    |_, _, _| {},
                )
                .tooltip("Choose a turn with changes or a plan")
                .dropdown_menu_with_anchor(Anchor::BottomLeft, move |menu, _, cx| {
                    review_turn_menu(menu, &owner_id, &selected, &view, cx)
                }),
            );
        } else {
            pane = pane.child(small(p, label));
        }
        if review.has_plan() {
            pane = pane.child(div().text_size(p.text(Step::Title)).child("Plan"));
            if let Some(text) = review
                .explanation
                .as_ref()
                .filter(|text| !text.trim().is_empty())
            {
                pane = pane.child(text.clone());
            }
            for step in review
                .steps
                .iter()
                .filter(|step| !step.text.trim().is_empty())
            {
                let (step_label, color) = match step.status.as_str() {
                    "completed" => ("Done", p.accent),
                    "inProgress" | "in_progress" => ("In progress", p.fg),
                    "pending" => ("Pending", p.muted),
                    other => (other, p.muted),
                };
                pane = pane.child(
                    col()
                        .child(small(p, step_label.to_owned()).text_color(rgb(color)))
                        .child(step.text.clone()),
                );
            }
            if !review.plan_text.trim().is_empty() {
                pane = pane.child(review.plan_text.clone());
            }
        }
        let display_files: Vec<DisplayFile<'_>> = raw_groups
            .into_iter()
            .map(|(path, patches)| DisplayFile {
                path,
                patches,
                status: None,
                summary: None,
                stats_override: None,
            })
            .collect();
        let scope_tag = format!("Turn {ordinal}");
        let copy_thread = owner.to_owned();
        let copy_turn = turn.to_owned();
        let whole_copy = (!display_files.is_empty()).then(|| {
            let copy_key = format!("copy-turn-patch:{copy_thread}:{copy_turn}");
            let copied = crate::kit::copied_recently(&copy_key);
            let has_patch = display_files
                .iter()
                .any(|f| f.patches.iter().any(|file| !file.diff.trim().is_empty()));
            button(
                p,
                "copy-turn-patch",
                if copied {
                    "Copied ✓"
                } else {
                    "Copy turn patch"
                },
                false,
                has_patch,
                cx.listener(move |s, _, _, cx| {
                    if let Some(review) = s
                        .store
                        .as_ref()
                        .and_then(|store| store.transcript(&copy_thread))
                        .and_then(|t| t.reviews.get(&copy_turn))
                    {
                        cx.write_to_clipboard(ClipboardItem::new_string(review.patch()));
                        crate::kit::mark_copied(copy_key.clone(), cx);
                    }
                }),
            )
        });

        Some(self.render_files_section(
            p,
            pane,
            owner,
            turn,
            Some(&scope_tag),
            display_files,
            whole_copy,
            cx,
        ))
    }

    fn render_git_scope_body(
        &self,
        p: Palette,
        mut pane: Stateful<Div>,
        owner: &str,
        active_scope: ReviewScope,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(store) = self.store.as_ref() else {
            return pane.into_any_element();
        };
        let expected_req = match active_scope {
            ReviewScope::Uncommitted => self
                .current_git_diff_request()
                .unwrap_or(GitDiffScope::Uncommitted),
            ReviewScope::Branch => GitDiffScope::Branch {
                base: self.review.branch_base.clone(),
            },
            ReviewScope::Workers => GitDiffScope::WorkerResult {
                job_id: self.review.worker_job.clone(),
            },
            ReviewScope::Turn => unreachable!(),
        };

        let git_state = store.git_diff_state().filter(|state| {
            state.thread.as_deref() == Some(owner) && state.request == expected_req
        });

        if git_state.is_none() {
            let req_to_load = expected_req.clone();
            let view_weak = cx.weak_entity();
            cx.defer(move |cx| {
                let _ = view_weak.update(cx, |s, cx| {
                    if s.current_git_diff_request().as_ref() == Some(&req_to_load) {
                        s.fetch_review_git_diff(req_to_load, cx);
                    }
                });
            });
        }

        let checkpoint = match &expected_req {
            GitDiffScope::Checkpoint { turn } => Some(turn),
            _ => None,
        };
        let loading = git_state.is_none_or(|s| s.loading);
        let source_text = git_state
            .and_then(|s| s.view.as_ref())
            .map(|v| v.source_label.as_str())
            .filter(|s| !s.is_empty())
            .unwrap_or(match active_scope {
                ReviewScope::Uncommitted if checkpoint.is_some() => "Checkpoint · working tree",
                ReviewScope::Uncommitted => "Host Git · working tree vs HEAD",
                ReviewScope::Branch => "Host Git · three-dot merge-base diff",
                ReviewScope::Workers => "Host Git · linked worker results",
                ReviewScope::Turn => "",
            });

        let refresh_req = expected_req.clone();
        pane = pane.child(
            row()
                .flex_wrap()
                .justify_between()
                .items_center()
                .gap_2()
                .child(Self::provenance_badge(
                    p,
                    if checkpoint.is_some() {
                        "CHECKPOINT"
                    } else {
                        "HOST GIT"
                    },
                    source_text.to_owned(),
                ))
                .child(button(
                    p,
                    "refresh-git-diff",
                    if loading { "Refreshing…" } else { "Refresh" },
                    false,
                    !loading,
                    cx.listener(move |s, _, _, cx| {
                        s.fetch_review_git_diff(refresh_req.clone(), cx);
                    }),
                )),
        );

        let Some(state) = git_state else {
            return pane
                .child(small(p, "Reading Git diff from host…"))
                .into_any_element();
        };
        let Some(view) = state.view.as_ref() else {
            return pane
                .child(small(p, "Reading Git diff from host…"))
                .into_any_element();
        };

        if active_scope == ReviewScope::Branch && !view.base_candidates.is_empty() {
            let active_base = self
                .review
                .branch_base
                .as_deref()
                .or(view.resolved_base.as_deref());
            let base_chips = view
                .base_candidates
                .iter()
                .enumerate()
                .map(|(idx, candidate)| {
                    let selected = active_base == Some(candidate.as_str());
                    let next_base = candidate.clone();
                    choice_button(
                        p,
                        ("review-branch-base", idx),
                        candidate.clone(),
                        selected,
                        !loading,
                        cx.listener(move |s, _, window, cx| {
                            s.review.branch_base = Some(next_base.clone());
                            s.clear_review_note(window, cx);
                            s.fetch_review_git_diff(
                                GitDiffScope::Branch {
                                    base: Some(next_base.clone()),
                                },
                                cx,
                            );
                        }),
                    )
                });
            pane = pane.child(
                col()
                    .gap_1()
                    .child(micro_label(p, "BASE BRANCH"))
                    .child(row().flex_wrap().gap_1().children(base_chips)),
            );
        }

        if active_scope == ReviewScope::Workers && !view.workers.is_empty() {
            let active_worker = self
                .review
                .worker_job
                .as_deref()
                .or(view.selected_worker.as_deref());
            let worker_chips = view.workers.iter().enumerate().map(|(idx, worker)| {
                let selected = active_worker == Some(worker.job_id.as_str());
                let job_id = worker.job_id.clone();
                choice_button(
                    p,
                    ("review-worker-choice", idx),
                    worker.label.clone(),
                    selected,
                    !loading,
                    cx.listener(move |s, _, window, cx| {
                        s.review.worker_job = Some(job_id.clone());
                        s.clear_review_note(window, cx);
                        s.fetch_review_git_diff(
                            GitDiffScope::WorkerResult {
                                job_id: Some(job_id.clone()),
                            },
                            cx,
                        );
                    }),
                )
            });
            pane = pane.child(
                col()
                    .gap_1()
                    .child(micro_label(p, "LINKED WORKERS"))
                    .child(row().flex_wrap().gap_1().children(worker_chips)),
            );
        }

        if let Some(error) = &view.error {
            return pane
                .child(
                    div()
                        .p_2()
                        .rounded(px(4.))
                        .bg(rgb(p.nav))
                        .border_1()
                        .border_color(rgb(p.error))
                        .text_size(p.text(Step::Meta))
                        .text_color(rgb(p.error))
                        .child(error.clone()),
                )
                .into_any_element();
        }

        if let Some(note) = &view.note {
            pane = pane.child(small(p, note.clone()));
        }

        if view.truncated {
            let msg = if view.omitted_files > 0 {
                format!(
                    "Showing bounded diff preview ({} additional files omitted to keep frames fast).",
                    view.omitted_files
                )
            } else {
                "Large diff output was bounded cleanly — open individual files to inspect full contents.".into()
            };
            pane = pane.child(small(p, msg));
        }

        if view.files.is_empty() {
            if view.note.is_none() {
                let empty_msg = match active_scope {
                    ReviewScope::Uncommitted if checkpoint.is_some() => {
                        "No changes since this checkpoint."
                    }
                    ReviewScope::Uncommitted => "Working tree is clean against HEAD.",
                    ReviewScope::Branch => {
                        "No committed differences between HEAD and the base branch."
                    }
                    ReviewScope::Workers => "No Git changes recorded for this worker.",
                    ReviewScope::Turn => "",
                };
                pane = pane.child(small(p, empty_msg));
            }
            return pane.into_any_element();
        }

        let scope_key = match active_scope {
            ReviewScope::Uncommitted => working_tree_note_key(checkpoint.map(String::as_str)),
            ReviewScope::Branch => format!(
                "git:branch:{}",
                view.resolved_base.as_deref().unwrap_or("default")
            ),
            ReviewScope::Workers => format!(
                "git:worker:{}",
                view.selected_worker.as_deref().unwrap_or("latest")
            ),
            ReviewScope::Turn => unreachable!(),
        };
        let scope_tag = match active_scope {
            ReviewScope::Uncommitted if checkpoint.is_some() => "Checkpoint".to_owned(),
            ReviewScope::Uncommitted => "Uncommitted".to_owned(),
            ReviewScope::Branch => format!(
                "Branch {}...{}",
                view.resolved_base.as_deref().unwrap_or("base"),
                view.head_label.as_deref().unwrap_or("HEAD")
            ),
            ReviewScope::Workers => {
                format!("Worker #{}", view.selected_worker.as_deref().unwrap_or("?"))
            }
            ReviewScope::Turn => String::new(),
        };

        let display_files: Vec<DisplayFile<'_>> = view
            .files
            .iter()
            .zip(state.changes.iter())
            .map(|(meta, change): (&GitDiffFile, &FileChange)| DisplayFile {
                path: &meta.path,
                patches: vec![change],
                status: (!meta.status.is_empty() && meta.status != "modified")
                    .then_some(meta.status.as_str()),
                summary: meta.summary.as_deref(),
                stats_override: (meta.additions > 0 || meta.deletions > 0)
                    .then_some((meta.additions, meta.deletions)),
            })
            .collect();

        let combined_patch: String = view
            .files
            .iter()
            .filter(|f| !f.diff.is_empty())
            .map(|f| f.diff.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        let copy_key = format!("copy-git-diff:{owner}:{scope_key}");
        let copied = crate::kit::copied_recently(&copy_key);
        let has_patch = !combined_patch.trim().is_empty();
        let whole_copy = Some(button(
            p,
            "copy-turn-patch",
            if copied { "Copied ✓" } else { "Copy diff" },
            false,
            has_patch,
            move |_, _, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(combined_patch.clone()));
                crate::kit::mark_copied(copy_key.clone(), cx);
            },
        ));

        self.render_files_section(
            p,
            pane,
            owner,
            &scope_key,
            Some(&scope_tag),
            display_files,
            whole_copy,
            cx,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn render_files_section<'a>(
        &self,
        p: Palette,
        mut pane: Stateful<Div>,
        owner: &str,
        turn_or_scope: &str,
        scope_tag: Option<&str>,
        files: Vec<DisplayFile<'a>>,
        whole_copy: Option<gpui_component::button::Button>,
        cx: &Context<Self>,
    ) -> AnyElement {
        let diff_layout = self.review.diff_layout;
        if !files.is_empty() {
            pane = pane.child(
                row()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .text_size(p.text(Step::Title))
                            .child(format!("Files ({})", files.len())),
                    )
                    .child(
                        row()
                            .flex_wrap()
                            .items_center()
                            .gap_1()
                            .child(choice_button(
                                p,
                                "diff-mode-unified",
                                "Unified",
                                diff_layout == DiffLayout::Unified,
                                true,
                                cx.listener(|s, _, _, cx| {
                                    s.set_diff_layout(DiffLayout::Unified, cx)
                                }),
                            ))
                            .child(choice_button(
                                p,
                                "diff-mode-split",
                                "Split",
                                diff_layout == DiffLayout::Split,
                                true,
                                cx.listener(|s, _, _, cx| s.set_diff_layout(DiffLayout::Split, cx)),
                            ))
                            .children(whole_copy),
                    ),
            );
        }

        let ide = crate::app::ide::current(cx);
        let ide_editor = ide.editor;
        let can_open_ide = if let Some(remote) = self.link.remote() {
            ide.ssh_alias(&remote.id).is_some() && ide_editor.supports_remote_ssh()
        } else {
            ide_editor != crate::platform::ide::ExternalEditor::OsDefault
        };
        let ide_button_label = ide_editor.open_button_label(self.link.remote().is_some());

        for (index, entry) in files.into_iter().enumerate() {
            let path = entry.path;
            let patches = entry.patches;
            let key = (owner.to_owned(), turn_or_scope.to_owned(), path.to_owned());
            let pages = if self
                .review
                .jump
                .as_ref()
                .is_some_and(|(id, s, _)| id == owner && self.matches_path(path, &s.file))
            {
                Some(usize::MAX)
            } else {
                self.review.expanded.get(&key).copied()
            };
            let expanded = pages.is_some();
            let toggle_key = key.clone();
            let path_label = std::path::Path::new(path)
                .strip_prefix(&self.project)
                .ok()
                .and_then(|p| p.to_str())
                .unwrap_or(path);
            let has_patch = patches.iter().any(|p| !p.diff.trim().is_empty());
            let file_copy_key = format!("copy-file-patch:{owner}:{turn_or_scope}:{index}");
            let file_copied = crate::kit::copied_recently(&file_copy_key);
            let file_mark_key = file_copy_key.clone();
            let (added, removed) = entry.stats_override.unwrap_or_else(|| {
                ox_desk_core::transcript::item::changes_diff_stats(patches.iter().copied())
            });
            let file_patch_string: String = patches
                .iter()
                .map(|fc| fc.diff.as_ref())
                .collect::<Vec<_>>()
                .join("\n");
            let review_checkout_root = (self.review.scope == ReviewScope::Workers)
                .then(|| self.active_review_checkout_root());
            let open_path = review_checkout_root
                .as_deref()
                .filter(|_| std::path::Path::new(path).is_relative())
                .and_then(|root| {
                    crate::platform::ide::resolve_workspace_target_path(root, path).ok()
                })
                .unwrap_or_else(|| PathBuf::from(path));
            let open_line = patch::first_changed_line(&patches);
            let selected_ide_line = self
                .review
                .selection
                .as_ref()
                .filter(|sel| sel.key == key)
                .and_then(|sel| sel.range.as_ref())
                .map(|r| r.target_line())
                .or(open_line);
            let ide_path = path.to_owned();

            let mut file = col()
                .gap_1()
                .border_t_1()
                .border_color(rgb(p.line))
                .pt_2()
                .child(
                    row()
                        .gap_2()
                        .flex_wrap()
                        .items_center()
                        .justify_between()
                        .child(
                            row()
                                .min_w_0()
                                .items_center()
                                .gap_2()
                                .child(
                                    button(
                                        p,
                                        ("review-file", index),
                                        format!(
                                            "{} {path_label}",
                                            if expanded { "▾" } else { "▸" }
                                        ),
                                        false,
                                        true,
                                        cx.listener(move |s, _, _, cx| {
                                            if s.review.jump.as_ref().is_some_and(
                                                |(owner, step, _)| {
                                                    owner == &toggle_key.0
                                                        && s.matches_path(&toggle_key.2, &step.file)
                                                },
                                            ) {
                                                s.review.jump = None;
                                                s.review.expanded.remove(&toggle_key);
                                            } else if s
                                                .review
                                                .expanded
                                                .remove(&toggle_key)
                                                .is_none()
                                            {
                                                s.review.expanded.insert(toggle_key.clone(), 1);
                                            } else if s.review.selection.as_ref().is_some_and(
                                                |selection| selection.key == toggle_key,
                                            ) {
                                                s.review.selection = None;
                                            }
                                            cx.notify();
                                        }),
                                    )
                                    .min_w_0()
                                    .tooltip(path.to_owned()),
                                )
                                .when_some(entry.status, |r, status| {
                                    r.child(micro_label(p, status.to_ascii_uppercase()))
                                }),
                        )
                        .when(added > 0 || removed > 0, |row| {
                            row.child(
                                crate::kit::row()
                                    .flex_shrink_0()
                                    .gap(px(4.))
                                    .font_family(cx.theme().mono_font_family.clone())
                                    .text_size(p.text(Step::Meta))
                                    .child(
                                        div().text_color(rgb(p.success)).child(format!("+{added}")),
                                    )
                                    .child(
                                        div().text_color(rgb(p.error)).child(format!("−{removed}")),
                                    ),
                            )
                        })
                        .child(
                            crate::kit::row()
                                .flex_shrink_0()
                                .flex_wrap()
                                .gap_1()
                                .child(
                                    button(
                                        p,
                                        ("open-review-file", index),
                                        "Open",
                                        false,
                                        true,
                                        cx.listener(move |s, _, window, cx| {
                                            s.preview_path(&open_path, open_line, window, cx)
                                        }),
                                    )
                                    .tooltip("Preview file in OX at its first change"),
                                )
                                .when(can_open_ide, |r| {
                                    let label = ide_button_label.clone();
                                    r.child(
                                        button(
                                            p,
                                            ("open-ide-review-file", index),
                                            label,
                                            false,
                                            true,
                                            cx.listener(move |s, _, _, cx| {
                                                s.open_review_file_in_ide(
                                                    &ide_path,
                                                    selected_ide_line,
                                                    cx,
                                                );
                                            }),
                                        )
                                        .tooltip("Open at exact changed line in external editor"),
                                    )
                                })
                                .child(button(
                                    p,
                                    ("copy-file-patch", index),
                                    if file_copied {
                                        "Copied ✓"
                                    } else {
                                        "Copy patch"
                                    },
                                    false,
                                    has_patch,
                                    move |_, _, cx| {
                                        cx.write_to_clipboard(ClipboardItem::new_string(
                                            file_patch_string.clone(),
                                        ));
                                        crate::kit::mark_copied(file_mark_key.clone(), cx);
                                    },
                                )),
                        ),
                );

            if let Some(summary) = entry.summary {
                file = file.child(small(p, summary.to_owned()));
            }

            if let Some(pages) = pages {
                if !has_patch {
                    if entry.summary.is_none() {
                        file =
                            file.child(small(p, "The runtime recorded this file without a patch."));
                    }
                } else {
                    let page = patch::pages(&patches, pages);
                    let selecting = self.review.selection.as_ref().filter(|s| s.key == key);
                    let active_excerpt = selecting
                        .and_then(|sel| sel.range.as_ref())
                        .and_then(|range| range.excerpt(&patches, &page.lines));

                    if page.lines.iter().any(|line| line.location.is_some()) {
                        let selection_key = key.clone();
                        file =
                            file.child(
                                row().gap_2().items_center().child(
                                    crate::kit::toolbar_button(
                                        p,
                                        ("select-review-lines", index),
                                        if selecting.is_some() {
                                            "Selecting lines"
                                        } else {
                                            "Select lines"
                                        },
                                        true,
                                        cx.listener(move |s, _, window, cx| {
                                            if s.store.as_ref().and_then(|store| store.selected())
                                                != Some(selection_key.0.as_str())
                                            {
                                                return;
                                            }
                                            let _ = s.ensure_review_note_input(window, cx);
                                            if s.review.selection.as_ref().is_some_and(
                                                |selection| selection.key == selection_key,
                                            ) {
                                                s.review.selection = None;
                                            } else {
                                                s.review.selection = Some(FileSelection {
                                                    key: selection_key.clone(),
                                                    staged: Vec::new(),
                                                    range: None,
                                                });
                                            }
                                            cx.notify();
                                        }),
                                    )
                                    .when(selecting.is_some(), |b| {
                                        b.bg(rgb(p.hover)).tooltip("Exit line selection")
                                    }),
                                ),
                            );
                    }

                    let more = page.next.is_some();
                    let raw_line_strs: Vec<&str> =
                        page.lines.iter().map(|l| l.text.as_str()).collect();
                    let syntax_spans =
                        crate::kit::syntax::highlight_diff_lines(path, &raw_line_strs, p, cx);

                    let diff_element = match diff_layout {
                        DiffLayout::Unified => self.render_unified_diff_page(
                            p,
                            index,
                            &key,
                            &patches,
                            &page.lines,
                            &syntax_spans,
                            selecting,
                            cx,
                        ),
                        DiffLayout::Split => self.render_split_diff_page(
                            p,
                            index,
                            &key,
                            &patches,
                            &page.lines,
                            &syntax_spans,
                            selecting,
                            cx,
                        ),
                    };
                    file = file.child(diff_element);

                    if let Some(sel) = selecting {
                        let valid_staged: Vec<Excerpt> = sel
                            .staged
                            .iter()
                            .filter(|ex| ex.matches_patch(&patches))
                            .cloned()
                            .collect();
                        file = file.child(self.render_inline_review_note_box(
                            p,
                            &key,
                            path_label,
                            scope_tag,
                            valid_staged,
                            sel.range.is_some(),
                            active_excerpt,
                            cx,
                        ));
                    }

                    if more {
                        let more_key = key.clone();
                        file = file.child(button(
                            p,
                            ("more-patch", index),
                            "Show more lines",
                            false,
                            true,
                            cx.listener(move |s, _, _, cx| {
                                if let Some(pages) = s.review.expanded.get_mut(&more_key) {
                                    *pages += 1;
                                }
                                cx.notify()
                            }),
                        ));
                    }
                }
            }
            pane = pane.child(file);
        }

        col()
            .size_full()
            .min_h_0()
            .child(pane.flex_1().min_h_0())
            .into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn render_unified_diff_page(
        &self,
        p: Palette,
        index: usize,
        key: &FileKey,
        patches: &[&FileChange],
        page_lines: &[patch::Line],
        syntax_spans: &[Vec<(std::ops::Range<usize>, HighlightStyle)>],
        selecting: Option<&FileSelection>,
        cx: &Context<Self>,
    ) -> AnyElement {
        let mut lines =
            selectable::Lines::new(("review-lines", index), Surface::Review.order(index, 0));
        let mut rows = col().w_full().min_w_0();

        for (line_index, line) in page_lines.iter().enumerate() {
            let is_hunk_header = line.location.is_none() && line.text.starts_with("@@");
            if is_hunk_header {
                let hunk_sel = patch::select_hunk(patches, page_lines, line_index);
                let hunk_key = key.clone();
                let mut header_row = row()
                    .w_full()
                    .min_w_0()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .px_1()
                    .bg(rgb(p.nav))
                    .child(
                        div()
                            .min_w_0()
                            .flex_1()
                            .font_family(cx.theme().mono_font_family.clone())
                            .text_size(p.text(Step::Meta))
                            .text_color(rgb(p.muted))
                            .child(lines.line(line.text.clone())),
                    );
                header_row = self.hunk_actions(header_row, key, page_lines, line_index, cx);
                if let Some(hunk_range) = hunk_sel {
                    header_row = header_row.child(
                        crate::kit::toolbar_button(
                            p,
                            SharedString::from(format!("review-hunk-note-{index}-{line_index}")),
                            "+ Note",
                            true,
                            cx.listener(move |s, _, window, cx| {
                                let input = s.ensure_review_note_input(window, cx);
                                match s
                                    .review
                                    .selection
                                    .as_mut()
                                    .filter(|sel| sel.key == hunk_key)
                                {
                                    Some(sel) => sel.range = Some(hunk_range.clone()),
                                    None => {
                                        s.review.selection = Some(FileSelection {
                                            key: hunk_key.clone(),
                                            staged: Vec::new(),
                                            range: Some(hunk_range.clone()),
                                        });
                                    }
                                }
                                input.update(cx, |ed, cx| ed.focus(window, cx));
                                cx.notify();
                            }),
                        )
                        .tooltip("Select this hunk and add a review note"),
                    );
                }
                rows = rows.child(header_row);
                continue;
            }

            let (ink, tint) = diff_line_style(&line.text, p);
            let spans = syntax_spans.get(line_index).cloned().unwrap_or_default();
            let base_color = if spans.is_empty() {
                ink.unwrap_or(p.fg)
            } else {
                p.fg
            };
            let mut styled = lines.line(line.text.clone());
            if !spans.is_empty() {
                styled = styled.with_highlights(spans);
            }
            let content = div()
                .w_full()
                .min_w_0()
                .font_family(cx.theme().mono_font_family.clone())
                .text_size(p.text(Step::Meta))
                .text_color(rgb(base_color))
                .child(styled);

            let in_active = selecting.is_some_and(|sel| {
                sel.range
                    .as_ref()
                    .zip(line.location.as_ref())
                    .is_some_and(|(range, loc)| range.includes(patches, loc))
            });
            let selected = in_active;

            let gutter = if let Some(location) = line.location.clone() {
                let number = location.label();
                if selecting.is_some() {
                    let description = location.description();
                    let source = location.source(patches).clone();
                    let selection_key = key.clone();
                    crate::kit::toolbar_button(
                        p,
                        SharedString::from(format!("review-line-{index}-{line_index}")),
                        number,
                        true,
                        cx.listener(move |s, _, window, cx| {
                            let _ = s.ensure_review_note_input(window, cx);
                            if let Some(selection) = s
                                .review
                                .selection
                                .as_mut()
                                .filter(|selection| selection.key == selection_key)
                            {
                                selection.range = Some(Selection::select(
                                    selection.range.take(),
                                    source.clone(),
                                    location.clone(),
                                ));
                                cx.notify();
                            }
                        }),
                    )
                    .w(px(46.))
                    .h(px(21.))
                    .px_1()
                    .flex_shrink_0()
                    .font_family(cx.theme().mono_font_family.clone())
                    .text_size(p.text(Step::Meta))
                    .accessibility_label(description)
                    .into_any_element()
                } else {
                    div()
                        .w(px(46.))
                        .h(px(21.))
                        .px_1()
                        .flex_shrink_0()
                        .font_family(cx.theme().mono_font_family.clone())
                        .text_size(p.text(Step::Meta))
                        .text_color(rgb(ink.unwrap_or(p.muted)))
                        .child(number)
                        .into_any_element()
                }
            } else {
                div().w(px(46.)).flex_shrink_0().into_any_element()
            };

            rows = rows.child(
                row()
                    .items_start()
                    .when(selected, |line| line.bg(rgb(p.hover)).rounded_sm())
                    .when(!selected, |line| {
                        line.when_some(tint, |line, tint| line.bg(rgb(tint)))
                    })
                    .child(gutter)
                    .child(content),
            );
        }

        lines.around(rows).into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn render_split_diff_page(
        &self,
        p: Palette,
        index: usize,
        key: &FileKey,
        patches: &[&FileChange],
        page_lines: &[patch::Line],
        syntax_spans: &[Vec<(std::ops::Range<usize>, HighlightStyle)>],
        selecting: Option<&FileSelection>,
        cx: &Context<Self>,
    ) -> AnyElement {
        let split = patch::split_rows(page_lines);
        let mut lines = selectable::Lines::new(
            ("review-split-lines", index),
            Surface::Review.order(index, 0),
        );
        let mut rows = col()
            .w_full()
            .min_w_0()
            .rounded(px(4.))
            .border_1()
            .border_color(rgb(p.line))
            .overflow_hidden();

        for split_row in split {
            match split_row {
                SplitRow::Header { line_index, text } => {
                    let is_hunk = text.starts_with("@@");
                    let hunk_sel = is_hunk
                        .then(|| patch::select_hunk(patches, page_lines, line_index))
                        .flatten();
                    let hunk_key = key.clone();
                    let mut hdr = row()
                        .w_full()
                        .min_w_0()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .px_2()
                        .py(px(2.))
                        .bg(rgb(p.nav))
                        .border_b_1()
                        .border_color(rgb(p.line))
                        .child(
                            div()
                                .min_w_0()
                                .flex_1()
                                .font_family(cx.theme().mono_font_family.clone())
                                .text_size(p.text(Step::Meta))
                                .text_color(rgb(p.muted))
                                .child(lines.line(text)),
                        );
                    if is_hunk {
                        hdr = self.hunk_actions(hdr, key, page_lines, line_index, cx);
                    }
                    if let Some(hunk_range) = hunk_sel {
                        hdr = hdr.child(
                            crate::kit::toolbar_button(
                                p,
                                SharedString::from(format!(
                                    "review-hunk-note-{index}-{line_index}"
                                )),
                                "+ Note",
                                true,
                                cx.listener(move |s, _, window, cx| {
                                    let input = s.ensure_review_note_input(window, cx);
                                    match s
                                        .review
                                        .selection
                                        .as_mut()
                                        .filter(|sel| sel.key == hunk_key)
                                    {
                                        Some(sel) => sel.range = Some(hunk_range.clone()),
                                        None => {
                                            s.review.selection = Some(FileSelection {
                                                key: hunk_key.clone(),
                                                staged: Vec::new(),
                                                range: Some(hunk_range.clone()),
                                            });
                                        }
                                    }
                                    input.update(cx, |ed, cx| ed.focus(window, cx));
                                    cx.notify();
                                }),
                            )
                            .tooltip("Select this hunk and add a review note"),
                        );
                    }
                    rows = rows.child(hdr);
                }
                SplitRow::Pair { left, right } => {
                    let left_cell = self.render_split_side(
                        p,
                        index,
                        "left",
                        key,
                        patches,
                        left,
                        syntax_spans,
                        selecting,
                        &mut lines,
                        cx,
                    );
                    let right_cell = self.render_split_side(
                        p,
                        index,
                        "right",
                        key,
                        patches,
                        right,
                        syntax_spans,
                        selecting,
                        &mut lines,
                        cx,
                    );
                    rows = rows.child(
                        row()
                            .w_full()
                            .min_w_0()
                            .items_stretch()
                            .child(left_cell)
                            .child(div().w(px(1.)).flex_shrink_0().bg(rgb(p.line)))
                            .child(right_cell),
                    );
                }
            }
        }

        lines.around(rows).into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn render_split_side(
        &self,
        p: Palette,
        index: usize,
        side_tag: &'static str,
        key: &FileKey,
        patches: &[&FileChange],
        cell: Option<SplitCell>,
        syntax_spans: &[Vec<(std::ops::Range<usize>, HighlightStyle)>],
        selecting: Option<&FileSelection>,
        lines: &mut selectable::Lines,
        cx: &Context<Self>,
    ) -> Div {
        let Some(cell) = cell else {
            return div().flex_1().min_w_0().min_h(px(21.)).bg(rgb(p.nav));
        };
        let (num_label, num_ink, row_tint) = match cell.kind {
            SplitKind::Removed => (
                format!("−{}", cell.location.before_number().unwrap_or(0)),
                p.error,
                Some(mix(p.panel, p.error, 14)),
            ),
            SplitKind::Added => (
                format!("+{}", cell.location.after_number().unwrap_or(0)),
                p.success,
                Some(mix(p.panel, p.success, 14)),
            ),
            SplitKind::Context => {
                let num = if side_tag == "left" {
                    cell.location.before_number()
                } else {
                    cell.location.after_number()
                }
                .unwrap_or(0);
                (num.to_string(), p.muted, None)
            }
        };

        let selected = selecting.is_some_and(|sel| {
            sel.range
                .as_ref()
                .is_some_and(|range| range.includes(patches, &cell.location))
        });

        let spans = syntax_spans
            .get(cell.line_index)
            .cloned()
            .unwrap_or_default();
        let mut styled = lines.line(cell.text);
        if !spans.is_empty() {
            styled = styled.with_highlights(spans);
        }

        let gutter = if selecting.is_some() {
            let description = cell.location.description();
            let source = cell.location.source(patches).clone();
            let location = cell.location;
            let selection_key = key.clone();
            let button_id = if side_tag == "left" || cell.kind == SplitKind::Added {
                format!("review-line-{index}-{}", cell.line_index)
            } else {
                format!("review-line-r-{index}-{}", cell.line_index)
            };
            crate::kit::toolbar_button(
                p,
                SharedString::from(button_id),
                num_label,
                true,
                cx.listener(move |s, _, window, cx| {
                    let _ = s.ensure_review_note_input(window, cx);
                    if let Some(selection) = s
                        .review
                        .selection
                        .as_mut()
                        .filter(|selection| selection.key == selection_key)
                    {
                        selection.range = Some(Selection::select(
                            selection.range.take(),
                            source.clone(),
                            location.clone(),
                        ));
                        cx.notify();
                    }
                }),
            )
            .w(px(40.))
            .h(px(21.))
            .px_1()
            .flex_shrink_0()
            .font_family(cx.theme().mono_font_family.clone())
            .text_size(p.text(Step::Meta))
            .accessibility_label(description)
            .into_any_element()
        } else {
            div()
                .w(px(40.))
                .h(px(21.))
                .px_1()
                .flex_shrink_0()
                .font_family(cx.theme().mono_font_family.clone())
                .text_size(p.text(Step::Meta))
                .text_color(rgb(num_ink))
                .child(num_label)
                .into_any_element()
        };

        row()
            .flex_1()
            .min_w_0()
            .items_start()
            .when(selected, |r| r.bg(rgb(p.hover)))
            .when(!selected, |r| {
                r.when_some(row_tint, |r, tint| r.bg(rgb(tint)))
            })
            .child(gutter)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .font_family(cx.theme().mono_font_family.clone())
                    .text_size(p.text(Step::Meta))
                    .text_color(rgb(p.fg))
                    .child(styled),
            )
    }

    #[allow(clippy::too_many_arguments)]
    fn render_inline_review_note_box(
        &self,
        p: Palette,
        key: &FileKey,
        path_label: &str,
        scope_tag: Option<&str>,
        staged: Vec<Excerpt>,
        had_range: bool,
        active_excerpt: Option<Excerpt>,
        cx: &Context<Self>,
    ) -> Div {
        let key_for_add = key.clone();
        let key_for_stage = key.clone();
        let path_for_add = path_label.to_owned();
        let scope_for_add = scope_tag.map(str::to_owned);
        let move_locked = self.live_move_locked();

        let mut combined: Vec<Excerpt> = staged.clone();
        if let Some(ref ex) = active_excerpt
            && !combined.iter().any(|existing| existing.same_range(ex))
        {
            combined.push(ex.clone());
        }

        let summary_text = if combined.is_empty() {
            if had_range {
                "The diff changed — choose a line or hunk again.".into()
            } else {
                "Click a line number (or + Note on a hunk) to select a range.".into()
            }
        } else if combined.len() == 1 {
            format!("{path_label} · {}", combined[0].label)
        } else {
            let labels: Vec<&str> = combined.iter().map(|e| e.label.as_str()).collect();
            format!(
                "{path_label} · {} ranges ({})",
                combined.len(),
                labels.join("; ")
            )
        };

        let can_stage_another = active_excerpt.is_some();
        let stage_excerpt = active_excerpt;

        let mut card = col()
            .gap_2()
            .mt_1()
            .p_2()
            .rounded(px(6.))
            .bg(rgb(p.nav))
            .border_1()
            .border_color(rgb(p.line_strong))
            .child(
                row()
                    .flex_wrap()
                    .justify_between()
                    .items_center()
                    .gap_2()
                    .child(micro_label(p, "INLINE REVIEW NOTE"))
                    .child(small(p, summary_text)),
            );

        let contexts_full = self.store.as_ref().is_some_and(|store| {
            store.contexts(Some(&key.0)).len() >= ox_desk_core::mentions::MAX_QUEUE_DEPTH
        });
        if move_locked {
            card = card.child(small(p, "This conversation is read-only on this host."));
        } else {
            if let Some(editor) = &self.review.note_input {
                card = card.child(input(editor));
            }
            if contexts_full {
                card = card.child(
                    div()
                        .text_size(p.text(Step::Meta))
                        .text_color(rgb(p.warning))
                        .child(patch::REVIEW_CONTEXT_FULL_NOTICE),
                );
            }
        }

        card.child(
            row()
                .gap_1()
                .flex_wrap()
                .items_center()
                .child(button(
                    p,
                    "add-review-to-composer",
                    "Add to composer",
                    false,
                    !move_locked && !combined.is_empty(),
                    cx.listener(move |s, _, window, cx| {
                        s.add_review_note(
                            &key_for_add,
                            &path_for_add,
                            scope_for_add.as_deref(),
                            &combined,
                            window,
                            cx,
                        );
                    }),
                ))
                .when(can_stage_another, |r| {
                    r.child(
                        crate::kit::toolbar_button(
                            p,
                            "stage-review-range",
                            "+ Add another hunk",
                            true,
                            cx.listener(move |s, _, _, cx| {
                                if let (Some(sel), Some(ex)) = (
                                    s.review
                                        .selection
                                        .as_mut()
                                        .filter(|sel| sel.key == key_for_stage),
                                    stage_excerpt.as_ref(),
                                ) {
                                    if !sel.staged.iter().any(|existing| existing.same_range(ex)) {
                                        sel.staged.push(ex.clone());
                                    }
                                    sel.range = None;
                                    cx.notify();
                                }
                            }),
                        )
                        .tooltip("Keep this range and select another hunk in this file"),
                    )
                })
                .child(crate::kit::toolbar_button(
                    p,
                    "clear-review-selection",
                    "Start over",
                    had_range || !staged.is_empty(),
                    cx.listener(|s, _, _, cx| {
                        if let Some(selection) = s.review.selection.as_mut() {
                            selection.staged.clear();
                            selection.range = None;
                            cx.notify();
                        }
                    }),
                ))
                .child(crate::kit::toolbar_button(
                    p,
                    "cancel-review-selection",
                    "Cancel",
                    true,
                    cx.listener(|s, _, window, cx| {
                        s.clear_review_note(window, cx);
                        cx.notify();
                    }),
                )),
        )
    }

    fn add_review_note(
        &mut self,
        key: &FileKey,
        path_label: &str,
        scope_tag: Option<&str>,
        excerpts: &[Excerpt],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.live_move_locked() || excerpts.is_empty() {
            return;
        }
        let Some(store) = self.store.as_ref() else {
            return;
        };
        if store.selected() != Some(key.0.as_str()) {
            return;
        }
        let patches_valid = if self.review.scope == ReviewScope::Turn {
            store
                .transcript(&key.0)
                .and_then(|thread| thread.reviews.get(&key.1))
                .and_then(|turn| {
                    turn.file_groups()
                        .into_iter()
                        .find(|(path, _)| *path == key.2)
                })
                .is_some_and(|(_, patches)| excerpts.iter().all(|ex| ex.matches_patch(&patches)))
        } else {
            store
                .git_diff_state()
                .and_then(|st| st.changes.iter().find(|fc| fc.path == key.2))
                .is_some_and(|fc| {
                    let patches = [fc];
                    excerpts.iter().all(|ex| ex.matches_patch(&patches))
                })
        };
        if !patches_valid {
            cx.notify();
            return;
        }
        let note_text = self
            .review
            .note_input
            .as_ref()
            .map(|ed| ed.read(cx).value().to_string())
            .unwrap_or_default();
        let owner = Some(key.0.clone());
        let effective_tag = if self.review.scope == ReviewScope::Turn
            && note_text.trim().is_empty()
            && excerpts.len() == 1
        {
            None
        } else {
            scope_tag
        };
        let Some(store) = &mut self.store else {
            return;
        };
        let staged_result = patch::try_stage_review_contexts(
            store.contexts_mut(owner.as_deref()),
            path_label,
            effective_tag,
            excerpts,
            &note_text,
        );
        match staged_result {
            Ok(_) => {
                if store.notice() == Some(patch::REVIEW_CONTEXT_FULL_NOTICE) {
                    store.dismiss_notice();
                }
                self.schedule_draft_save(cx);
            }
            Err(notice) => {
                store.post_notice(notice);
                cx.notify();
                return;
            }
        }
        self.clear_review_note(window, cx);
        // Narrow layouts show the review instead of the composer.
        if self.pane_width - px(self.review_width as f32 + 5.) < px(500.) {
            self.review.open = false;
            self.review_layout_changed(cx);
        }
        self.focus_editor_for = Some(owner.clone());
        cx.notify();
    }
}
