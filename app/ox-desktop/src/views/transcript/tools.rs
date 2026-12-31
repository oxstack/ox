//! Transcript operations work on display items, independently of the owning runtime.
use super::{TranscriptView, Workbench, cards};
use crate::{
    appearance::Palette,
    kit::{button, field},
    row,
};
use gpui::{prelude::FluentBuilder, *};
use gpui_component::{
    input::{Input, InputEvent, InputState},
    menu::{PopupMenu, PopupMenuItem},
};
use ox_desk_core::{
    store::Store,
    transcript::{
        Entry, ItemKey, Row, Transcript,
        item::{Content, Item},
    },
};
use std::{
    borrow::Cow,
    cell::Cell,
    collections::{HashMap, HashSet},
    ops::Range,
    rc::Rc,
};

/// Moves the box of the tool output that Find stopped at.
#[derive(Clone, Default)]
pub(super) struct OutputScroll {
    pub(super) handle: ScrollHandle,
    /// Where the match really is, below lines that wrap or along its own, is only known once
    /// the text has been laid out.
    pending: Rc<Cell<bool>>,
}

impl OutputScroll {
    fn to_line(line: usize, height: Pixels) -> Self {
        let scroll = ScrollHandle::new();
        let above = line.saturating_sub(CONTEXT_LINES);
        scroll.set_offset(point(px(0.), -height * above as f32));
        Self {
            handle: scroll,
            pending: Rc::new(Cell::new(true)),
        }
    }

    /// Placed after the text: scrolls its box, once, to `found` within `text`.
    pub(super) fn reveal(&self, text: TextLayout, found: Range<usize>) -> impl IntoElement + use<> {
        let Self { handle, pending } = self.clone();
        canvas(
            move |_, window, _| {
                if !pending.take() {
                    return;
                }
                let (Some(start), Some(end)) = (
                    text.position_for_index(found.start),
                    text.position_for_index(found.end),
                ) else {
                    return;
                };
                let left = text.bounds().left();
                let (view, now, most) = (handle.bounds(), handle.offset(), handle.max_offset());
                let x = sideways_offset(start.x - left, end.x - left, view.size.width);
                let y = downward_offset(now.y, start.y - view.top(), text.line_height());
                let offset = point(x.max(-most.x), y.max(-most.y));
                if offset != now {
                    handle.set_offset(offset);
                    // This frame already placed the text.
                    window.on_next_frame(|window, _| window.refresh());
                }
            },
            |_, _, _, _| {},
        )
        .absolute()
    }
}

/// How far to move a line so that a match from `left` to `right` shows in a box `width` wide:
/// not at all when it already does, and otherwise with some of the line before it.
fn sideways_offset(left: Pixels, right: Pixels, width: Pixels) -> Pixels {
    if right + MATCH_MARGIN <= width {
        px(0.)
    } else {
        (width / 3. - left).min(px(0.))
    }
}

/// Where to scroll a box now at `offset` so that a match `top` below its upper edge has only
/// some lines above it: nowhere when it already does. The conversation can cut off the lower
/// part of the box, so a match further down in it may be out of sight.
fn downward_offset(offset: Pixels, top: Pixels, line: Pixels) -> Pixels {
    let above = line * CONTEXT_LINES as f32;
    if top >= px(0.) && top <= above + line {
        offset
    } else {
        (offset - top + above).min(px(0.))
    }
}

/// Lines kept above a match in a tool's output.
const CONTEXT_LINES: usize = 2;
/// Room for the output box's padding and a little text after a match.
const MATCH_MARGIN: Pixels = px(24.);
/// More highlights than anyone reads would only slow the row down.
const MARK_LIMIT: usize = 1000;

pub(super) struct Find {
    input: Entity<InputState>,
    pub(super) selected: Option<ItemKey>,
    /// What the shown result was found with, in lower case.
    pub(super) query: String,
    pub(super) output: OutputScroll,
    /// The selected match still has to be brought into view.
    pub(super) reveal: Rc<Cell<bool>>,
    result: String,
    pub(super) paging: bool,
    /// Where the history began when the page was asked for: a page that only
    /// extends the first row still moves it, so find keeps paging back.
    pub(super) paged_from: Option<String>,
    /// Where focus returns when the bar closes.
    previous_focus: Option<FocusHandle>,
    /// Lowercased searchable text per item with a cheap size signature, so a keystroke does not
    /// rebuild and re-lowercase every output.
    lowered: HashMap<ItemKey, (usize, String)>,
    _events: Subscription,
}

