//! Keys the composer takes before its text field: the file and command list, earlier
//! prompts, and Escape. Host::palette_keys calls in here after the palette, the transcript's
//! Find bar and the sidebar have had their turn.
use super::{terminal_review::INLINE_TERMINAL, workbench::Workbench};
use crate::{
    appearance::{Palette, Step},
    kit::{col, row},
};
use gpui::{prelude::FluentBuilder, *};
use gpui_component::input::TextareaState;
use ox_desk_core::{
    actions::Action,
    mentions::{tag, token},
    store::Store,
    transcript::{Row, item::Item},
};
use std::time::{Duration, Instant};

/// An Escape this soon after another one never stops a turn. A held key and a second press
/// meant for the same popup both arrive within it.
const ESCAPE_SETTLES: Duration = Duration::from_millis(500);
const LIST_HEIGHT: f32 = 220.;

#[derive(Default)]
pub(super) struct ComposerKeys {
    /// The highlighted row of the open list.
    index: usize,
    /// The word whose list Escape closed. It stays closed until that word changes.
    dismissed: Option<String>,
    scroll: ScrollHandle,
    recalled: Option<Recalled>,
    escaped: Option<Instant>,
}

/// The key context of a surface that closes itself on Escape while it has the keyboard, so
/// that nothing behind it closes first.
pub(crate) const OWN_ESCAPE: &str = "OwnEscape";

/// Files for an `@` word, or commands for a draft that starts with `/`.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Completion {
    /// The word being completed, as typed.
    word: String,
    /// Whether the word already names a row in full, so Enter on the first row has nothing
    /// left to insert.
    complete: bool,
    files: bool,
    rows: Vec<CompletionRow>,
}

#[derive(Debug, PartialEq, Eq)]
struct CompletionRow {
    value: String,
    note: String,
}

#[derive(Debug, PartialEq, Eq)]
enum ListKey {
    Highlight(usize),
    Accept(usize),
    Dismiss,
    Pass,
}

impl Completion {
    fn key(&self, key: &str, index: usize) -> ListKey {
        let last = self.rows.len().saturating_sub(1);
        let index = index.min(last);
        match key {
            "up" => ListKey::Highlight(index.saturating_sub(1)),
            "down" => ListKey::Highlight((index + 1).min(last)),
            "tab" => ListKey::Accept(index),
            // The highlighted file may differ from a path typed in full.
            "enter" if self.files && self.word[1..] == self.rows[index].value => ListKey::Pass,
            "enter"
                if !self.files
                    && self.complete
                    && (index == 0 || self.rows[index].value == self.word.trim()) =>
            {
                ListKey::Pass
            }
            "enter" => ListKey::Accept(index),
            "escape" => ListKey::Dismiss,
            _ => ListKey::Pass,
        }
    }
}

/// The list for this draft and caret, before Escape hides it.
fn completion(
    store: &Store,
    hosts: &[String],
    owner: Option<&str>,
    text: &str,
    caret: usize,
) -> Option<Completion> {
    if let Some(range) = token(text, caret) {
        let word = text[range].to_owned();
        let (files, _) = store.mention_matches(owner, &word[1..]);
        let mut rows: Vec<_> = files
            .iter()
            .map(|path| CompletionRow {
                value: path.to_string_lossy().into_owned(),
                note: "FILE".into(),
            })
            .collect();
        let refs = store.references(owner, &word[1..], hosts.iter().map(String::as_str));
        let mut offset = rows.len().min(1);
        for badge in ["HOST", "MODEL", "THREAD"] {
            if let Some((value, _)) = refs.iter().find(|(_, b)| *b == badge) {
                rows.insert(
                    offset,
                    CompletionRow {
                        value: value.clone(),
                        note: badge.into(),
                    },
                );
                offset += 1;
            }
        }
        for (value, badge) in refs {
            if !rows.iter().take(offset).any(|r| r.value == value) {
                rows.push(CompletionRow {
                    value,
                    note: badge.into(),
                });
            }
        }
        return Some(Completion {
            word,
            complete: false,
            files: true,
            rows,
        });
    }
    // Commands the runtime has not reported yet would be missing from the list.
    if store.parse_command(owner, text).is_none()
        || !store.has_command_schema()
        || store.commands_loading()
    {
        return None;
    }
    // Desktop can carry out every row: the ones a session cannot run open its terminal.
    let rows: Vec<_> = ox_desk_core::slash::suggestions(text, &store.command_caps(owner), |_| true)
        .into_iter()
        .map(|row| CompletionRow {
            value: row.command,
            note: row.label,
        })
        .collect();
    let draft = text.trim();
    Some(Completion {
        word: text.to_owned(),
        complete: rows.iter().any(|row| row.value == draft),
        files: false,
        rows,
    })
}

