use crate::appearance::Step;
pub(super) mod cards;
mod sent;
mod tools;
use super::workbench::Workbench;
use crate::{
    appearance::Palette,
    col,
    kit::{
        SPACE_L, SPACE_M, SPACE_S, button, row,
        selectable::{self, Surface},
    },
    small,
};
use gpui::{prelude::FluentBuilder, *};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::text::{RangeHighlight, RenderedText, TextView, TextViewState};
use gpui_component::{
    ActiveTheme, IconName,
    menu::{ContextMenuExt, PopupMenu},
};
use ox_desk_core::actions::Action as DeskAction;
use ox_desk_core::host_protocol::{Scope, SessionResult};
use ox_desk_core::store::Connection;
use ox_desk_core::transcript::older::{self, OlderPages, OlderStatus};
use ox_desk_core::{
    transcript::item::{Item, reasoning_parts},
    transcript::{ItemKey, Row},
};
use std::collections::HashSet;

const OVERDRAW: f32 = 240.;
/// The jump control shows once the view is this many viewport heights above the bottom.
const FAR: f32 = 1.5;

fn tool_copy_key(owner: &str, key: &ItemKey, offset: usize) -> SharedString {
    format!("copy-tool:{owner}:{}:{}:{offset}", key.turn, key.item).into()
}

fn tool_context_menu(
    view: WeakEntity<Workbench>,
    owner: &str,
    key: &ItemKey,
    confirm: SharedString,
) -> impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + use<> {
    let (owner, key) = (owner.to_owned(), key.clone());
    move |menu, _, cx| {
        let Some(view) = view.upgrade() else {
            return menu;
        };
        match view
            .read(cx)
            .store
            .as_ref()
            .and_then(|store| store.transcript(&owner)?.entry(&key))
        {
            Some(entry) => tools::tool_menu(menu, entry, &confirm),
            None => menu,
        }
    }
}

/// Bring the tool call that Find stopped at into view, inside a row that may be taller than
/// the window. The list only learns where it is once the row has been laid out.
fn reveal_once(pending: std::rc::Rc<std::cell::Cell<bool>>) -> impl IntoElement {
    canvas(
        move |mut bounds, window, _| {
            if pending.take() {
                // In a window with less room than the tool call, its start shows: the match
                // is near the top of the box.
                let room = window.content_mask().bounds.size.height;
                bounds.size.height = bounds.size.height.min(room);
                window.request_autoscroll(bounds);
            }
        },
        |_, _, _, _| {},
    )
    .absolute()
    .inset_0()
}

/// How far the view sits above the bottom, in pixels (0 when pinned to it).
fn above_bottom(list: &ListState) -> Pixels {
    (list.max_offset_for_scrollbar().y + list.scroll_px_offset_for_scrollbar().y).max(px(0.))
}
fn is_far(list: &ListState) -> bool {
    let viewport = list.viewport_bounds().size.height;
    viewport > px(0.) && above_bottom(list) > viewport * FAR
}

/// Shows a message's actions while the pointer is over the message.
const MESSAGE_GROUP: &str = "message";

/// Who wrote a message, with its actions at the far end.
fn byline(author: Div, actions: impl IntoElement) -> Div {
    row()
        .min_w_0()
        .flex_wrap()
        .justify_between()
        .child(author)
        .child(actions)
}

pub(super) fn relay_card(
    p: Palette,
    message: &ox_desk_core::session_message::Relay,
    actions: impl IntoElement,
) -> Div {
    use crate::appearance::mix;
    use ox_desk_core::{cartridge::RELAY_PIXELS, session_message::Signal};
    let ink = match message.signal {
        Signal::Message => p.muted,
        Signal::Success => p.success,
        Signal::Attention => p.warning,
        Signal::Failure => p.error,
    };
    let header = row()
        .min_w_0()
        .max_w_full()
        .flex_wrap()
        .gap(px(SPACE_M))
        .child(
            row()
                .gap(px(SPACE_S))
                .child(crate::activity::pixel_icon(RELAY_PIXELS, ink))
                .child(
                    crate::kit::micro_label(p, "A2A")
                        .font_family(crate::appearance::LABEL_FONT)
                        .font_weight(FontWeight::BOLD)
                        .text_color(rgb(ink)),
                ),
        )
        .child(
            small(p, message.sender.clone())
                .min_w_0()
                .max_w_full()
                .text_color(rgb(p.fg))
                .font_weight(FontWeight::SEMIBOLD),
        )
        .child(
            crate::kit::status_badge(p, ink, message.status)
                .border_color(rgb(mix(p.panel, ink, 36)))
                .bg(rgb(mix(p.panel, ink, 10))),
        );
    col()
        .w_full()
        .min_w_0()
        .gap(px(SPACE_S))
        .px(px(SPACE_L))
        .py(px(SPACE_M))
        .rounded(px(8.))
        .border_1()
        .border_l(px(3.))
        .border_color(rgb(mix(p.line, ink, 32)))
        .bg(rgb(mix(p.panel, ink, 4)))
        .child(byline(header, actions))
}