pub(super) fn find_ink(p: Palette) -> Hsla {
    rgb(p.accent).alpha(0.35).into()
}

pub(super) fn find_mark(p: Palette) -> HighlightStyle {
    HighlightStyle {
        background_color: Some(find_ink(p)),
        ..Default::default()
    }
}

/// Where `query`, given in lower case, appears in `text` whatever its case.
pub(super) fn occurrences(text: &str, query: &str) -> Vec<Range<usize>> {
    if query.is_empty() {
        return Vec::new();
    }
    // Lower case can be longer or shorter than the original, so walk both side by side. The
    // offsets only grow.
    let mut characters = text.chars();
    let (mut lower, mut original) = (0, 0);
    let mut original_offset = |offset: usize| {
        while lower < offset
            && let Some(c) = characters.next()
        {
            lower += c.to_lowercase().map(char::len_utf8).sum::<usize>();
            original += c.len_utf8();
        }
        original
    };
    text.to_lowercase()
        .match_indices(query)
        .take(MARK_LIMIT)
        .map(|(start, found)| original_offset(start)..original_offset(start + found.len()))
        .filter(|range| !range.is_empty())
        .collect()
}

/// What an entry copies as. A picture without a path has no words to copy.
pub(super) fn entry_text(entry: &Entry) -> Cow<'_, str> {
    text_of(entry, None)
}

/// What Find looks through: also the label a picture without a path is shown with.
fn searched_text(entry: &Entry) -> Cow<'_, str> {
    text_of(entry, Some(super::sent::IMAGE))
}

fn message_text(content: &[Content], picture: Option<&str>) -> String {
    content
        .iter()
        .filter_map(|part| part.text.as_deref().or(part.path.as_deref()).or(picture))
        .collect::<Vec<_>>()
        .join("\n")
}

fn relay_text(
    text: String,
    source: Option<ox_desk_core::session_message::Source>,
    searching: bool,
) -> String {
    ox_desk_core::session_message::relay(source, &text).map_or(text, |m| {
        if searching && m.status == "MESSAGE" {
            format!("{}\n{}", m.sender, m.text)
        } else {
            m.excerpt()
        }
    })
}

fn text_of<'a>(entry: &'a Entry, picture: Option<&str>) -> Cow<'a, str> {
    match &entry.item {
        Item::UserMessage { content, source } => {
            let text = message_text(content, picture);
            relay_text(text, *source, picture.is_some()).into()
        }
        Item::Reasoning { summary } => summary.join("\n\n").into(),
        Item::Plan { text } | Item::AgentMessage { text, .. } => text.as_str().into(),
        _ => cards::full_text(entry).into(),
    }
}

/// Cheap change signature: streamed items only grow, so their text lengths identify a revision.
fn signature(entry: &Entry) -> usize {
    let own = match &entry.item {
        Item::UserMessage { content, .. } => content
            .iter()
            .map(|c| c.text.as_deref().or(c.path.as_deref()).map_or(0, str::len))
            .sum(),
        Item::Reasoning { summary } => summary.iter().map(String::len).sum(),
        Item::Plan { text } | Item::AgentMessage { text, .. } => text.len(),
        Item::CommandExecution {
            aggregated_output,
            exit_code,
            ..
        } => aggregated_output.as_deref().map_or(0, str::len) + exit_code.is_some() as usize,
        Item::FileChange { changes, .. } => changes.iter().map(|c| c.diff.len()).sum(),
        _ => 0,
    };
    own + entry.output.len()
}

