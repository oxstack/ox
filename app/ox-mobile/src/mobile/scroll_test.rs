//! Exercise the real session and transcript render paths with long fixtures.
pub(super) mod find;

use super::{Mobile, Screen};
use crate::remote;
use gpui::{Context, Div, ListOffset, ListState, Pixels, Window, px};
use ox_desk_core::{
    actions::Action,
    host_protocol::{Cursor, Scope, ScopeState, Server, SessionView, Timeline, TimelineItem},
    links::LinkEvent,
    runtime::Route,
    store::{Profile, Store},
    transcript::ItemKey,
};
use serde_json::{Value, json};
use std::cell::{Cell, RefCell};

const SESSIONS: usize = 1_000;
const TOOL_TURNS: usize = 1_000;
const THREAD: &str = "fixture-0";
const ACTIVE_TURN: &str = "active-turn";

fn active_item(id: &str, role: &str, text: &str, detail: Value) -> TimelineItem {
    TimelineItem {
        turn: ACTIVE_TURN.into(),
        id: id.into(),
        role: role.into(),
        text: text.into(),
        detail,
        revision: 1,
    }
}

// Retain a thousand virtual rows and exercise Find in a group longer than one page.
fn tool_turn(index: usize) -> impl Iterator<Item = TimelineItem> {
    let helpers = if index == 500 { 16 } else { 0 };
    (0..=helpers).map(move |offset| {
        let (id, tool) = if offset == helpers {
            (format!("tool-{index}"), format!("Tool {index}"))
        } else {
            (format!("helper-{offset}"), format!("Helper {offset}"))
        };
        TimelineItem {
            turn: format!("tool-turn-{index}"),
            id,
            role: "tool".into(),
            detail: json!({"item": {"ToolCall": {"tool": tool, "status": if offset == 1 { "failed" } else { "complete" }}}}),
            text: tool,
            revision: 1,
        }
    })
}

fn activity_items() -> [TimelineItem; 8] {
    let command = format!(
        "/usr/bin/bash -lc '{}'",
        "cargo test --locked --workspace && ".repeat(16) + "cargo fmt --all -- --check"
    );
    let summary = "Checking the transcript at phone width.";
    [
        active_item(
            "short-reply",
            "assistant",
            "- Short bullet.\n  - Run `cargo test --locked`.\n- Final bullet.",
            Value::Null,
        ),
        active_item(
            "empty-reasoning",
            "thinking",
            " ",
            json!({"Reasoning": {"summary": [" "]}}),
        ),
        active_item(
            "summary",
            "thinking",
            summary,
            json!({"Reasoning": {"summary": [summary]}}),
        ),
        active_item(
            "progress",
            "assistant",
            "I found the layout problem and am checking the fix.",
            json!({"update": true}),
        ),
        active_item(
            "read",
            "tool",
            "Read file",
            json!({"item": {"ToolCall": {"tool": "Read file", "status": "completed"}}}),
        ),
        active_item(
            "search",
            "tool",
            "Search files",
            json!({"item": {"ToolCall": {"tool": "Search files", "status": "failed"}}}),
        ),
        active_item(
            "command",
            "tool",
            &command,
            json!({"item": {"CommandExecution": {
                "command": command,
                "status": "inProgress",
                "aggregated_output": "Starting checks.\n"
            }}}),
        ),
        active_item(
            "reply",
            "assistant",
            concat!(
                "- The conversation should keep the whole sentence readable even on a narrow ",
                "phone and show the rest of this bullet on another line.\n",
                "  - Run `cargo test --locked` to check that inline code and the words after it ",
                "also fit within the conversation.\n",
                "- The final bullet should also remain visible."
            ),
            Value::Null,
        ),
    ]
}

thread_local! {
    static BUILT: Cell<Option<(usize, usize)>> = const { Cell::new(None) };
    static ACTIVE_ROW: RefCell<Option<ActiveRow>> = const { RefCell::new(None) };
}

