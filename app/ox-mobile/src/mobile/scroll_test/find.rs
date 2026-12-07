//! Simulator checks for the Model return route, transcript Find, and Project Hub.
use super::{ACTIVE_TURN, BUILT, SESSIONS, THREAD, TOOL_TURNS};
use crate::mobile::{Mobile, Screen, model_picker};
use gpui::{Context, Div, ListOffset, ListState, Pixels, Point, Window, px};
use ox_desk_core::{
    host_protocol::{Cursor, Scope, Server, SessionView},
    links::LinkEvent,
    transcript::ItemKey,
};
use serde_json::{Value, json};
use std::cell::Cell;

const PROJECT: &str = "scroll-project";
const LEAD: &str = "release-lead";
const GUARDIAN: &str = "review-thread";

thread_local! {
    static MEASURE_ROW: Cell<Option<usize>> = const { Cell::new(None) };
    static ROW_CENTER: Cell<Option<Point<Pixels>>> = const { Cell::new(None) };
}

/// A bottom-aligned list can display its final rows with a logical scroll
/// position one past the last item. Measure the painted child in that case.
pub(in crate::mobile) fn observe_highlight(index: usize, row: Div) -> Div {
    if MEASURE_ROW.get() != Some(index) {
        return row;
    }
    row.on_children_prepainted(|children, _, _| ROW_CENTER.set(Some(children[0].center())))
}

pub(super) fn fixture_models() -> ox_desk_core::slash::Capabilities {
    let mut caps = ox_desk_core::slash::Capabilities::default();
    std::sync::Arc::make_mut(&mut caps.models).insert("fixture-model".into(), Default::default());
    caps
}

fn tool_key(index: usize) -> ItemKey {
    ItemKey {
        turn: format!("tool-turn-{index}"),
        item: format!("tool-{index}"),
    }
}

impl Mobile {
    pub(in crate::mobile) fn run_find_navigation_test(
        &mut self,
        window: &Window,
        cx: &Context<Self>,
    ) {
        self.prepare_scroll_fixture();
        self.screen = Screen::Sessions;
        let view = cx.weak_entity();
        window.on_next_frame(move |window, cx| {
            let entity = view.upgrade().unwrap();
            entity.update(cx, |app, cx| {
                app.navigate(Screen::Conversation, window, cx);
                app.refresh_conversation(window, cx);
            });
            window.on_next_frame(move |window, cx| {
                entity.update(cx, |app, cx| app.check_navigation(window, cx));
            });
        });
    }

    fn check_navigation(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Local identity only. The fixture's Store handles every conversation action.
        let origin = "iroh://4444444444444444444444444444444444444444444444444444444444444444";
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
        // Jump to the last call of a folded group, then across hundreds of rows.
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
        self.directory.support.projects = true;
        self.client = None;
        self.catalog.stop();
        self.directory.defined = Some(vec![
            serde_json::from_value(json!({
                "id": PROJECT, "name": "Scroll fixture", "folders": [scope.project]
            }))
            .unwrap(),
        ]);
        let mut history: Vec<_> = (0..SESSIONS)
            .map(|index| {
                (
                    scope.clone(),
                    SessionView {
                        id: format!("history-{index}"),
                        title: format!("Historical conversation {index}"),
                        parent: (index == 500).then(|| "history-499".into()),
                        status: "idle".into(),
                        updated_at: index as i64,
                        capabilities: vec!["open".into()],
                        detail: Value::Null,
                    },
                )
            })
            .collect();
        // The live Guardian has the current title. Its historical copy
        // carries the raw Codex parent recorded by an older host.
        history[SESSIONS - 2].1.id = LEAD.into();
        let guardian = &mut history[SESSIONS - 1].1;
        guardian.id = GUARDIAN.into();
        guardian.title = "Earlier title".into();
        guardian.detail = json!({"row": {"id": GUARDIAN, "parentThreadId": LEAD,
            "threadSource": "guardian_review"}});
        let mut live_guardian = guardian.clone();
        live_guardian.title = "Guardian review".into();
        live_guardian.detail = Value::Null;
        self.catalog.receive_fixture_event(
            ox_desk_core::live_catalog::LiveCatalogEvent::Replace(
                scope.clone(),
                vec![history[499].1.clone(), live_guardian],
            ),
            cx,
        );
        let list = self.projects_ui.scroll_fixture_history(history);
        self.navigate(Screen::Projects, window, cx);
        self.after_list_frame(window, cx, move |app, window, cx| {
            app.assert_guardian_collapsed();
            let activity = app.projects_ui.fixture_activity();
            let guardian = activity.iter().find(|row| row.id == GUARDIAN).unwrap();
            assert!(guardian.live);
            assert_eq!(guardian.role, crate::session_tree::Role::Subagent);
            assert_eq!(guardian.title, "Guardian review");
            assert_eq!(activity.iter().filter(|row| row.id == GUARDIAN).count(), 1);
            let child = activity.iter().find(|row| row.id == "history-500").unwrap();
            assert!(!child.live);
            assert_eq!(child.role, crate::session_tree::Role::Subagent);
            assert_eq!(
                child.parent_hint.as_deref(),
                Some("Under Historical conversation 499")
            );

            app.toggle_recent_branch((scope.clone(), LEAD.into()), false, cx);
            app.after_list_frame(window, cx, move |app, window, cx| {
                app.assert_guardian_expanded();
                app.toggle_recent_branch((scope.clone(), LEAD.into()), true, cx);
                app.check_guardian_search(scope, list, window, cx);
            });
        });
    }