fn matches(
    t: &Transcript,
    query: &str,
    hide_thinking: bool,
    cache: &mut HashMap<ItemKey, (usize, String)>,
) -> Vec<(usize, ItemKey)> {
    let mut found = Vec::new();
    if query.is_empty() {
        return found;
    }
    for index in 0..t.len() {
        let mut has_text = |k: &ItemKey| {
            t.entry(k).is_some_and(|entry| {
                if hide_thinking && matches!(entry.item, Item::Reasoning { .. }) {
                    return false;
                }
                let sig = signature(entry);
                let lowered = match cache.entry(k.clone()) {
                    std::collections::hash_map::Entry::Occupied(mut slot) => {
                        if slot.get().0 != sig {
                            *slot.get_mut() = (sig, searched_text(entry).to_lowercase());
                        }
                        slot.into_mut()
                    }
                    std::collections::hash_map::Entry::Vacant(slot) => {
                        slot.insert((sig, searched_text(entry).to_lowercase()))
                    }
                };
                lowered.1.contains(query)
            })
        };
        match t.row(index) {
            Some(Row::Message(key)) if has_text(key) => found.push((index, key.clone())),
            Some(Row::Tools(keys)) => found.extend(
                keys.iter()
                    .filter(|key| has_text(key))
                    .map(|key| (index, key.clone())),
            ),
            _ => {}
        }
    }
    if cache.len() > t.len().saturating_mul(2).saturating_add(64) {
        cache.retain(|k, _| t.entry(k).is_some());
    }
    found
}

fn code_blocks(text: &str) -> Vec<(String, String)> {
    use markdown::mdast::Node;
    let mut result = Vec::new();
    if let Ok(node) = markdown::to_mdast(text, &markdown::ParseOptions::default()) {
        let mut nodes = vec![&node];
        while let Some(n) = nodes.pop() {
            if let Node::Code(c) = n {
                let i = result.len() + 1;
                let label = c.lang.as_deref().filter(|s| !s.is_empty()).map_or_else(
                    || format!("Copy code block {i}"),
                    |lang| format!("Copy {lang} block {i}"),
                );
                result.push((label, c.value.clone()));
            } else if let Some(children) = n.children() {
                nodes.extend(children.iter().rev());
            }
        }
    }
    result
}

/// The copy control of one message, which confirms a copy made from its menu too.
pub(super) fn message_copy_key(owner: &str, key: &ItemKey) -> String {
    format!("copy-message:{owner}:{}:{}", key.turn, key.item)
}

pub(super) fn copy_message(store: &Store, owner: &str, key: &ItemKey, cx: &mut App) {
    if let Some(entry) = store.transcript(owner).and_then(|t| t.entry(key)) {
        cx.write_to_clipboard(ClipboardItem::new_string(entry_text(entry).into_owned()));
        crate::kit::mark_copied(message_copy_key(owner, key), cx);
    }
}

fn copy_item(label: impl Into<SharedString>, value: String, confirm: String) -> PopupMenuItem {
    crate::kit::menu_item(label).on_click(move |_, _, cx| {
        cx.write_to_clipboard(ClipboardItem::new_string(value.clone()));
        crate::kit::mark_copied(confirm.clone(), cx);
    })
}

pub(super) fn copy_menu(
    mut menu: PopupMenu,
    t: &Transcript,
    owner: &str,
    key: &ItemKey,
) -> PopupMenu {
    let Some(entry) = t.entry(key) else {
        return menu;
    };
    let text = entry_text(entry).into_owned();
    let blocks = code_blocks(&text);
    let confirm = message_copy_key(owner, key);
    menu = menu.item(copy_item("Copy message", text, confirm.clone()));
    for (label, value) in blocks {
        menu = menu.item(copy_item(label, value, confirm.clone()));
    }
    menu
}

/// What can be copied from one tool call. `confirm` is the key of its visible Copy control.
pub(super) fn tool_menu(mut menu: PopupMenu, entry: &Entry, confirm: &str) -> PopupMenu {
    let (command, output) = cards::command_and_output(entry);
    for (label, value) in [("Copy command", command), ("Copy output", output)] {
        if let Some(value) = value {
            menu = menu.item(copy_item(label, value, confirm.to_owned()));
        }
    }
    menu.item(copy_item(
        "Copy all",
        cards::full_text(entry),
        confirm.to_owned(),
    ))
}

/// Unfold a row whatever the state of "expand all".
fn unfold(all_expanded: bool, toggled: &mut HashSet<ItemKey>, key: &ItemKey) {
    if all_expanded {
        toggled.remove(key);
    } else {
        toggled.insert(key.clone());
    }
}

impl Workbench {
    pub(in crate::views) fn find_in_transcript(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.find_in_transcript_with_query("", window, cx);
    }