pub(super) fn record_row(index: usize) {
    BUILT.with(|built| {
        if let Some((count, furthest)) = built.get() {
            built.set(Some((count + 1, furthest.max(index))));
        }
    });
}

struct ActiveRow {
    list: ListState,
    index: usize,
    short_height: Pixels,
}

impl ActiveRow {
    fn scroll_to(self, window: &mut Window) {
        self.list.scroll_to(ListOffset {
            item_ix: self.index,
            offset_in_item: px(0.),
        });
        ACTIVE_ROW.replace(Some(self));
        window.refresh();
    }
}

// When the last rows fit, a bottom-aligned list can anchor past its last
// item. bounds_for_item then returns None even for rows it just drew.
// Measure the rendered child and scroll to the next row after this frame.
pub(super) fn observe_active_row(index: usize, row: Div) -> Div {
    if !ACTIVE_ROW.with_borrow(|pending| pending.as_ref().is_some_and(|row| row.index == index)) {
        return row;
    }

    row.on_children_prepainted(move |children, window, _| {
        let Some(mut active) =
            ACTIVE_ROW.with_borrow_mut(|row| row.take_if(|row| row.index == index))
        else {
            return;
        };
        let height = children[0].size.height;
        match index - TOOL_TURNS {
            0 => {
                assert!(height > px(0.), "missing short Markdown reply");
                active.short_height = height;
            }
            1 => assert!(height > px(0.), "missing reasoning summary"),
            2 => assert!(height > px(0.), "missing progress message"),
            3 => assert!(height < px(88.), "a tool group expanded without user input"),
            4 => {
                assert!(
                    height > active.short_height + px(32.),
                    "long Markdown bullets must wrap beyond the short ones ({height:?} vs {:?})",
                    active.short_height
                );
                eprintln!("OX Mobile active transcript rendered with a multiline Markdown reply");
                eprintln!("OX Mobile virtual Sessions and transcript rendered and scrolled");
                return;
            }
            _ => unreachable!(),
        }
        active.index += 1;
        window.on_next_frame(move |window, _| active.scroll_to(window));
    })
}

impl Mobile {
    pub(super) fn open_transcript_reader_fixture(&mut self) {
        self.prepare_scroll_fixture();
        self.screen = Screen::Conversation;
    }

    fn prepare_scroll_fixture(&mut self) {
        let scope = Scope {
            project: "/fixture".into(),
            route: Route::CODEX_SUBSCRIPTION,
        };
        let mut store = Store::remote_client(
            Profile {
                project: scope.project.clone(),
                route: scope.route.clone(),
                provider: String::new(),
            },
            // The composer may fire host requests when it appears. The
            // fixture gives them a local receipt and has no network link.
            |_, _| Ok("scroll-fixture-request".into()),
        );
        store.apply(LinkEvent::Host(Box::new(Server::Snapshot {
            cursor: Cursor {
                epoch: "scroll-fixture".into(),
                seq: 1,
            },
            scopes: vec![ScopeState {
                scope: scope.clone(),
                connection: "ready".into(),
                capabilities: vec![],
                sessions: (0..SESSIONS)
                    .map(|index| SessionView {
                        id: format!("fixture-{index}"),
                        title: format!("Conversation {index}"),
                        parent: None,
                        status: "idle".into(),
                        updated_at: index as i64,
                        capabilities: vec!["open".into(), "model_options".into(), "steer".into(), "attach_image".into(), "attach_file".into()],
                        detail: serde_json::json!({
                            "command_caps": (if index == 0 { Some(find::fixture_models()) } else { None }),
                            "row": {
                                "id": format!("fixture-{index}"),
                                "cwd": "/fixture",
                                "modelProvider": "",
                                "name": format!("Conversation {index}"),
                                "updatedAt": index,
                            },
                        }),
                    })
                    .collect(),
                asks: vec![],
                transcripts: [(THREAD.into(), Timeline {
                    detail: json!({"ready": true, "active": ACTIVE_TURN}),
                    items: (0..TOOL_TURNS).flat_map(tool_turn).chain(activity_items()).collect(),
                    ..Default::default()
                })].into(),
                detail: serde_json::json!({"ready": true}),
                synced: Default::default(),
            }],
        })));
        assert_eq!(store.threads().len(), SESSIONS);
        let transcript = store.transcript(THREAD).unwrap();
        assert_eq!(transcript.len(), TOOL_TURNS + 5);
        assert!(
            matches!(transcript.row(500), Some(ox_desk_core::transcript::Row::Tools(keys)) if keys.len() == 17)
        );
        for (offset, id) in ["short-reply", "summary", "progress", "command", "reply"]
            .into_iter()
            .enumerate()
        {
            assert_eq!(
                transcript.row_index(&ItemKey {
                    turn: ACTIVE_TURN.into(),
                    item: id.into()
                }),
                Some(TOOL_TURNS + offset),
            );
        }
        store.dispatch(Action::SelectThread(THREAD.into())).unwrap();
        self.scope = Some(scope);
        self.session = Some(remote::Session::scroll_fixture(store));
    }