    fn check_guardian_search(
        &mut self,
        scope: Scope,
        list: ListState,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.catalog.fixture_search("Guardian review", window, cx);
        self.after_list_frame(window, cx, move |app, window, cx| {
            assert_eq!(
                app.fixture_recent_rows(),
                [(LEAD.into(), 0), (GUARDIAN.into(), 1)]
            );
            app.catalog.clear_search(window, cx);
            cx.notify();
            app.after_list_frame(window, cx, move |app, window, cx| {
                app.assert_guardian_collapsed();
                app.check_project_scroll(scope, list, window, cx);
            });
        });
    }

    fn assert_guardian_expanded(&self) {
        let rows = self.fixture_recent_rows();
        let lead = rows.iter().position(|(id, _)| id == LEAD).unwrap();
        assert_eq!(rows[lead], (LEAD.into(), 0));
        assert_eq!(rows[lead + 1], (GUARDIAN.into(), 1));
        assert_eq!(rows.iter().filter(|(id, _)| id == GUARDIAN).count(), 1);
    }

    fn assert_guardian_collapsed(&self) {
        let rows = self.fixture_recent_rows();
        assert!(rows.iter().any(|(id, depth)| id == LEAD && *depth == 0));
        assert!(!rows.iter().any(|(id, _)| id == GUARDIAN));
    }

    fn after_list_frame(
        &self,
        window: &Window,
        cx: &Context<Self>,
        check: impl FnOnce(&mut Mobile, &mut Window, &mut Context<Mobile>) + 'static,
    ) {
        let entity = cx.weak_entity();
        window.on_next_frame(move |window, cx| {
            entity
                .upgrade()
                .unwrap()
                .update(cx, |app, cx| check(app, window, cx));
        });
    }

    fn check_project_scroll(
        &mut self,
        scope: Scope,
        list: ListState,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        BUILT.with(|built| built.set(Some((0, 0))));
        self.open_project_screen(PROJECT.into(), window, cx);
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
                        app.assert_guardian_collapsed();
                        app.toggle_recent_branch((scope.clone(), LEAD.into()), false, cx);
                        app.toggle_recent_branch((scope.clone(), "history-499".into()), false, cx);
                        app.after_list_frame(window, cx, move |app, window, cx| {
                            app.assert_guardian_expanded();
                            assert!(app.fixture_recent_rows().contains(&("history-500".into(), 1)));
                            eprintln!("OX Mobile nested Guardian review under its lead on Home, in search and in Project Hub");
                            app.check_hub_archive(scope, list, window, cx);
                        });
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
                eprintln!("OX Mobile verified Find and Project Hub navigation");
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
                    assert_eq!(app.tool_page.as_ref(), Some(&tool_key(500)));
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