    pub(in crate::views) fn find_in_transcript_with_query(
        &mut self,
        initial: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(owner) = self
            .store
            .as_ref()
            .and_then(|s| s.selected())
            .map(str::to_owned)
        else {
            return;
        };
        let Some(view) = self.transcript_views.get_mut(&owner) else {
            return;
        };
        if let Some(find) = &view.find {
            if !initial.is_empty() {
                let text = initial.to_owned();
                find.input
                    .update(cx, |input, cx| input.set_value(text, window, cx));
                self.search_transcript(0, cx);
            }
            if let Some(view) = self.transcript_views.get(&owner)
                && let Some(find) = &view.find
            {
                find.input.read(cx).focus_handle(cx).focus(window, cx);
            }
            return;
        }
        let input = field(initial, "Find in transcript", false, window, cx);
        let events = cx.subscribe(&input, move |s, _, event: &InputEvent, cx| match event {
            InputEvent::Change => s.search_transcript(0, cx),
            InputEvent::PressEnter { shift, .. } => {
                s.search_transcript(if *shift { -1 } else { 1 }, cx)
            }
            _ => {}
        });
        let focus = input.read(cx).focus_handle(cx);
        window.on_next_frame(move |w, cx| focus.focus(w, cx));
        let previous_focus = window.focused(cx);
        view.find = Some(Find {
            input,
            selected: None,
            query: String::new(),
            output: OutputScroll::default(),
            reveal: Rc::default(),
            result: String::new(),
            paging: false,
            paged_from: None,
            previous_focus,
            lowered: HashMap::new(),
            _events: events,
        });
        if !initial.is_empty() {
            self.search_transcript(0, cx);
        }
        cx.notify();
    }

    /// Close the open Find bar and return focus where it came from. Returns
    /// whether a bar was open, so Esc can fall through to other handlers.
    pub(in crate::views) fn close_find(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        // Only the selected thread's Find bar. Other threads keep theirs, so
        // switching back finds the bar where it was left.
        let Some(owner) = self
            .store
            .as_ref()
            .and_then(|store| store.selected())
            .map(str::to_owned)
        else {
            return false;
        };
        let Some(find) = self
            .transcript_views
            .get_mut(&owner)
            .and_then(|view| view.find.take())
        else {
            return false;
        };
        if let Some(focus) = find.previous_focus {
            focus.focus(window, cx);
        }
        cx.notify();
        true
    }

    pub(super) fn search_transcript(&mut self, direction: i32, cx: &mut Context<Self>) {
        let line_height = cards::output_line_height(Palette::get(cx));
        let Some(store) = &self.store else { return };
        let Some(id) = store.selected() else { return };
        let Some(t) = store.transcript(id) else {
            return;
        };
        let Some(view) = self.transcript_views.get_mut(id) else {
            return;
        };
        let Some(find) = &mut view.find else { return };
        find.query = find.input.read(cx).value().trim().to_lowercase();
        let query = find.query.as_str();
        let hits = matches(t, query, view.hide_thinking, &mut find.lowered);
        find.paging = false;
        if hits.is_empty() {
            find.selected = None;
            find.result = if query.is_empty() {
                String::new()
            } else if t.has_older() {
                "No match in loaded history".into()
            } else {
                "No matches".into()
            };
            if direction != 0
                && !query.is_empty()
                && t.has_older()
                && !t.is_loading()
                && !t.is_paging()
            {
                find.paging = true;
                find.paged_from = t.older_cursor().map(str::to_owned);
                self.action(cx, ox_desk_core::actions::Action::LoadOlder(id.to_owned()));
            }
        } else {
            let prev = find
                .selected
                .as_ref()
                .and_then(|k| hits.iter().position(|(_, key)| key == k));
            let cursor = match (prev, direction) {
                (Some(n), 1) => (n + 1) % hits.len(),
                (Some(n), -1) => (n + hits.len() - 1) % hits.len(),
                (Some(n), _) => n,
                // Start where the reader is: at the newest match, or near the row on screen.
                (None, _) if view.list.is_following_tail() => hits.len() - 1,
                (None, _) => {
                    let top = view.list.logical_scroll_top().item_ix;
                    nearest(hits.iter().map(|(row, _)| *row), top)
                }
            };
            let (index, key) = &hits[cursor];
            find.result = format!("{} / {}", cursor + 1, hits.len());
            find.selected = Some(key.clone());
            find.reveal.set(true);
            let entry = t.entry(key);
            match (t.row(*index), entry) {
                (Some(Row::Tools(keys)), Some(entry)) => {
                    if let Some(group) = keys.front() {
                        unfold(view.all_expanded, &mut view.expanded, group);
                        let place = keys.iter().position(|item| item == key).unwrap_or(0);
                        let shown = view.tool_limits.entry(group.clone()).or_insert(cards::PAGE);
                        *shown = (*shown).max((place + 1).next_multiple_of(cards::PAGE));
                    }
                    let mut line = cards::matching_line(entry, view.show_all.contains(key), query);
                    if line.is_none() && view.show_all.insert(key.clone()) {
                        line = cards::matching_line(entry, true, query);
                    }
                    find.output = OutputScroll::to_line(line.unwrap_or(0), line_height);
                }
                (_, Some(entry)) => {
                    let text = searched_text(entry);
                    let folded = matches!(entry.item, Item::Reasoning { .. })
                        || super::handoff_fold(store, id, key, &text)
                            .is_some_and(|(_, request)| !request.to_lowercase().contains(query));
                    if folded {
                        unfold(view.all_expanded, &mut view.expanded, key);
                    }
                }
                _ => {}
            }
            view.list.remeasure_items(*index..*index + 1);
            // A list that follows its end would go straight back there. It follows again once
            // the reader is at the end.
            view.list.pause_following_tail();
            if matches!(t.row(*index), Some(Row::Tools(_))) {
                // From its top, so that a tall last row does not put the list at its end, where
                // it would follow again and leave the tool call above the view.
                view.list.scroll_to(ListOffset {
                    item_ix: *index,
                    offset_in_item: px(0.),
                });
            } else {
                view.list.scroll_to_reveal_item(*index);
            }
        }
        cx.notify();
    }

