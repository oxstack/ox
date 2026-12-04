//! Exercise the real session and transcript render paths with long fixtures.
use super::{Mobile, Screen, model_picker};
use crate::remote;
use gpui::{Context, Div, ListOffset, Pixels, Point, Window, px};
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
    static MEASURE_ROW: Cell<Option<usize>> = const { Cell::new(None) };
    static ROW_CENTER: Cell<Option<Point<Pixels>>> = const { Cell::new(None) };
}

/// A bottom-aligned list can display its final rows with a logical scroll
/// position one past the last item. Measure the painted child in that case.
pub(super) fn observe(index: usize, row: Div) -> Div {
    if MEASURE_ROW.get() != Some(index) {
        return row;
    }
    row.on_children_prepainted(|children, _, _| ROW_CENTER.set(Some(children[0].center())))
}

pub(super) fn record_row(index: usize) {
    BUILT.with(|built| {
        if let Some((count, furthest)) = built.get() {
            built.set(Some((count + 1, furthest.max(index))));
        }
    });
}

fn fixture_models() -> ox_desk_core::slash::Capabilities {
    let mut caps = ox_desk_core::slash::Capabilities::default();
    std::sync::Arc::make_mut(&mut caps.models).insert("fixture-model".into(), Default::default());
    caps
}