/// A prompt put back in the composer with Up.
#[derive(Debug, PartialEq, Eq)]
struct Recalled {
    owner: Option<String>,
    /// How many prompts back from the newest, starting at 0.
    back: usize,
    text: String,
}

/// The prompt that Up or Down moves to, as its distance from the newest one. `Some(None)`
/// goes past the newest, back to the empty draft. `None` leaves the key to the field.
fn step_history(count: usize, back: Option<usize>, up: bool) -> Option<Option<usize>> {
    match (back, up) {
        (None, true) if count > 0 => Some(Some(0)),
        (None, _) => None,
        (Some(back), true) => Some(Some((back + 1).min(count.saturating_sub(1)))),
        (Some(0), false) => Some(None),
        (Some(back), false) => Some(Some(back - 1)),
    }
}

/// What the user typed in this conversation, newest first. Text another session sent, the
/// context a handoff carried and attachments are not prompts to repeat.
fn prompts(store: &Store, thread: &str) -> Vec<String> {
    let Some(transcript) = store.transcript(thread) else {
        return Vec::new();
    };
    let mut prompts: Vec<String> = Vec::new();
    for index in (0..transcript.len()).rev() {
        let Some(Row::Message(key)) = transcript.row(index) else {
            continue;
        };
        let Some(Item::UserMessage { content, source }) =
            transcript.entry(key).map(|entry| &entry.item)
        else {
            continue;
        };
        let text = content
            .iter()
            .filter_map(|part| part.text.as_deref())
            .collect::<Vec<_>>()
            .join("\n");
        if ox_desk_core::session_message::relay(*source, &text).is_some() {
            continue;
        }
        let text = ox_desk_core::handoff::fold(store.origin(thread), transcript, key, &text)
            .map_or(text.as_str(), |(_, request)| request)
            .trim();
        if !text.is_empty() && prompts.last().map(String::as_str) != Some(text) {
            prompts.push(text.to_owned());
        }
    }
    prompts
}

/// Replace the whole draft and leave the caret at its end.
fn replace_draft(editor: &Entity<TextareaState>, text: String, window: &mut Window, cx: &mut App) {
    editor.update(cx, |edit, cx| {
        let all = 0..edit.value().len();
        edit.set_selected_range(all, cx);
        edit.replace(text, window, cx);
        edit.focus_handle(cx).focus(window, cx);
    });
}

fn keyboard_in(context: &str, window: &Window) -> bool {
    window
        .context_stack()
        .iter()
        .any(|entry| entry.contains(context))
}

impl Workbench {
    fn composer_editor(&self) -> Option<(Option<String>, Entity<TextareaState>)> {
        let owner = self.store.as_ref()?.selected().map(str::to_owned);
        let editor = self.editors.get(&owner)?.clone();
        Some((owner, editor))
    }