fn message_actions(
    store: &ox_desk_core::store::Store,
    p: Palette,
    owner: &str,
    index: usize,
    key: &ItemKey,
    cx: &Context<Workbench>,
) -> impl IntoElement + use<> {
    use ox_desk_core::cartridge::{QUOTE_PIXELS, SIDE_CHAT_PIXELS};
    let copy_key = tools::message_copy_key(owner, key);
    let copied = crate::kit::copied_recently(&copy_key);
    let feedback = format!("quote:{copy_key}");
    let quoted = crate::kit::action_recently(&feedback);
    let ink = if quoted { p.success } else { p.muted };
    let (owner, key) = (owner.to_owned(), key.clone());
    let target = owner.clone();
    let quote_key = key.clone();
    let side_key = key.clone();
    let side_owner = owner.clone();
    // Its place is kept, so pointing at a message moves nothing.
    row()
        .min_w_0()
        .flex_wrap()
        .when(!copied && !quoted, |control| {
            control
                .opacity(0.)
                .group_hover(MESSAGE_GROUP, |s| s.opacity(1.))
                .in_focus(|s| s.opacity(1.))
        })
        .child(
            crate::kit::toolbar_content(
                p,
                ("quote", index),
                "Quote in composer",
                true,
                cx.listener(move |s, _, _, cx| {
                    if let Some(store) = &mut s.store
                        && let Some(entry) =
                            store.transcript(&target).and_then(|t| t.entry(&quote_key))
                    {
                        let (role, excerpt) =
                            if let Item::UserMessage { content, source } = &entry.item {
                                match ox_desk_core::session_message::relay(
                                    *source,
                                    &sent::split(content).0,
                                ) {
                                    Some(m) => (m.from_label(), m.text),
                                    None => ("User".into(), tools::entry_text(entry).into_owned()),
                                }
                            } else {
                                ("Agent".into(), tools::entry_text(entry).into_owned())
                            };
                        if excerpt.trim().is_empty() {
                            return;
                        }
                        store.contexts_mut(Some(&target)).push(
                            ox_desk_core::mentions::ComposerContext::MessageQuote { role, excerpt },
                        );
                        s.schedule_draft_save(cx);
                        s.focus_editor_for = Some(Some(target.clone()));
                        crate::kit::mark_action(feedback.clone(), cx);
                        cx.notify();
                    }
                }),
            )
            .tooltip("Quote in composer")
            .child(
                row()
                    .gap(px(5.))
                    .text_color(rgb(ink))
                    .child(crate::activity::pixel_icon(
                        QUOTE_PIXELS,
                        if quoted { ink } else { p.accent },
                    ))
                    .child(if quoted { "Quoted" } else { "Quote" }),
            ),
        )
        .when(
            store.has_capability(&owner, ox_desk_core::host_protocol::SIDE_CHAT_CAPABILITY),
            |v| {
                v.child(
                    crate::kit::toolbar_content(
                        p,
                        ("side-message", index),
                        "Ask in side chat",
                        true,
                        cx.listener(move |s, _, w, cx| {
                            if let Some(entry) = s
                                .store
                                .as_ref()
                                .and_then(|store| store.transcript(&side_owner))
                                .and_then(|t| t.entry(&side_key))
                            {
                                let excerpt = tools::entry_text(entry).into_owned();
                                s.ask_beside(
                                    ox_desk_core::side_chat::SideChatAnchor::Message {
                                        turn_id: side_key.turn.clone(),
                                        excerpt,
                                    },
                                    w,
                                    cx,
                                );
                            }
                        }),
                    )
                    .tooltip("Ask in side chat")
                    .child(
                        row()
                            .gap(px(5.))
                            .child(crate::activity::pixel_icon(SIDE_CHAT_PIXELS, p.muted))
                            .child("Side chat"),
                    ),
                )
            },
        )
        .child(
            crate::kit::icon(
                p,
                ("copy-message", index),
                if copied {
                    IconName::Check
                } else {
                    IconName::Copy
                },
                if copied { "Copied" } else { "Copy message" },
                true,
                cx.listener(move |s, _, _, cx| {
                    if let Some(store) = &s.store {
                        tools::copy_message(store, &owner, &key, cx);
                    }
                }),
            )
            .size(px(crate::kit::ICON_SIZE)),
        )
}

struct CachedMessage {
    key: ItemKey,
    revision: u64,
    variant: u8,
    state: Entity<TextViewState>,
    scrollable: bool,
    /// What Find highlighted: its query and the text it was found in.
    marks: Option<(String, RenderedText)>,
}

impl CachedMessage {
    /// Highlight what Find looks for, and bring it into view when Find stopped here.
    fn mark(&mut self, query: &str, reveal: Option<&std::cell::Cell<bool>>, cx: &mut App) {
        if query.is_empty() {
            if self.marks.take().is_some() {
                self.state.update(cx, |s, cx| s.clear_range_highlights(cx));
            }
            return;
        }
        let text = self.state.read(cx).rendered_text();
        let current = self
            .marks
            .as_ref()
            .is_some_and(|(marked, within)| marked == query && *within == text);
        let reveal = reveal.filter(|reveal| reveal.get());
        if current && reveal.is_none() {
            return;
        }
        let found = tools::occurrences(text.as_str(), query);
        let first = found.first().cloned();
        let ink = tools::find_ink(Palette::get(cx));
        self.state.update(cx, |state, cx| {
            let marks = found
                .into_iter()
                .map(|range| RangeHighlight::new(range, ink));
            // A range error only leaves the text without highlights.
            let _ = state.set_range_highlights(marks, cx);
            // A long message is parsed later; keep asking until its text is there.
            if let (Some(reveal), Some(first)) = (reveal, first) {
                reveal.set(false);
                let _ = state.reveal_range(first, cx);
            }
        });
        self.marks = Some((query.to_owned(), text));
    }
}

pub(super) struct TranscriptView {
    list: ListState,
    expanded: HashSet<ItemKey>,
    tool_limits: std::collections::HashMap<ItemKey, usize>,
    /// Tool items whose long output is shown in full instead of head and tail.
    show_all: HashSet<ItemKey>,
    all_expanded: bool,
    pub(super) hide_thinking: bool,
    find: Option<tools::Find>,
    prepended: usize,
    following: bool,
    /// Scrolled up more than `FAR` viewport heights from the bottom.
    far: bool,
    /// Items that existed the last time the view was at (or near) the bottom.
    seen: usize,
    reported_result: Option<String>,
    document_height: Pixels,
    markdown: std::collections::VecDeque<CachedMessage>,
    /// The earlier page this view asked for, and whether the reader is near
    /// the top where its progress shows.
    older: OlderPages,
    near_top: bool,
}

pub(super) struct ResultViewed {
    pub scope: Scope,
    pub thread: String,
    pub result: SessionResult,
}

impl EventEmitter<ResultViewed> for Workbench {}

impl TranscriptView {
    pub(super) fn invalidate_messages(&mut self) {
        self.markdown.clear();
    }
    #[allow(clippy::too_many_arguments)]
    fn message(
        &mut self,
        owner: &str,
        key: &ItemKey,
        revision: u64,
        variant: u8,
        text: &str,
        links: cards::LinkContext,
        cx: &mut App,
    ) -> TextView {
        // Visible rows can be measured more than once per frame. Reuse their parser,
        // selections and layout. Evicted rows reconstruct directly from the store.
        let mut cached = self
            .markdown
            .iter()
            .position(|entry| &entry.key == key)
            .and_then(|index| self.markdown.remove(index))
            .unwrap_or_else(|| CachedMessage {
                key: key.clone(),
                revision,
                variant,
                scrollable: false,
                marks: None,
                state: cx.new(|cx| TextViewState::markdown(text, cx)),
            });
        if cached.revision != revision || cached.variant != variant {
            cached.state.update(cx, |s, cx| s.set_text(text, cx));
            cached.revision = revision;
            cached.variant = variant;
        }
        // A document with thousands of paragraphs would otherwise measure every
        // paragraph on every append. The native text view owns a virtual block list.
        let scrollable = text.len() >= 16 * 1024;
        if scrollable && !cached.scrollable && self.following {
            cached
                .state
                .read(cx)
                .list_state()
                .set_follow_mode(FollowMode::Tail);
            cached.state.read(cx).list_state().scroll_to_end();
        }
        cached.scrollable = scrollable;
        let find = self.find.as_ref();
        cached.mark(
            find.map_or("", |find| find.query.as_str()),
            find.filter(|find| find.selected.as_ref() == Some(key))
                .map(|find| find.reveal.as_ref()),
            cx,
        );
        let height = self.document_height;
        let scope = SharedString::from(format!("{owner}/{}/{}", key.turn, key.item));
        let element = cards::markdown(TextView::new(&cached.state), scope, links, Palette::get(cx))
            .selectable(true)
            .when(scrollable, |view| view.scrollable(true).h(height));
        self.markdown.push_front(cached);
        self.markdown.truncate(48);
        element
    }
    pub(super) fn uniform_row_budget(&self, row: f32) -> Option<usize> {
        let viewport = f32::from(self.list.viewport_bounds().size.height);
        (row > 0.).then(|| ((viewport + OVERDRAW) / row).ceil() as usize + 1)
    }
}