    pub(in crate::views) fn transcript_folding(
        &mut self,
        expand: Option<bool>,
        cx: &mut Context<Self>,
    ) {
        let Some(id) = self.store.as_ref().and_then(|s| s.selected()) else {
            return;
        };
        if let Some(v) = self.transcript_views.get_mut(id) {
            if let Some(expand) = expand {
                v.all_expanded = expand;
                v.expanded.clear();
            } else {
                v.hide_thinking = !v.hide_thinking;
            }
            v.list.remeasure_items(0..v.list.item_count());
            self.search_transcript(0, cx);
            cx.notify();
        }
    }
}

/// The match closest to `row`, the later one when two are equally far.
fn nearest(matches: impl Iterator<Item = usize>, row: usize) -> usize {
    matches
        .enumerate()
        .min_by_key(|(place, found)| (found.abs_diff(row), std::cmp::Reverse(*place)))
        .map_or(0, |(place, _)| place)
}

pub(super) fn find_bar(
    view: &TranscriptView,
    owner: &str,
    p: Palette,
    cx: &mut Context<Workbench>,
) -> Option<Div> {
    let find = view.find.as_ref()?;
    Some(
        row()
            .gap_1()
            .items_center()
            .child(crate::kit::micro_label(p, "FIND"))
            .child(div().flex_1().child(Input::new(&find.input)))
            .child(crate::kit::small(p, find.result.clone()))
            .child(crate::kit::icon_button(
                p,
                "find-prev",
                "‹",
                "Previous match",
                cx.listener(|s, _, _, cx| s.search_transcript(-1, cx)),
            ))
            .child(crate::kit::icon_button(
                p,
                "find-next",
                "›",
                "Next match",
                cx.listener(|s, _, _, cx| s.search_transcript(1, cx)),
            ))
            .when_some(find.selected.clone(), |r, k| {
                use crate::kit::DropdownMenu;
                let view = cx.weak_entity();
                let id = owner.to_owned();
                r.child(
                    button(p, "find-copy", "Copy", false, true, |_, _, _| {}).dropdown_menu(
                        move |menu, _, cx| {
                            let Some(view) = view.upgrade() else {
                                return menu;
                            };
                            match view.read(cx).store.as_ref().and_then(|s| s.transcript(&id)) {
                                Some(t) => copy_menu(menu, t, &id, &k),
                                None => menu,
                            }
                        },
                    ),
                )
            })
            .child(crate::kit::icon_button(
                p,
                "find-close",
                "×",
                "Close find",
                // Close through the shared path so focus returns where it came
                // from, exactly like Esc.
                cx.listener(|s, _, window, cx| {
                    s.close_find(window, cx);
                }),
            ))
            .child(crate::kit::small(p, "Esc")),
    )
}

