//! Exercise the real session and transcript render paths with long fixtures.
use super::{Mobile, Screen};
use crate::remote;
use gpui::{Context, ListOffset, Window, px};
use ox_desk_core::{
    actions::Action,
    host_protocol::{Cursor, Scope, ScopeState, Server, SessionView, Timeline, TimelineItem},
    links::LinkEvent,
    runtime::Route,
    store::{Profile, Store},
    transcript::ItemKey,
};
use serde_json::{Value, json};
use std::cell::Cell;

const SESSIONS: usize = 1_000;
const TOOLS: usize = 1_000;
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

fn activity_items() -> [TimelineItem; 6] {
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
            "command",
            "tool",
            &command,
            json!({"item": {"CommandExecution": {
                "command": command,
                "status": "inProgress"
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
}

pub(super) fn record_row(index: usize) {
    BUILT.with(|built| {
        if let Some((count, furthest)) = built.get() {
            built.set(Some((count + 1, furthest.max(index))));
        }
    });
}

impl Mobile {
    pub(super) fn run_session_scroll_test(&mut self, window: &Window, cx: &Context<Self>) {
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
                        capabilities: vec!["open".into()],
                        detail: serde_json::json!({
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
                    items: (0..TOOLS).map(|index| TimelineItem {
                        turn: "tool-heavy-turn".into(),
                        id: format!("tool-{index}"),
                        role: "tool".into(),
                        text: format!("Tool {index}"),
                        revision: 1,
                        detail: serde_json::json!({
                            "item": {"ToolCall": {"tool": format!("Tool {index}"), "status": "complete"}}
                        }),
                    }).chain(activity_items()).collect(),
                    ..Default::default()
                })].into(),
                detail: serde_json::json!({"ready": true}),
            }],
        })));
        assert_eq!(store.threads().len(), SESSIONS);
        let transcript = store.transcript(THREAD).unwrap();
        assert_eq!(transcript.len(), TOOLS + 5);
        for (offset, id) in ["short-reply", "summary", "progress", "command", "reply"]
            .into_iter()
            .enumerate()
        {
            assert_eq!(
                transcript.row_index(&ItemKey {
                    turn: ACTIVE_TURN.into(),
                    item: id.into()
                }),
                Some(TOOLS + offset),
            );
        }
        store.dispatch(Action::SelectThread(THREAD.into())).unwrap();
        self.scope = Some(scope);
        self.session = Some(remote::Session::scroll_fixture(store));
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
                        let child = SessionView {
                            id: "catalog-child".into(),
                            title: "Catalog-only worker".into(),
                            parent: Some(THREAD.into()),
                            status: "running".into(),
                            updated_at: 1,
                            capabilities: vec![],
                            detail: json!({}),
                        };
                        app.catalog.seed_alignment_rows(scope.clone(), vec![child.clone()], cx);
                        app.navigate(Screen::Conversation, window, cx);
                        app.refresh_conversation(window, cx);
                        assert_eq!(app.worker_count(), 1, "conversation lost its host catalog");
                        app.catalog.seed_alignment_rows(scope.clone(), vec![], cx);
                        assert_eq!(app.worker_count(), 0, "removed worker remained visible");
                        app.catalog.seed_alignment_rows(scope, vec![child], cx);
                        assert_eq!(app.worker_count(), 1, "catalog-only arrival stayed hidden");
                        app.list.scroll_to(ListOffset {
                            item_ix: TOOLS / 2,
                            offset_in_item: px(0.),
                        });
                        cx.notify();
                    });
                    window.refresh();
                    window.on_next_frame(move |window, cx| {
                        let (count, furthest) = BUILT.with(|built| built.take().unwrap());
                        assert!(
                            (1..TOOLS / 4).contains(&count),
                            "transcript layout built {count} rows"
                        );
                        assert!(
                            furthest >= TOOLS / 2,
                            "the middle of the transcript never rendered"
                        );
                        let list = view.upgrade().unwrap().read(cx).list.clone();
                        list.scroll_to(ListOffset {
                            item_ix: TOOLS,
                            offset_in_item: px(0.),
                        });
                        window.refresh();
                        window.on_next_frame(move |_, _| {
                            let row_height = |offset| {
                                list.bounds_for_item(TOOLS + offset)
                                    .expect("active transcript row must be laid out")
                                    .size
                                    .height
                            };
                            assert!(row_height(1) > px(0.), "missing reasoning summary");
                            assert!(row_height(2) > px(0.), "missing progress message");
                            assert!(row_height(3) < px(88.), "command details are open by default");
                            let (short, long) = (row_height(0), row_height(4));
                            assert!(
                                long > short + px(32.),
                                "long Markdown bullets must wrap beyond the short ones ({long:?} vs {short:?})"
                            );
                            eprintln!("OX Mobile active transcript rendered with a multiline Markdown reply");
                            eprintln!(
                                "OX Mobile virtual Sessions and transcript rendered and scrolled"
                            );
                        });
                    });
                });
            });
        });
    }
}
