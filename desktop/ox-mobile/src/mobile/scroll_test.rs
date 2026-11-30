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
};
use std::cell::Cell;

const SESSIONS: usize = 1_000;
const TOOLS: usize = 1_000;
const THREAD: &str = "fixture-0";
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
                    detail: serde_json::json!({"ready": true}),
                    items: (0..TOOLS).map(|index| TimelineItem {
                        turn: "tool-heavy-turn".into(),
                        id: format!("tool-{index}"),
                        role: "tool".into(),
                        text: format!("Tool {index}"),
                        revision: 1,
                        detail: serde_json::json!({
                            "item": {"ToolCall": {"tool": format!("Tool {index}"), "status": "complete"}}
                        }),
                    }).collect(),
                })].into(),
                detail: serde_json::json!({"ready": true}),
            }],
        })));
        assert_eq!(store.threads().len(), SESSIONS);
        assert_eq!(store.transcript(THREAD).unwrap().len(), TOOLS);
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
                        app.screen = Screen::Conversation;
                        app.refresh_conversation(window, cx);
                        app.list.scroll_to(ListOffset {
                            item_ix: TOOLS / 2,
                            offset_in_item: px(0.),
                        });
                        cx.notify();
                    });
                    window.refresh();
                    window.on_next_frame(|_, _| {
                        let (count, furthest) = BUILT.with(|built| built.take().unwrap());
                        assert!(
                            (1..TOOLS / 4).contains(&count),
                            "transcript layout built {count} rows"
                        );
                        assert!(
                            furthest >= TOOLS / 2,
                            "the middle of the transcript never rendered"
                        );
                        eprintln!(
                            "OX Mobile virtual Sessions and transcript rendered and scrolled"
                        );
                    });
                });
            });
        });
    }
}