/// The round "Jump to latest" control floating over the bottom-right of the transcript,
/// with a "N new" count while content arrived below the viewport.
fn jump_to_latest(
    p: Palette,
    list: ListState,
    unseen: usize,
    motion: bool,
    cx: &mut Context<Workbench>,
) -> Div {
    div().absolute().bottom_3().right_4().child(
        crate::row()
            .items_center()
            .gap_1()
            .pl_2()
            .when(unseen == 0, |d| d.pl_0())
            .rounded_full()
            .bg(rgb(p.raised))
            .border_1()
            .border_color(rgb(p.line_strong))
            .when(unseen > 0, |d| {
                d.child(
                    div()
                        .text_size(p.text(Step::Meta))
                        .text_color(rgb(p.accent))
                        .child(format!("{unseen} new")),
                )
            })
            .child(
                crate::kit::icon_button(
                    p,
                    "jump-latest",
                    "↓",
                    "Jump to latest",
                    cx.listener(move |_, _, _, cx| {
                        glide_to_end(list.clone(), motion, cx);
                    }),
                )
                .rounded(px(14.)),
            ),
    )
}

/// Scroll to the newest content and resume following it. With motion this eases over a
/// few frames; reduced motion jumps.
fn glide_to_end(list: ListState, motion: bool, cx: &mut Context<Workbench>) {
    if !motion {
        list.scroll_to_end();
        cx.notify();
        return;
    }
    cx.spawn(async move |this, cx| {
        for _ in 0..12 {
            let left = above_bottom(&list);
            if left < px(2.) {
                break;
            }
            list.scroll_by(left * 0.35 + px(1.));
            let _ = this.update(cx, |_, cx| cx.notify());
            cx.background_executor()
                .timer(std::time::Duration::from_millis(16))
                .await;
        }
        // Anchor to the end so following resumes and later content stays in view.
        list.scroll_to_end();
        let _ = this.update(cx, |_, cx| cx.notify());
    })
    .detach();
}

/// A small pill over the top of the transcript while the reader is there:
/// progress while an earlier page loads, a compact retry if it failed.
fn older_marker(
    p: Palette,
    id: &str,
    status: OlderStatus,
    cx: &mut Context<Workbench>,
) -> Option<Div> {
    let pill = crate::row()
        .items_center()
        .gap_1()
        .px_3()
        .rounded_full()
        .bg(rgb(p.raised))
        .border_1()
        .border_color(rgb(p.line_strong));
    let pill = match status {
        OlderStatus::Idle => return None,
        OlderStatus::Loading => pill.py_1().child(small(p, "Loading earlier messages…")),
        OlderStatus::Failed => {
            let id = id.to_owned();
            pill.pr_0()
                .child(small(p, "Earlier messages did not load"))
                .child(crate::kit::toolbar_button(
                    p,
                    "older-retry",
                    "Retry",
                    true,
                    cx.listener(move |s, _, _, cx| s.load_older(&id, true, cx)),
                ))
        }
    };
    Some(
        div()
            .absolute()
            .top_2()
            .left_0()
            .right_0()
            .flex()
            .justify_center()
            .child(pill),
    )
}

/// Rows that do not fill the viewport cannot be scrolled, so no scroll asks for
/// more. Check after the list's prepaint has measured the rows it drew.
fn older_fill(list: ListState, id: String, cx: &mut Context<Workbench>) -> AnyElement {
    let workbench = cx.weak_entity();
    canvas(
        move |_, _, cx| {
            if list.viewport_bounds().size.height > px(0.)
                && list.max_offset_for_scrollbar().y <= px(0.)
            {
                cx.defer(move |cx| {
                    let _ = workbench.update(cx, |s, cx| {
                        if let Some(view) = s.transcript_views.get_mut(&id) {
                            view.near_top = true;
                        }
                        s.load_older(&id, false, cx);
                    });
                });
            }
        },
        |_, _, _, _| {},
    )
    .absolute()
    .size_0()
    .into_any_element()
}

impl Workbench {
    /// Request the page before `id`'s loaded rows, once. `retry` is the
    /// user's click after a failure.
    fn load_older(&mut self, id: &str, retry: bool, cx: &mut Context<Self>) {
        let (Some(store), Some(view)) = (self.store.as_ref(), self.transcript_views.get_mut(id))
        else {
            return;
        };
        let Some(transcript) = store.transcript(id) else {
            return;
        };
        let now = std::time::Instant::now();
        let send = if retry {
            view.older.retry(transcript, now)
        } else {
            view.older.request(transcript, now)
        };
        if !send {
            return;
        }
        self.action(cx, DeskAction::LoadOlder(id.to_owned()));
        if self.launch_error.is_some()
            && let Some(view) = self.transcript_views.get_mut(id)
        {
            view.older.send_failed();
        }
    }

    pub(super) fn reveal_latest_result(&self, id: &str) {
        if let Some(view) = self.transcript_views.get(id) {
            view.list.scroll_to_end();
        }
    }