    pub(super) fn run_session_scroll_test(&mut self, window: &Window, cx: &Context<Self>) {
        self.prepare_scroll_fixture();
        self.store_mut().unwrap().edit(
            Some(THREAD),
            "Please review the screenshots.\nStart with the active conversation.".into(),
        );
        self.screen = Screen::Sessions;
        BUILT.with(|built| built.set(Some((0, 0))));

        let view = cx.weak_entity();
        window.on_next_frame(move |window, _| {
            window.on_next_frame(move |window, cx| {
                let (count, _) = BUILT.with(|built| built.replace(Some((0, 0))).unwrap());
                assert!(
                    (1..SESSIONS / 4).contains(&count),
                    "initial layout built {count} rows"
                );
                eprintln!("Sessions initial layout built {count} rows");
                view.upgrade()
                    .unwrap()
                    .read(cx)
                    .sessions_list
                    .list
                    .scroll_to(ListOffset {
                        item_ix: SESSIONS / 2,
                        offset_in_item: px(0.),
                    });
                window.refresh();
                window.on_next_frame(move |window, cx| {
                    let (count, furthest) =
                        BUILT.with(|built| built.replace(Some((0, 0))).unwrap());
                    assert!(
                        (1..SESSIONS / 4).contains(&count),
                        "scroll layout built {count} rows"
                    );
                    assert!(
                        furthest >= SESSIONS / 2,
                        "the middle of the list never rendered"
                    );
                    eprintln!("Sessions midpoint layout built {count} rows");
                    view.upgrade().unwrap().update(cx, |app, cx| {
                        let scope = app.scope.clone().unwrap();
                        app.navigate(Screen::Projects, window, cx);
                        app.store_mut()
                            .unwrap()
                            .dispatch(Action::SelectThread("fixture-1".into()))
                            .unwrap();
                        app.catalog.receive_fixture_event(
                            ox_desk_core::live_catalog::LiveCatalogEvent::Replace(
                                scope.clone(),
                                vec![SessionView {
                                    id: THREAD.into(),
                                    title: "Recent thread".into(),
                                    parent: None,
                                    status: "running".into(),
                                    updated_at: 1,
                                    capabilities: vec!["open".into()],
                                    detail: json!({}),
                                }],
                            ),
                            cx,
                        );
                        app.catalog.begin_open(
                            scope.clone(),
                            THREAD.into(),
                            app.origin.clone(),
                            Screen::Projects,
                        );
                        let revision = app.catalog.data_revision();
                        assert_eq!(app.catalog.recent().len(), 1);
                        app.catalog.disconnect_fixture_watch(cx);
                        assert_ne!(app.catalog.data_revision(), revision);
                        assert!(
                            app.catalog.recent().is_empty(),
                            "Home kept a stale live row"
                        );
                        app.advance_catalog_open(window, cx);
                        assert!(
                            app.screen == Screen::Conversation,
                            "Home open needed the watch"
                        );
                        assert_eq!(app.owner(), Some(THREAD));
                        assert!(app.conversation_back == Screen::Projects);
                        assert!(app.catalog.pending().is_none());
                        app.catalog.stop();

                        let child = SessionView {
                            id: "catalog-child".into(),
                            title: "Catalog-only worker".into(),
                            parent: Some(THREAD.into()),
                            status: "running".into(),
                            updated_at: 1,
                            capabilities: vec![],
                            detail: json!({}),
                        };
                        app.catalog.receive_fixture_event(
                            ox_desk_core::live_catalog::LiveCatalogEvent::Replace(
                                scope.clone(),
                                vec![child.clone()],
                            ),
                            cx,
                        );
                        app.refresh_conversation(window, cx);
                        assert_eq!(
                            app.worker_counts().total(),
                            1,
                            "conversation lost its host catalog"
                        );
                        assert_eq!(app.worker_counts().active, 1);
                        app.catalog.receive_fixture_event(
                            ox_desk_core::live_catalog::LiveCatalogEvent::Replace(
                                scope.clone(),
                                vec![],
                            ),
                            cx,
                        );
                        assert_eq!(
                            app.worker_counts().total(),
                            0,
                            "removed worker remained visible"
                        );
                        app.catalog.receive_fixture_event(
                            ox_desk_core::live_catalog::LiveCatalogEvent::Replace(
                                scope.clone(),
                                vec![child.clone()],
                            ),
                            cx,
                        );
                        assert_eq!(
                            app.worker_counts().total(),
                            1,
                            "catalog-only arrival stayed hidden"
                        );
                        // History outlives the current checkout. Only a live
                        // update or an outstanding request makes it active.
                        app.projects_ui
                            .scroll_fixture_history(vec![(scope.clone(), child.clone())]);
                        app.catalog.receive_fixture_event(
                            ox_desk_core::live_catalog::LiveCatalogEvent::Replace(
                                scope.clone(),
                                vec![],
                            ),
                            cx,
                        );
                        assert_eq!(
                            app.worker_counts(),
                            super::WorkerCounts {
                                active: 0,
                                history: 1
                            }
                        );
                        let mut idle = child;
                        idle.status = "idle".into();
                        app.catalog.receive_fixture_event(
                            ox_desk_core::live_catalog::LiveCatalogEvent::Replace(
                                scope.clone(),
                                vec![idle.clone()],
                            ),
                            cx,
                        );
                        app.catalog.receive_fixture_event(
                            ox_desk_core::live_catalog::LiveCatalogEvent::Waiting(
                                scope.clone(),
                                [idle.id].into(),
                            ),
                            cx,
                        );
                        assert_eq!(
                            app.worker_counts(),
                            super::WorkerCounts {
                                active: 1,
                                history: 0
                            }
                        );
                        app.catalog.receive_fixture_event(
                            ox_desk_core::live_catalog::LiveCatalogEvent::Waiting(
                                scope,
                                Default::default(),
                            ),
                            cx,
                        );
                        assert_eq!(
                            app.worker_counts(),
                            super::WorkerCounts {
                                active: 0,
                                history: 1
                            }
                        );
                        app.list.scroll_to(ListOffset {
                            item_ix: TOOL_TURNS / 2,
                            offset_in_item: px(0.),
                        });
                        cx.notify();
                    });
                    window.refresh();
                    window.on_next_frame(move |window, cx| {
                        let (count, furthest) = BUILT.with(|built| built.take().unwrap());
                        assert!(
                            (1..TOOL_TURNS / 4).contains(&count),
                            "transcript layout built {count} rows"
                        );
                        assert!(
                            furthest >= TOOL_TURNS / 2,
                            "the middle of the transcript never rendered"
                        );
                        let list = view.upgrade().unwrap().read(cx).list.clone();
                        ActiveRow {
                            list,
                            index: TOOL_TURNS,
                            short_height: px(0.),
                        }
                        .scroll_to(window);
                    });
                });
            });
        });
    }
}