    /// The composer, when it has the keyboard and no input method is composing in it.
    fn typing_in_composer(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<(Option<String>, Entity<TextareaState>)> {
        let (owner, editor) = self.composer_editor()?;
        let typing = editor.read(cx).focus_handle(cx).is_focused(window)
            && editor.update(cx, |field, cx| {
                field.marked_text_range(window, cx).is_none()
            });
        typing.then_some((owner, editor))
    }

    pub(super) fn open_completion(&self, cx: &App) -> Option<Completion> {
        let store = self.store.as_ref()?;
        let (owner, editor) = self.composer_editor()?;
        let editor = editor.read(cx);
        completion(
            store,
            &self.mention_hosts,
            owner.as_deref(),
            &editor.value(),
            editor.cursor(),
        )
        .filter(|list| !list.rows.is_empty() && self.keys.dismissed.as_deref() != Some(&list.word))
    }

    /// The draft changed: start at the first row, and forget a dismissal of another word.
    pub(super) fn completion_changed(&mut self, editor: &Entity<TextareaState>, cx: &App) {
        self.keys.index = 0;
        self.keys.scroll.scroll_to_item(0);
        let editor = editor.read(cx);
        let text = editor.value();
        let word = token(&text, editor.cursor()).map_or(text.as_ref(), |range| &text[range]);
        if self.keys.dismissed.as_deref() != Some(word) {
            self.keys.dismissed = None;
        }
    }

    fn accept_completion(
        &mut self,
        list: &Completion,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (Some(row), Some((_, editor))) = (list.rows.get(index), self.composer_editor()) else {
            return;
        };
        if !list.files {
            replace_draft(&editor, row.value.clone(), window, cx);
            return;
        }
        editor.update(cx, |edit, cx| {
            let text = edit.value();
            let Some(range) =
                token(&text, edit.cursor()).filter(|at| text[at.clone()] == list.word)
            else {
                return;
            };
            edit.set_selected_range(range, cx);
            edit.replace(format!("{} ", tag(&row.value)), window, cx);
            edit.focus_handle(cx).focus(window, cx);
        });
    }

    /// Up, Down, Tab and Enter without modifiers. Returns whether the composer used the key.
    pub(super) fn composer_key(
        &mut self,
        key: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some((owner, editor)) = self.typing_in_composer(window, cx) else {
            return false;
        };
        if !matches!(key, "stash" | "raw")
            && let Some(list) = self.open_completion(cx)
        {
            match list.key(key, self.keys.index) {
                ListKey::Highlight(index) => {
                    self.keys.index = index;
                    self.keys.scroll.scroll_to_item(index);
                }
                ListKey::Accept(index) => self.accept_completion(&list, index, window, cx),
                ListKey::Dismiss => self.keys.dismissed = Some(list.word),
                ListKey::Pass => return false,
            }
            cx.notify();
            return true;
        }
        match key {
            "stash" => {
                if let Some(store) = &mut self.store {
                    store.stash(owner.as_deref(), None);
                    self.schedule_draft_save(cx);
                    cx.notify();
                }
                true
            }
            "raw" => {
                if let Some(text) = cx.read_from_clipboard().and_then(|c| c.text()) {
                    editor.update(cx, |e, cx| e.replace(text, window, cx));
                }
                true
            }
            "up" => self.recall(owner, &editor, true, window, cx),
            "down" => self.recall(owner, &editor, false, window, cx),
            _ => false,
        }
    }

    /// Step through earlier prompts. A draft of the user's own is never replaced: this
    /// starts from an empty composer, and goes on only while the recalled text is untouched
    /// and the caret is at one of its ends.
    fn recall(
        &mut self,
        owner: Option<String>,
        editor: &Entity<TextareaState>,
        up: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let (text, caret) = {
            let state = editor.read(cx);
            (state.value(), state.cursor())
        };
        let back = self
            .keys
            .recalled
            .as_ref()
            .filter(|recalled| {
                recalled.owner == owner
                    && recalled.text == text.as_ref()
                    && (caret == 0 || caret == text.len())
            })
            .map(|recalled| recalled.back);
        if back.is_none() && !text.is_empty() {
            return false;
        }
        let (Some(store), Some(thread)) = (&self.store, owner.as_deref()) else {
            return false;
        };
        let prompts = prompts(store, thread);
        let Some(next) = step_history(prompts.len(), back, up) else {
            return false;
        };
        let text = next.and_then(|back| prompts.get(back).cloned());
        self.keys.recalled =
            next.zip(text.clone())
                .map(|(back, text)| Recalled { owner, back, text });
        replace_draft(editor, text.unwrap_or_default(), window, cx);
        // A recalled command or @file is not a request to complete it.
        let state = editor.read(cx);
        let draft = state.value();
        self.keys.dismissed = Some(
            token(&draft, state.cursor())
                .map_or(draft.as_ref(), |range| &draft[range])
                .to_owned(),
        );
        cx.notify();
        true
    }

    /// Note an Escape. Returns whether it came on its own, not while an earlier one settles.
    pub(super) fn escape_pressed(&mut self) -> bool {
        self.keys
            .escaped
            .replace(Instant::now())
            .is_none_or(|earlier| earlier.elapsed() > ESCAPE_SETTLES)
    }

    /// Whether Escape belongs to something with its own handling: a menu, anything in the
    /// inline terminal's card, or a sheet or preview that closes itself.
    pub(super) fn escape_is_taken(&self, window: &Window) -> bool {
        ["PopupMenu", INLINE_TERMINAL, OWN_ESCAPE]
            .iter()
            .any(|context| keyboard_in(context, window))
    }

    /// Escape in the conversation: close what is open on top, and with nothing open stop the
    /// running turn, as Codex and Claude Code do in a terminal. The draft stays.
    pub(super) fn escape(
        &mut self,
        on_its_own: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let typing = self.typing_in_composer(window, cx);
        if typing.is_none()
            && self
                .composer_editor()
                .is_some_and(|(_, editor)| editor.read(cx).focus_handle(cx).is_focused(window))
        {
            // The input method closes its own candidates.
            return false;
        }
        if typing.is_some() && self.composer_key("escape", window, cx) {
            return true;
        }
        if self.dismiss_top(window, cx) {
            return true;
        }
        let (Some(store), Some((Some(thread), _))) = (&self.store, typing) else {
            return false;
        };
        let running = store
            .transcript(&thread)
            .is_some_and(|transcript| transcript.active_turn().is_some());
        let waiting = store
            .asks()
            .iter()
            .any(|ask| ask.thread.as_deref() == Some(&thread));
        if self.model_picker.is_some() || !running || waiting {
            return false;
        }
        if on_its_own {
            self.action(cx, Action::Stop(thread));
        }
        true
    }

    pub(super) fn completion_list(
        &self,
        list: Completion,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let p = Palette::get(cx);
        let current = self.keys.index.min(list.rows.len() - 1);
        let list = std::rc::Rc::new(list);
        let rows = list.rows.iter().enumerate().map(|(index, entry)| {
            let active = index == current;
            let chosen = list.clone();
            crate::kit::nav_row(
                ("completion", index),
                entry.value.clone(),
                f32::from(p.text(Step::Ui)) + 12.,
                true,
                cx.listener(move |s, _, window, cx| {
                    // The draft may have moved on between the press and its release.
                    if s.open_completion(cx).as_ref() == Some(&*chosen) {
                        s.accept_completion(&chosen, index, window, cx);
                        cx.notify();
                    }
                }),
            )
            .when(active, |line| line.bg(rgb(p.raised)))
            .child(
                row()
                    .w_full()
                    .min_w_0()
                    .gap(px(crate::kit::SPACE_M))
                    .when(list.files, |line| {
                        line.child(
                            div()
                                .w(px(80.))
                                .flex_shrink_0()
                                .font_family(crate::appearance::LABEL_FONT)
                                .text_size(p.text(Step::Meta))
                                .text_color(rgb(p.accent))
                                .child(format!(
                                    "{} {}",
                                    match entry.note.as_str() {
                                        "HOST" => ">_",
                                        "MODEL" => "<>",
                                        "THREAD" => "# ",
                                        _ => "//",
                                    },
                                    entry.note
                                )),
                        )
                    })
                    .child(
                        div()
                            .flex_shrink_0()
                            .max_w_full()
                            .truncate()
                            .font_family(crate::appearance::LABEL_FONT)
                            .text_size(p.text(Step::Meta))
                            .text_color(rgb(if active { p.fg } else { p.muted }))
                            .child(entry.value.clone()),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(p.text(Step::Meta))
                            .text_color(rgb(p.muted))
                            .child(if list.files {
                                if entry.note == "FILE" {
                                    String::new()
                                } else {
                                    "Reference only".into()
                                }
                            } else {
                                entry.note.clone()
                            }),
                    ),
            )
        });
        col()
            .id("composer-completions")
            .role(Role::ListBox)
            .aria_label(if list.files { "References" } else { "Commands" })
            .w_full()
            .max_h(px(LIST_HEIGHT))
            .overflow_y_scroll()
            .track_scroll(&self.keys.scroll)
            .children(rows)
    }
}

#[cfg(test)]
mod tests {
    use super::{Completion, CompletionRow, ListKey, step_history};