#[cfg(test)]
mod tests {
    use super::{
        code_blocks, downward_offset, message_text, nearest, occurrences, sideways_offset,
    };
    use gpui::px;
    use ox_desk_core::transcript::item::Content;

    #[test]
    fn a_match_past_the_edge_of_the_output_is_scrolled_into_the_box() {
        let offset = |left, right| sideways_offset(px(left), px(right), px(300.));
        assert_eq!(offset(10., 60.), px(0.));
        assert_eq!(offset(1000., 1050.), px(-900.));
        // Cut by the edge, and longer than the box: its start shows.
        assert_eq!(offset(270., 320.), px(-170.));
        assert_eq!(offset(1000., 2000.), px(-900.));
        assert_eq!(offset(0., 2000.), px(0.));
    }

    #[test]
    fn a_match_below_wrapped_lines_is_scrolled_into_the_box() {
        let offset = |now, top| downward_offset(px(now), px(top), px(20.));
        // Two lines and the padding of the box are above it.
        assert_eq!(offset(-60., 48.), px(-60.));
        // The lines above it wrapped, so it is further down than their count says.
        assert_eq!(offset(-60., 400.), px(-420.));
        assert_eq!(offset(0., 100.), px(-60.));
        assert_eq!(offset(-60., -40.), px(0.));
    }

    #[test]
    fn matches_ignore_case_and_name_the_original_bytes() {
        let found = |text: &'static str, query| {
            occurrences(text, query)
                .into_iter()
                .map(|range| &text[range])
                .collect::<Vec<_>>()
        };
        assert_eq!(found("Error: error", "error"), ["Error", "error"]);
        // The lower case of İ is one byte longer than İ itself.
        assert_eq!(found("İİ Build İ build", "build"), ["Build", "build"]);
        assert_eq!(found("STRASSE Ünder", "ünder"), ["Ünder"]);
        assert!(found("anything", "").is_empty());
    }

    #[test]
    fn find_matches_a_relay_sender_while_copy_keeps_only_the_body() {
        use ox_desk_core::session_message::{GUIDANCE, PREFIX};
        let text = format!(
            "{PREFIX}from CLI #1\n{GUIDANCE}\n\n{}",
            r#"{"from":"Auditor","to":"Lead","text":"Done"}"#
        );
        let searched = super::relay_text(text.clone(), None, true);
        assert_eq!(searched, "Auditor\nDone");
        assert_eq!(occurrences(&searched, "auditor").len(), 1);
        assert_eq!(super::relay_text(text, None, false), "Done");
    }

    #[test]
    fn a_picture_is_found_by_its_label_and_leaves_no_words_in_a_copy() {
        let part = |text: Option<&str>| Content {
            text: text.map(str::to_owned),
            path: None,
        };
        let mixed = [part(Some("Compare these")), part(None)];
        assert_eq!(message_text(&mixed, None), "Compare these");
        assert_eq!(
            message_text(&mixed, Some("Attached image")),
            "Compare these\nAttached image"
        );
        assert_eq!(message_text(&[part(None)], None), "");
    }

    #[test]
    fn find_starts_at_the_match_nearest_to_the_reader() {
        assert_eq!(nearest([2, 9, 40].into_iter(), 11), 1);
        assert_eq!(nearest([2, 9, 40].into_iter(), 90), 2);
        assert_eq!(nearest([5, 5, 5].into_iter(), 5), 2);
    }

    #[test]
    fn unclosed_fences_copy_the_visible_code_and_unmatched_inline_ticks_stay_in_prose() {
        let text = "An unmatched `inline marker.\n\n```bash\nprintf 'partial'\n";
        assert_eq!(
            code_blocks(text),
            [("Copy bash block 1".into(), "printf 'partial'".into())]
        );
        assert!(code_blocks("Unfinished `inline").is_empty());
        assert_eq!(
            code_blocks("~~~python\nprint(1)\n```"),
            [("Copy python block 1".into(), "print(1)\n```".into())]
        );
    }
    #[test]
    fn copy_uses_markdown_blocks_in_document_order() {
        let blocks = code_blocks(
            "Inline `untouched`.\n\n> ~~~rust\n>     let x = 1;\n> ~~~\n\n    echo second",
        );
        assert_eq!(
            blocks,
            [
                ("Copy rust block 1".into(), "    let x = 1;".into()),
                ("Copy code block 2".into(), "echo second".into())
            ]
        );
    }
}