    pub(super) fn transcript_panel(&mut self, cx: &mut Context<Self>) -> Div {
        let p = Palette::get(cx);
        let Some(store) = &mut self.store else {
            return col().flex_1().min_h_0();
        };
        let Some(id) = store.selected().map(str::to_owned) else {
            return col().flex_1().min_h_0();
        };
        let changed_rows = store.take_remeasure(&id);
        let Some(transcript) = store.transcript(&id) else {
            return col().flex_1().min_h_0();
        };
        let count = transcript.len();
        self.transcript_views.entry(id.clone()).or_insert_with(|| {
            let list = ListState::new(count, ListAlignment::Bottom, px(OVERDRAW));
            list.set_follow_mode(FollowMode::Tail);
            let owner = id.clone();
            list.set_scroll_handler(cx.listener(move |s, event: &ListScrollEvent, _, cx| {
                if let Some(view) = s.transcript_views.get_mut(&owner)
                    && view.following != event.is_following_tail
                {
                    view.following = event.is_following_tail;
                    cx.notify();
                }
                // Within a screen's rows of the top: measure pixels and load
                // the earlier page once the list is free.
                let rows_visible = event.visible_range.len();
                let close = event.visible_range.start <= rows_visible.max(1);
                if !close
                    && let Some(view) = s.transcript_views.get_mut(&owner)
                    && view.near_top
                {
                    view.near_top = false;
                    cx.notify();
                }
                // The list is still borrowed here: measure the distance once it is free.
                let workbench = cx.weak_entity();
                let watched = owner.clone();
                cx.defer(move |cx| {
                    let _ = workbench.update(cx, |s, cx| {
                        let Some(view) = s.transcript_views.get_mut(&watched) else {
                            return;
                        };
                        let far = is_far(&view.list);
                        if far != view.far {
                            view.far = far;
                            cx.notify();
                        }
                        if !close {
                            return;
                        }
                        let near = older::near_top(
                            view.list.logical_scroll_top().item_ix,
                            rows_visible,
                            f32::from(-view.list.scroll_px_offset_for_scrollbar().y),
                            f32::from(view.list.viewport_bounds().size.height),
                        );
                        if near != view.near_top {
                            view.near_top = near;
                            cx.notify();
                        }
                        if near {
                            s.load_older(&watched, false, cx);
                        }
                    });
                });
            }));
            TranscriptView {
                list,
                expanded: HashSet::new(),
                tool_limits: Default::default(),
                show_all: HashSet::new(),
                all_expanded: false,
                hide_thinking: false,
                find: None,
                prepended: transcript.prepended(),
                following: true,
                far: false,
                seen: count,
                reported_result: None,
                document_height: px(360.),
                markdown: Default::default(),
                older: OlderPages::default(),
                near_top: false,
            }
        });
        let archived = store.archived_threads();
        super::workbench::touch_lru(&mut self.transcript_view_order, id.clone());
        for evicted in super::workbench::transcript_evictions(
            &mut self.transcript_view_order,
            &id,
            archived,
            super::workbench::MAX_CACHED_TRANSCRIPT_VIEWS,
        ) {
            if let Some(mut old) = self.transcript_views.remove(&evicted) {
                old.invalidate_messages();
            }
        }
        let view = self.transcript_views.get_mut(&id).unwrap();
        // Splicing before the scroll anchor moves the anchor with its row, so
        // a prepended page leaves the reader's place where it was.
        let inserted = transcript.prepended().saturating_sub(view.prepended);
        if inserted > 0 {
            view.list.splice(0..0, inserted);
        }
        view.older.observe(transcript);
        let older_status = view.older.status(transcript);
        let older_marker = view
            .near_top
            .then(|| older_marker(p, &id, older_status, cx))
            .flatten();
        let older_fill = (transcript.has_older()
            && !transcript.is_loading()
            && older_status == OlderStatus::Idle
            && view.list.max_offset_for_scrollbar().y <= px(0.))
        .then(|| older_fill(view.list.clone(), id.clone(), cx));
        view.prepended = transcript.prepended();
        let previous = view.list.item_count();
        if count > previous {
            view.list.splice(previous..previous, count - previous);
        } else if count < previous {
            view.list.splice(count..previous, 0);
        }
        // One call per run of neighbouring rows: an opened history marks every
        // row, and the list rebuilds its tree once per call.
        for range in ox_desk_core::transcript::coalesce_ranges(changed_rows, count) {
            view.list.remeasure_items(range);
        }
        let height = view.list.viewport_bounds().size.height;
        if height > px(0.) {
            view.document_height = (height * 0.8).max(px(140.));
        }
        if let Some(find) = &mut view.find
            && find.paging
            && !transcript.is_loading()
            && !transcript.is_paging()
        {
            find.paging = false;
            // A page arrived when the history now begins elsewhere, even if it only
            // joined the first tool group and added no row: search it and go on.
            let paged = inserted > 0 || transcript.older_cursor() != find.paged_from.as_deref();
            let owner = id.clone();
            let workbench = cx.weak_entity();
            cx.defer(move |cx| {
                let _ = workbench.update(cx, |s, cx| {
                    if s.store.as_ref().and_then(|store| store.selected()) == Some(&owner) {
                        s.search_transcript(if paged { 1 } else { 0 }, cx);
                    }
                });
            });
        }
        // Pinned to the bottom (or close): new content is already in view.
        view.far = is_far(&view.list);
        if !view.far {
            view.seen = count;
        }
        let (far, unseen) = (view.far, count.saturating_sub(view.seen));
        let motion = p.motion;
        let list_state = view.list.clone();
        let jump_state = view.list.clone();
        let viewed = store
            .last_result(&id)
            .filter(|result| {
                self.front
                    && store.state() == &Connection::Ready
                    && transcript.is_ready()
                    && transcript.active_turn().is_none()
                    && view.reported_result.as_deref() != Some(&result.turn)
                    && (transcript.last_finished() == Some(&result.turn)
                        || count == 0
                        || transcript.row(count - 1).is_some_and(|row| match row {
                            Row::Message(key) => key.turn == result.turn,
                            Row::Tools(keys) => {
                                keys.back().is_some_and(|key| key.turn == result.turn)
                            }
                        }))
            })
            .map(|result| {
                (
                    ResultViewed {
                        scope: Scope {
                            project: self.project.clone(),
                            route: self.route.clone(),
                        },
                        thread: id.clone(),
                        result: result.clone(),
                    },
                    list_state.clone(),
                    cx.weak_entity(),
                )
            });
        let find_bar = tools::find_bar(view, &id, p, cx);
        let banner = handoff_banner(store, &id, &self.dismissed_handoff_attempts, p, cx);
        let review_notice = transcript.guardian_history_notice();
        col()
            .flex_1()
            .min_h_0()
            .children(banner)
            .children(find_bar)
            .when(
                transcript.is_loading()
                    && review_notice.is_none()
                    && older_status != OlderStatus::Loading,
                |d| {
                    d.child(
                        crate::row()
                            .gap_2()
                            .when_some(self.runner.clone(), |r, ox| r.child(ox))
                            .child(small(p, "Loading history…")),
                    )
                },
            )
            .when_some(review_notice, |d, notice| {
                d.child(col().p_3().child(small(p, notice)))
            })
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .child(
                        list(
                            list_state,
                            cx.processor(move |s, index, _, cx| {
                                crate::app::guard(cx, |cx| s.transcript_row(&id, index, cx))
                            }),
                        )
                        .size_full(),
                    )
                    // Both float over the rows, so showing them never moves them.
                    .children(older_fill)
                    .children(older_marker)
                    .when(far, |d| {
                        d.child(jump_to_latest(p, jump_state, unseen, motion, cx))
                    })
                    .when_some(viewed, |d, (viewed, list, owner)| {
                        d.child(
                            canvas(
                                |_, _, _| (),
                                move |bounds, _, window, cx| {
                                    let visible = bounds.size.height > px(0.)
                                        && (count == 0
                                            || list.is_following_tail()
                                            || list.bounds_for_item(count - 1).is_some_and(
                                                |item| {
                                                    item.top() < bounds.bottom()
                                                        && item.bottom() > bounds.top()
                                                },
                                            ));
                                    if window.is_window_active() && window.is_visible() && visible {
                                        cx.defer(move |cx| {
                                            let _ = owner.update(cx, |s, cx| {
                                                if let Some(view) =
                                                    s.transcript_views.get_mut(&viewed.thread)
                                                    && view.reported_result.as_deref()
                                                        != Some(&viewed.result.turn)
                                                {
                                                    view.reported_result =
                                                        Some(viewed.result.turn.clone());
                                                    cx.emit(viewed);
                                                }
                                            });
                                        });
                                    }
                                },
                            )
                            .absolute()
                            .size_full(),
                        )
                    }),
            )
    }

    fn transcript_row(&mut self, id: &str, index: usize, cx: &mut Context<Self>) -> AnyElement {
        let summary = self
            .store
            .as_ref()
            .and_then(|store| store.transcript(id))
            .and_then(|transcript| transcript.turn_change_summary(index))
            .map(|(turn, summary)| (turn.to_owned(), summary));
        let body = self.transcript_row_body(id, index, cx);
        let Some((turn, summary)) = summary else {
            return body;
        };
        let owner = id.to_owned();
        let p = Palette::get(cx);
        let chip = button(
            p,
            ("turn-change-summary", index),
            summary.files_label(),
            false,
            true,
            cx.listener(move |s, _, window, cx| s.open_turn_review(&owner, &turn, window, cx)),
        )
        .accessibility_label(summary.accessibility_label())
        .when(summary.added != 0 || summary.removed != 0, |button| {
            button
                .child(
                    div()
                        .text_color(rgb(p.success))
                        .child(format!("+{}", summary.added)),
                )
                .child(
                    div()
                        .text_color(rgb(p.error))
                        .child(format!("−{}", summary.removed)),
                )
        });
        col()
            .w_full()
            .child(body)
            .child(row().gap_2().child(chip).when(summary.partial, |line| {
                line.child(small(
                    p,
                    if summary.added == 0 && summary.removed == 0 {
                        "Line counts unavailable"
                    } else {
                        "Partial line counts"
                    },
                ))
            }))
            .into_any_element()
    }

    fn transcript_row_body(
        &mut self,
        id: &str,
        index: usize,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if let Some(stats) = &mut self.stats {
            stats.rows += 1;
        }
        let p = Palette::get(cx);
        let Some(store) = &self.store else {
            return div().into_any_element();
        };
        let Some(t) = store.transcript(id) else {
            return div().into_any_element();
        };
        let Some(row) = t.row(index) else {
            return div().into_any_element();
        };
        let view = self.transcript_views.get_mut(id).unwrap();
        let owner = id.to_owned();
        let mut frame = col().w_full().min_w_0().py_1().gap_1();
        use crate::platform::restore_probe::{self, Milestone};
        if self.front && restore_probe::wants(id, Milestone::TranscriptVisible) {
            frame = frame.relative().child(
                canvas(|_, _, _| (), restore_probe::transcript_painted)
                    .absolute()
                    .size_full(),
            );
        }
        if let Some(stats) = &mut self.stats {
            if stats
                .tail_owner
                .as_ref()
                .is_none_or(|(thread, size)| thread != id || *size != t.len())
            {
                stats.tail_owner = Some((id.into(), t.len()));
                stats.painted = Default::default();
                stats.tail_height = Default::default();
                stats.measured_items.clear();
            }
            stats.measured_items.insert(index);
        }
        if let Some(stats) = &self.stats
            && index + 1 == t.len()
        {
            let painted = stats.painted.clone();
            let height = stats.tail_height.clone();
            frame = frame.relative().child(
                canvas(
                    |_, _, _| (),
                    move |bounds, _, _, _| {
                        height.set(f32::from(bounds.size.height));
                        if painted.get() == 0 {
                            painted.set(ox_desk_core::perf::monotonic_ns());
                        }
                    },
                )
                .absolute()
                .size_full(),
            );
        }
        match row {
            Row::Message(key) => {
                let entry = t.entry(key).expect("transcript row has an entry");
                let matched = view.find.as_ref().and_then(|f| f.selected.as_ref()) == Some(key);
                if matched {
                    frame = frame
                        .rounded_sm()
                        .bg(rgb(crate::appearance::mix(p.panel, p.accent, 14)))
                        .border_1()
                        .border_color(rgb(p.accent))
                        .child(
                            small(p, "MATCH")
                                .font_family(crate::appearance::LABEL_FONT)
                                .text_color(rgb(p.accent)),
                        );
                }
                let link_cwd = store
                    .catalog_row(id)
                    .map(|r| r.cwd.clone())
                    .unwrap_or_else(|| self.project.clone());
                let links = cards::LinkContext {
                    workbench: cx.weak_entity(),
                    cwd: link_cwd,
                };
                let element = match &entry.item {
                    Item::Reasoning { .. } if view.hide_thinking => div(),
                    Item::Reasoning { summary } => {
                        let expanded = view.all_expanded ^ view.expanded.contains(key);
                        let body = reasoning_parts(summary).collect::<Vec<_>>().join("\n\n");
                        let first = body.lines().next().unwrap_or_default();
                        let long = first != body || body.len() > 240;
                        let rendered = (expanded || !long).then(|| {
                            view.message(id, key, entry.revision, 0, &body, links.clone(), cx)
                        });
                        let binding = key.clone();
                        frame
                            .child(small(p, "Reasoning summary"))
                            .when(long && !expanded, |frame| {
                                frame.child(div().min_w_0().truncate().child(first.to_owned()))
                            })
                            .children(rendered)
                            .when(long, |frame| {
                                frame.child(
                                    Button::new(("reasoning", index))
                                        .ghost()
                                        .compact()
                                        .label(if expanded {
                                            "Show less"
                                        } else {
                                            "Read summary"
                                        })
                                        .on_click(cx.listener(move |s, _, _, cx| {
                                            s.toggle_row(&owner, index, &binding, cx)
                                        })),
                                )
                            })
                    }
                    Item::UserMessage { content, source } => {
                        let (mut text, attached) = sent::split(content);
                        let received = ox_desk_core::session_message::relay(*source, &text);
                        // A Claude handoff target's first turn carries the earlier
                        // conversation. Fold it under the handoff marker.
                        let mut carried = None;
                        let mut variant = 0u8;
                        let folded = received
                            .is_none()
                            .then(|| handoff_fold(store, id, key, &text))
                            .flatten();
                        if let Some((block, request)) = folded {
                            let expanded = view.all_expanded ^ view.expanded.contains(key);
                            variant = if expanded { 2 } else { 1 };
                            let shown = if expanded {
                                format!("{block}{request}")
                            } else {
                                request.to_owned()
                            };
                            let toggle_key = key.clone();
                            let toggle_owner = owner.clone();
                            carried = Some(
                                div()
                                    .id(SharedString::from(format!("handoff-context-{index}")))
                                    .cursor_pointer()
                                    .text_size(p.text(Step::Meta))
                                    .text_color(rgb(p.muted))
                                    .child(if expanded {
                                        "Hide carried handoff context"
                                    } else {
                                        "Carried handoff context is folded · show"
                                    })
                                    .on_click(cx.listener(move |s, _, _, cx| {
                                        s.toggle_row(&toggle_owner, index, &toggle_key, cx)
                                    })),
                            );
                            text = shown;
                        }
                        if let Some(message) = received {
                            let query = view.find.as_ref().map_or("", |find| find.query.as_str());
                            let marks = tools::occurrences(&message.text, query)
                                .into_iter()
                                .map(|range| (range, tools::find_mark(p)))
                                .collect::<Vec<_>>();
                            let local = self.link.remote().is_none().then_some(&*links.cwd);
                            frame.py_2().child(
                                relay_card(
                                    p,
                                    &message,
                                    message_actions(store, p, id, index, key, cx),
                                )
                                .child(selectable::text(
                                    ("received-message", index),
                                    message.text,
                                    Surface::Transcript.order(index, 0),
                                    marks,
                                ))
                                .children(sent::attachments(p, index, &attached, local, cx)),
                            )
                        } else {
                            let rendered = (!text.is_empty()).then(|| {
                                view.message(
                                    id,
                                    key,
                                    entry.revision,
                                    variant,
                                    &text,
                                    links.clone(),
                                    cx,
                                )
                            });
                            let you = small(p, "You")
                                .text_size(p.text(Step::Ui))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(p.fg));
                            let local = self.link.remote().is_none().then_some(&*links.cwd);
                            frame
                                .pt(px(SPACE_L))
                                .pb(px(SPACE_M))
                                .gap(px(SPACE_S))
                                .child(byline(you, message_actions(store, p, id, index, key, cx)))
                                .children(carried)
                                .children(rendered)
                                .children(sent::attachments(p, index, &attached, local, cx))
                        }
                    }
                    Item::AgentMessage { text, is_update } => {
                        let author = if *is_update {
                            small(p, "Progress")
                        } else {
                            let route = store.thread_route(Some(id));
                            let sprite = crate::activity::cartridge_for_route(&route);
                            crate::kit::row()
                                .gap(px(SPACE_S))
                                .child(crate::activity::cartridge(p, sprite, true))
                                .child(
                                    small(p, route.runtime.name())
                                        .text_size(p.text(Step::Ui))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(rgb(p.accent)),
                                )
                        };
                        frame
                            .pt(px(if *is_update { SPACE_S } else { SPACE_M }))
                            .pb(px(if *is_update { SPACE_S } else { SPACE_L }))
                            .gap(px(SPACE_S))
                            .child(byline(
                                author,
                                message_actions(store, p, id, index, key, cx),
                            ))
                            .child(view.message(
                                id,
                                key,
                                entry.revision,
                                0,
                                text,
                                links.clone(),
                                cx,
                            ))
                    }
                    Item::Plan { text } => frame
                        .child(byline(
                            small(p, "Plan"),
                            message_actions(store, p, id, index, key, cx),
                        ))
                        .child(view.message(id, key, entry.revision, 0, text, links, cx)),
                    _ => frame,
                };
                let target = key.clone();
                let owner = id.to_owned();
                let view = cx.weak_entity();
                element
                    .group(MESSAGE_GROUP)
                    .context_menu(move |menu, _, cx| {
                        let Some(view) = view.upgrade() else {
                            return menu;
                        };
                        match view
                            .read(cx)
                            .store
                            .as_ref()
                            .and_then(|s| s.transcript(&owner))
                        {
                            Some(t) => tools::copy_menu(menu, t, &owner, &target),
                            None => menu,
                        }
                    })
                    .into_any_element()
            }
            Row::Tools(keys) => {
                let view = &self.transcript_views[id];
                let mono = cx.theme().mono_font_family.clone();
                let key = keys.front().unwrap().clone();
                let find = view.find.as_ref();
                let selected = find.and_then(|find| find.selected.as_ref());
                let matched = selected.is_some_and(|selected| keys.contains(selected));
                let expanded = view.all_expanded ^ view.expanded.contains(&key);
                let binding = key.clone();
                let group_size = keys.len();
                let visible = view.tool_limits.get(&key).copied().unwrap_or(cards::PAGE);
                let shown_flags: Vec<bool> = if expanded {
                    keys.iter()
                        .take(visible)
                        .map(|item_key| view.show_all.contains(item_key))
                        .collect()
                } else {
                    Vec::new()
                };
                let mut group = col()
                    .id(("tool-card", index))
                    .min_w_0()
                    .w_full()
                    .when(expanded || matched, |group| {
                        group.rounded_md().border_1().border_color(rgb(p.line))
                    });
                let match_tint = crate::appearance::mix(p.panel, p.accent, 14);
                if matched {
                    group = group
                        .when(!expanded, |group| group.bg(rgb(match_tint)))
                        .border_color(rgb(p.accent))
                        .child(
                            small(p, "MATCH")
                                .font_family(crate::appearance::LABEL_FONT)
                                .text_color(rgb(p.accent)),
                        );
                }
                group = group.child(cards::header(
                    index,
                    t.entry(keys.back().expect("tool group has entries"))
                        .unwrap(),
                    (group_size > 1).then(|| {
                        cards::file_activity(
                            group_size,
                            keys.iter()
                                .filter_map(|key| t.entry(key).map(|entry| &entry.item)),
                        )
                        .unwrap_or_else(|| format!("{group_size} tool calls"))
                    }),
                    expanded,
                    p,
                    &mono,
                    cx.listener({
                        let owner = owner.clone();
                        move |s, _, _, cx| s.toggle_row(&owner, index, &binding, cx)
                    }),
                ));
                if expanded {
                    for (offset, item_key) in keys.iter().take(visible).enumerate() {
                        if let Some(entry) = t.entry(item_key) {
                            let local_review = (self.link.remote().is_none()
                                && t.active_turn().is_none())
                            .then(|| super::terminal_review::Review::failed(entry, &self.project))
                            .flatten()
                            .filter(super::terminal_review::Review::local_available);
                            let show_all = shown_flags.get(offset).copied().unwrap_or(false);
                            let view = cx.weak_entity();
                            let (id, item) = (owner.clone(), item_key.clone());
                            let toggle_all = {
                                let (id, item) = (owner.clone(), item_key.clone());
                                cx.listener(move |s, _, _, cx| {
                                    if let Some(v) = s.transcript_views.get_mut(&id) {
                                        if !v.show_all.remove(&item) {
                                            v.show_all.insert(item.clone());
                                        }
                                        v.list.remeasure_items(index..index + 1);
                                    }
                                    cx.notify();
                                })
                            };
                            let report = {
                                let (id, item) = (id.clone(), item.clone());
                                cx.listener(move |s, _, _, cx| {
                                    if let Some(entry) = s
                                        .store
                                        .as_ref()
                                        .and_then(|store| store.transcript(&id))
                                        .and_then(|transcript| transcript.entry(&item))
                                    {
                                        let report = ox_desk_core::error_report::ErrorReport::new(
                                            &cards::full_text(entry),
                                            "Desktop → Session transcript → Failed tool",
                                            Some(s.project.clone()),
                                        );
                                        cx.emit(report);
                                    }
                                })
                            };
                            let copy_key = tool_copy_key(&owner, item_key, offset);
                            let found = find
                                .filter(|_| selected == Some(item_key))
                                .map(|find| &find.output);
                            let menu =
                                tool_context_menu(view.clone(), &id, &item, copy_key.clone());
                            let detail = cards::detail(
                                entry,
                                offset,
                                copy_key,
                                group_size > 1,
                                p,
                                &mono,
                                show_all,
                                cards::Output {
                                    place: (index, offset),
                                    query: find.map_or("", |find| find.query.as_str()),
                                    found,
                                },
                                toggle_all,
                                move |_, _, cx| {
                                    if let Some(view) = view.upgrade()
                                        && let Some(entry) = view
                                            .read(cx)
                                            .store
                                            .as_ref()
                                            .and_then(|s| s.transcript(&id))
                                            .and_then(|t| t.entry(&item))
                                    {
                                        cx.write_to_clipboard(ClipboardItem::new_string(
                                            cards::full_text(entry),
                                        ));
                                    }
                                },
                                report,
                            );
                            let reveal = found.map(|_| {
                                reveal_once(find.expect("a match is selected").reveal.clone())
                            });
                            group = group.child(
                                detail
                                    .relative()
                                    .when(found.is_some(), |detail| detail.bg(rgb(match_tint)))
                                    .children(reveal)
                                    .id(("tool-detail", offset))
                                    .context_menu(menu),
                            );
                            if let Some(review) = local_review {
                                let source = super::terminal_review::Source::Failed {
                                    thread: owner.clone(),
                                    item: item_key.clone(),
                                };
                                group =
                                    group
                                        .child(small(p, review.directory_label()))
                                        .child(button(
                                            p,
                                            ("terminal-tool", offset),
                                            "Run in OX terminal",
                                            false,
                                            self.inline_terminal_available(&owner),
                                            cx.listener(move |s, _, _, cx| {
                                                s.review_tool_command(
                                                    source.clone(),
                                                    review.clone(),
                                                    cx,
                                                );
                                            }),
                                        ));
                            }
                        }
                    }
                    if group_size > visible {
                        group = group.child(cards::more(
                            group_size - visible,
                            cx.listener(move |s, _, _, cx| {
                                if let Some(view) = s.transcript_views.get_mut(&owner) {
                                    view.tool_limits.insert(key.clone(), visible + cards::PAGE);
                                    view.list.remeasure_items(index..index + 1);
                                    cx.notify();
                                }
                            }),
                        ));
                    }
                }
                if group_size == 1 && !expanded {
                    let first = keys.front().expect("tool group has entries");
                    let confirm = tool_copy_key(id, first, 0);
                    let menu = tool_context_menu(cx.weak_entity(), id, first, confirm);
                    return frame.child(group.context_menu(menu)).into_any_element();
                }
                frame.child(group).into_any_element()
            }
        }
    }

    fn toggle_row(&mut self, owner: &str, index: usize, key: &ItemKey, cx: &mut Context<Self>) {
        if let Some(state) = self.transcript_views.get_mut(owner) {
            if !state.expanded.remove(key) {
                state.expanded.insert(key.clone());
            }
            state.list.remeasure_items(index..index + 1);
            cx.notify();
        }
    }
}