    fn list(word: &str, files: bool, rows: &[&str]) -> Completion {
        Completion {
            word: word.into(),
            complete: rows.contains(&word.trim()),
            files,
            rows: rows
                .iter()
                .map(|value| CompletionRow {
                    value: (*value).into(),
                    note: String::new(),
                })
                .collect(),
        }
    }

    #[test]
    fn enter_takes_the_highlighted_row_until_the_word_is_complete() {
        let files = list("@src/li", true, &["src/lib.rs", "src/list.rs"]);
        assert_eq!(files.key("enter", 1), ListKey::Accept(1));
        assert_eq!(files.key("tab", 0), ListKey::Accept(0));
        // A path typed in full goes with the message on the first Enter.
        let typed = list("@src/lib.rs", true, &["src/lib.rs", "src/lib.rs.bak"]);
        assert_eq!(typed.key("enter", 0), ListKey::Pass);
        assert_eq!(typed.key("enter", 1), ListKey::Accept(1));

        let commands = list("/com", false, &["/compact", "/commit"]);
        assert_eq!(commands.key("enter", 0), ListKey::Accept(0));
        let complete = list("/goal", false, &["/goal", "/goal pause"]);
        assert_eq!(complete.key("enter", 0), ListKey::Pass);
        assert_eq!(complete.key("tab", 1), ListKey::Accept(1));
        assert_eq!(complete.key("enter", 1), ListKey::Accept(1));
    }