fn tool_key(index: usize) -> ItemKey {
    ItemKey {
        turn: "tool-heavy-turn".into(),
        item: format!("tool-{index}"),
    }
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
                        capabilities: vec!["open".into(), "model_options".into()],
                        detail: serde_json::json!({
                            "command_caps": (if index == 0 { Some(fixture_models()) } else { None }),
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
                        app.screen = Screen::Conversation;
                        app.refresh_conversation(window, cx);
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
                        window.on_next_frame(move |window, cx| {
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
                            view.upgrade().unwrap().update(cx, |app, cx| app.check_navigation(window, cx));
                        });
                    });
                });
            });
        });
    }

    fn check_navigation(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Local identity only. The fixture's Store handles every conversation action.
        let origin = "https://scroll-fixture.ts.net";
        let credential = serde_json::from_value(json!({
            "origin": origin, "token": "scroll-fixture",
            "key": {"Software": "AQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQE"}
        }))
        .unwrap();
        self.client = Some(ox_host_web::client::PairedClient::new(origin, &credential).unwrap());
        let binding = self.find_binding().unwrap();
        assert!(model_picker::entry(self, cx).is_some());
        self.model_open = Some(binding.clone());
        self.navigate(Screen::Model, window, cx);
        self.navigate(Screen::Routes, window, cx);
        self.handle_edge_back(window, cx);
        assert!(self.screen == Screen::Model);
        let store = model_picker::store_for(self, self.model_open.as_ref().unwrap()).unwrap();
        assert!(
            store
                .command_caps(Some(THREAD))
                .models
                .contains_key("fixture-model")
        );
        self.handle_edge_back(window, cx);
        assert!(self.screen == Screen::Conversation && self.model_open.is_none());

        self.open_find_transcript(window, cx);
        // Tool 50, Tool 500 ... Tool 509 belong to one turn. Older from 500
        // must cross hundreds of offscreen tools to reach 50.
        self.find_input
            .update(cx, |field, cx| field.set_value("Tool 50", window, cx));
        self.select_find_result(&binding, &tool_key(500), window, cx);
        self.check_tool_frame(500, window, cx);
    }

    fn check_streamed_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        use ox_desk_core::host_protocol::{AppendTarget, Change};
        const NEEDLE: &str = "streamed-find-426";
        self.open_find_transcript(window, cx);
        self.find_input
            .update(cx, |field, cx| field.set_value(NEEDLE, window, cx));
        let view = cx.weak_entity();
        window.on_next_frame(move |window, cx| {
            let entity = view.upgrade().unwrap();
            entity.update(cx, |app, cx| {
                assert!(app.find_results.as_ref().is_some_and(|(rows, _)| rows.is_empty()));
                let delta = Server::Delta {
                    scope: app.scope.clone().unwrap(),
                    cursor: Cursor { epoch: "scroll-fixture".into(), seq: 2 },
                    changes: vec![Change::Append {
                        thread: THREAD.into(), turn: ACTIVE_TURN.into(), id: "command".into(),
                        target: AppendTarget::Output, text: NEEDLE.into(), revision: 2,
                    }],
                };
                app.store_mut().unwrap().drain(
                    vec![LinkEvent::Host(Box::new(delta))], std::time::Instant::now(),
                );
                app.refresh_conversation(window, cx);
                cx.notify();
            });
            window.on_next_frame(move |window, cx| {
                let key = ItemKey { turn: ACTIVE_TURN.into(), item: "command".into() };
                entity.update(cx, |app, cx| {
                    assert!(app.screen == Screen::FindTranscript);
                    let (rows, _) = app.find_results.as_ref().unwrap();
                    assert_eq!(rows.len(), 1);
                    assert_eq!(rows[0].0, key);
                    assert!(rows[0].1.contains(NEEDLE));
                    let binding = app.find_binding().unwrap();
                    let index = app.store().unwrap().transcript(THREAD).unwrap().row_index(&key).unwrap();
                    MEASURE_ROW.set(Some(index));
                    ROW_CENTER.set(None);
                    app.select_find_result(&binding, &key, window, cx);
                });
                window.on_next_frame(move |window, cx| entity.update(cx, |app, cx| {
                    assert!(app.screen == Screen::Conversation && app.find_highlight(&key));
                    MEASURE_ROW.set(None);
                    let center = ROW_CENTER.take().expect("streamed command row was painted");
                    let viewport = app.list.viewport_bounds();
                    assert!(viewport.contains(&center), "command center {center:?} outside {viewport:?}");
                    eprintln!("OX Mobile open Find gained a streamed output match and jumped to its command");
                    app.check_project_hub(window, cx);
                }));
            });
        });
    }

    fn check_project_hub(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let scope = self.scope.clone().unwrap();
        let project = "scroll-project";
        self.client = None;
        self.directory.defined = Some(vec![
            serde_json::from_value(json!({
                "id": project, "name": "Scroll fixture", "folders": [scope.project]
            }))
            .unwrap(),
        ]);
        let history = (0..SESSIONS)
            .map(|index| {
                (
                    scope.clone(),
                    SessionView {
                        id: format!("history-{index}"),
                        title: format!("Historical conversation {index}"),
                        parent: None,
                        status: "idle".into(),
                        updated_at: index as i64,
                        capabilities: vec!["open".into()],
                        detail: Value::Null,
                    },
                )
            })
            .collect();
        let list = self.projects_ui.scroll_fixture_history(history);
        BUILT.with(|built| built.set(Some((0, 0))));
        self.open_project_screen(project.into(), window, cx);
        let view = cx.weak_entity();
        window.on_next_frame(move |window, _| {
            window.on_next_frame(move |window, _| {
                let (count, furthest) = BUILT.with(|built| built.replace(Some((0, 0))).unwrap());
                assert!(
                    (1..SESSIONS / 4).contains(&count) && furthest < SESSIONS / 4,
                    "initial Project Hub layout built {count} rows through {furthest}"
                );
                list.scroll_to(ListOffset {
                    item_ix: SESSIONS / 2,
                    offset_in_item: px(0.),
                });
                window.refresh();
                window.on_next_frame(move |window, cx| {
                    let (middle, furthest) = BUILT.with(|built| built.take().unwrap());
                    assert!(
                        (1..SESSIONS / 4).contains(&middle) && furthest >= SESSIONS / 2,
                        "Project Hub midpoint built {middle} rows through {furthest}"
                    );
                    assert!(list.bounds_for_item(SESSIONS / 2).is_some());
                    eprintln!("OX Mobile Project Hub built {count} initial rows and {middle} midpoint rows for {SESSIONS} historical sessions");
                    view.upgrade().unwrap().update(cx, |app, cx| {
                        app.check_hub_archive(scope, list, window, cx);
                    });
                });
            });
        });
    }

    fn check_hub_archive(
        &mut self,
        scope: Scope,
        list: gpui::ListState,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use ox_desk_core::live_catalog::LiveCatalogEvent::Archived;
        let before = list.item_count();
        let archived = ["history-500".to_string()].into_iter().collect();
        self.catalog
            .receive_fixture_event(Archived(scope.clone(), archived), cx);
        let view = cx.weak_entity();
        window.on_next_frame(move |window, cx| {
            assert_eq!(
                list.item_count(),
                before - 1,
                "archived history row stayed visible"
            );
            view.upgrade().unwrap().update(cx, |app, cx| {
                app.catalog
                    .receive_fixture_event(Archived(scope, Default::default()), cx);
            });
            window.on_next_frame(move |_, _| {
                assert_eq!(
                    list.item_count(),
                    before,
                    "unarchived history row stayed hidden"
                );
                eprintln!("OX Mobile Project Hub applied archive and restore to cached history");
                eprintln!("OX Mobile virtual Sessions and transcript rendered and scrolled");
            });
        });
    }

    fn check_tool_frame(&self, index: usize, window: &mut Window, cx: &Context<Self>) {
        let view = cx.weak_entity();
        window.on_next_frame(move |window, cx| {
            view.upgrade().unwrap().update(cx, |app, cx| {
                assert!(app.find_highlight(&tool_key(index)));
                assert!(!app.find_highlight(&tool_key(index + 1)));
                assert_eq!(app.list.logical_scroll_top().item_ix, index);
                let bounds = app
                    .list
                    .bounds_for_item(index)
                    .expect("selected tool was laid out");
                assert!(app.list.viewport_bounds().contains(&bounds.center()));
                if index == 500 {
                    app.step_find_match(1, window, cx);
                    app.check_tool_frame(50, window, cx);
                } else {
                    app.step_find_match(-1, window, cx);
                    assert!(app.find_highlight(&tool_key(500)));
                    assert_eq!(app.list.logical_scroll_top().item_ix, 500);
                    eprintln!("OX Mobile Model return and tool Find navigation verified");
                    app.check_streamed_find(window, cx);
                }
            });
        });
    }
}