/// The carried block and request to show folded, for the first user message
/// of a handoff target only.
fn handoff_fold(
    store: &ox_desk_core::store::Store,
    id: &str,
    key: &ItemKey,
    text: &str,
) -> Option<(String, String)> {
    let t = store.transcript(id)?;
    ox_desk_core::handoff::fold(store.origin(id), t, key, text)
        .map(|(block, request)| (block.to_owned(), request.to_owned()))
}

/// A handoff link as a card: the other session's title, the route it is on, and a state tone.
/// Success and failure read differently at a glance; the open control is optional.
fn handoff_card(
    p: Palette,
    id: impl Into<ElementId>,
    eyebrow: &str,
    title: String,
    detail: String,
    tone: u32,
    open: Option<Button>,
) -> AnyElement {
    row()
        .id(id)
        .w_full()
        .gap_3()
        .p_2()
        .border_1()
        .border_color(rgb(p.line))
        .bg(rgb(p.panel))
        .child(div().w(px(3.)).min_h(px(36.)).flex_shrink_0().bg(rgb(tone)))
        .child(
            col()
                .flex_1()
                .min_w_0()
                .gap_1()
                .child(
                    div()
                        .text_size(p.text(Step::Label))
                        .font_family("monospace")
                        .text_color(rgb(tone))
                        .child(eyebrow.to_owned()),
                )
                .child(
                    div()
                        .text_size(p.text(Step::Ui))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(p.fg))
                        .truncate()
                        .child(title),
                )
                .child(small(p, detail)),
        )
        .children(open)
        .into_any_element()
}