    #[test]
    fn enter_runs_a_bare_command_that_also_takes_a_choice() {
        let caps = ox_desk_core::slash::Capabilities {
            speed: true,
            ..Default::default()
        };
        let rows = ox_desk_core::slash::suggestions("/speed", &caps, |_| true);
        let rows: Vec<_> = rows.iter().map(|row| row.command.as_str()).collect();
        assert_eq!(rows, ["/speed", "/speed default"]);
        assert_eq!(list("/speed", false, &rows).key("enter", 0), ListKey::Pass);
    }

    #[test]
    fn arrows_stay_inside_the_list_and_escape_closes_it() {
        let files = list("@a", true, &["a", "ab"]);
        assert_eq!(files.key("up", 0), ListKey::Highlight(0));
        assert_eq!(files.key("down", 0), ListKey::Highlight(1));
        assert_eq!(files.key("down", 1), ListKey::Highlight(1));
        // Fewer matches arrived than the highlight counted on.
        assert_eq!(files.key("tab", 9), ListKey::Accept(1));
        assert_eq!(files.key("escape", 0), ListKey::Dismiss);
        assert_eq!(files.key("left", 0), ListKey::Pass);
    }

    #[test]
    fn history_steps_back_to_the_oldest_and_forward_to_an_empty_draft() {
        assert_eq!(step_history(0, None, true), None);
        assert_eq!(step_history(2, None, false), None);
        assert_eq!(step_history(2, None, true), Some(Some(0)));
        assert_eq!(step_history(2, Some(0), true), Some(Some(1)));
        assert_eq!(step_history(2, Some(1), true), Some(Some(1)));
        assert_eq!(step_history(2, Some(1), false), Some(Some(0)));
        assert_eq!(step_history(2, Some(0), false), Some(None));
    }
}