/// The session's title when this client has it, else a readable stand-in. Never a session id.
fn session_title(store: &ox_desk_core::store::Store, session: &str, fallback: String) -> String {
    store
        .catalog_row(session)
        .map(|row| row.title().to_owned())
        .unwrap_or(fallback)
}

/// The handoff link cards at the top of a session: where it came from, where it went, and
/// each attempt still running or failed.
fn handoff_banner(
    store: &ox_desk_core::store::Store,
    id: &str,
    dismissed_attempts: &std::collections::HashSet<String>,
    p: Palette,
    cx: &mut Context<Workbench>,
) -> Option<Div> {
    let mut lines: Vec<AnyElement> = Vec::new();
    let route = &store.profile().route;
    if let Some(origin) = store.origin(id)
        && let Some(text) = ox_desk_core::handoff::marker(origin)
        && let Some(h) = &origin.handoff
    {
        let source = h.session.clone();
        let title = session_title(
            store,
            &source,
            format!("Earlier session on {}", h.route.label()),
        );
        let open = (&h.route == route).then(|| {
            button(
                p,
                "handoff-source",
                "Open",
                false,
                true,
                cx.listener(move |s, _, _, cx| {
                    s.action(cx, DeskAction::SelectThread(source.clone()))
                }),
            )
        });
        lines.push(handoff_card(
            p,
            "handoff-source-card",
            "CONTINUED FROM",
            title,
            format!("{} · {text}", h.route.label()),
            p.line_strong,
            open,
        ));
    }
    let list = |key: &str| {
        store
            .session_mark(id, key)
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default()
    };
    for (i, to) in list("handed_off_to").into_iter().enumerate() {
        let label = to["label"].as_str().unwrap_or("another route").to_owned();
        let session = to["session"].as_str().unwrap_or_default().to_owned();
        let same = serde_json::from_value::<ox_desk_core::runtime::Route>(to["route"].clone())
            .is_ok_and(|r| &r == route);
        let title = session_title(store, &session, format!("Continued in {label}"));
        let open = same.then(|| {
            button(
                p,
                ("handoff-target", i),
                "Open",
                false,
                true,
                cx.listener(move |s, _, _, cx| {
                    s.action(cx, DeskAction::SelectThread(session.clone()))
                }),
            )
        });
        lines.push(handoff_card(
            p,
            ("handoff-target-card", i),
            "HANDED OFF TO",
            title,
            label,
            p.success,
            open,
        ));
    }
    for (i, attempt) in list("handoff_attempts").into_iter().enumerate() {
        let label = attempt["label"].as_str().unwrap_or("another route");
        let title = format!("Continue in {label}");
        let card = if attempt["status"].as_str() == Some("failed") {
            let attempt_id = attempt["id"]
                .as_str()
                .map(str::to_owned)
                .unwrap_or_else(|| format!("failed-{i}-{label}"));
            if dismissed_attempts.contains(&attempt_id) {
                continue;
            }
            let dismiss = button(
                p,
                ("handoff-attempt-dismiss", i),
                "Dismiss",
                false,
                true,
                cx.listener(move |s, _, _, cx| {
                    s.dismissed_handoff_attempts.insert(attempt_id.clone());
                    cx.notify();
                }),
            );
            handoff_card(
                p,
                ("handoff-attempt", i),
                "HANDOFF FAILED",
                title,
                attempt["message"]
                    .as_str()
                    .unwrap_or("unknown error")
                    .to_owned(),
                p.error,
                Some(dismiss),
            )
        } else {
            handoff_card(
                p,
                ("handoff-attempt", i),
                "HANDING OFF",
                title,
                "Starting the new session…".into(),
                p.accent,
                None,
            )
        };
        lines.push(card);
    }
    (!lines.is_empty()).then(|| col().gap_2().py_2().children(lines))
}

#[cfg(test)]
mod tests {
    use super::handoff_fold;
    use ox_desk_core::transcript::ItemKey;
    use ox_desk_core::{
        host_protocol::{Cursor, ScopeState, Server, SessionView, Timeline, TimelineItem},
        links::LinkEvent,
        runtime::Runtime,
        store::{Profile, Store},
    };
    use serde_json::json;

    /// Desktop and Mobile keep the reader's place across a prepended page by
    /// splicing the new rows in at the start: the list's scroll anchor moves
    /// with the row it was on.
    #[test]
    fn a_prepended_page_keeps_the_row_being_read() {
        use gpui::{ListAlignment, ListOffset, ListState, px};
        let list = ListState::new(30, ListAlignment::Bottom, px(350.));
        list.scroll_to(ListOffset {
            item_ix: 3,
            offset_in_item: px(12.),
        });
        list.splice(0..0, 20);
        assert_eq!(list.item_count(), 50);
        let top = list.logical_scroll_top();
        assert_eq!((top.item_ix, top.offset_in_item), (23, px(12.)));
        // Rows appended at the end leave it alone.
        list.splice(50..50, 2);
        let top = list.logical_scroll_top();
        assert_eq!((top.item_ix, top.offset_in_item), (23, px(12.)));
    }

    #[test]
    fn only_a_handoff_targets_first_user_message_is_folded() {
        let route = Runtime::Claude.route(None);
        let mut store = Store::remote_client(
            Profile {
                project: "/p".into(),
                route: route.clone(),
                provider: "anthropic".into(),
            },
            |_, _| Ok("sent".into()),
        );
        let block = "<ox-handoff>\ncarried\n</ox-handoff>\n\nrequest";
        let user = |turn: &str, id: &str| TimelineItem {
            turn: turn.into(),
            id: id.into(),
            role: "user".into(),
            text: block.into(),
            revision: 1,
            detail: json!({"UserMessage": {"content": [{"text": block}]}}),
        };
        let timeline = Timeline {
            items: vec![user("t1", "u1"), user("t2", "u2")],
            detail: json!({"ready": true}),
            ..Default::default()
        };
        let origin: serde_json::Value = serde_json::from_str(
            &r#"{"relation":"handoff","parent":{"project":"/p","scope":null,"session":"s","runtime":"claude"},
            "launch":"operator:x","by_operator":true,"runtime":"claude","route":ROUTE,
            "mode":"session","job_id":0,"requested":"read","ceiling":"read","source":null,
            "handoff":{"scope":{"project":"/p","route":ROUTE},"session":"s","native":null,"title":"t",
                "runtime":"claude","route":ROUTE,"source_access":null,"source_level":null,
                "decision":"inherited","selection":{"total":0,"carried":0,"omitted":0,"items":[],"cut":[],
                "ranges":[],"window":64000,"window_known":false}}}"#
                .replace("ROUTE", &serde_json::to_string(&route).unwrap()),
        )
        .unwrap();
        let session = |id: &str, detail| SessionView {
            id: id.into(),
            title: id.into(),
            parent: None,
            status: "idle".into(),
            updated_at: 1,
            capabilities: vec!["open".into()],
            detail,
        };
        store.apply(LinkEvent::Host(Box::new(Server::Snapshot {
            cursor: Cursor {
                epoch: "e".into(),
                seq: 1,
            },
            scopes: vec![ScopeState {
                scope: ox_desk_core::host_protocol::Scope {
                    project: "/p".into(),
                    route,
                },
                connection: "ready".into(),
                capabilities: vec![],
                sessions: vec![
                    session("target", json!({"origin": origin})),
                    session("plain", json!({})),
                ],
                asks: vec![],
                transcripts: [
                    ("target".to_owned(), timeline.clone()),
                    ("plain".to_owned(), timeline),
                ]
                .into(),
                detail: json!({}),
                synced: Default::default(),
            }],
        })));
        let key = |turn: &str, id: &str| ItemKey {
            turn: turn.into(),
            item: id.into(),
        };
        assert!(store.origin("target").is_some());
        assert_eq!(
            handoff_fold(&store, "target", &key("t1", "u1"), block).map(|(_, r)| r),
            Some("request".to_owned())
        );
        assert_eq!(
            handoff_fold(&store, "target", &key("t2", "u2"), block),
            None
        );
        assert_eq!(handoff_fold(&store, "plain", &key("t1", "u1"), block), None);
    }
}
