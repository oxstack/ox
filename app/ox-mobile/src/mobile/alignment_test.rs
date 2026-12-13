//! Simulator fixtures for the real Home, All hosts and Activity lists, with screenshots
//! captured by check-ios-launch.sh once both short and long rows are on screen.
use super::{Mobile, Screen};
use gpui::{Context, Div, px};
use ox_desk_core::{
    host_protocol::{Project, Scope, SessionView},
    runtime::Route,
};
use std::cell::Cell;

thread_local! {
    static LAST_FIXTURE_ROW: Cell<Option<usize>> = const { Cell::new(None) };
}

pub(super) fn start(app: &mut Mobile, cx: &mut Context<Mobile>) -> bool {
    let Some(fixture) =
        std::env::args().find_map(|s| s.strip_prefix("--alignment=").map(str::to_owned))
    else {
        return false;
    };
    // `saved-home` is Home painted from the copy saved at the last visit,
    // while the host has not answered yet.
    // `all-hosts` is Home's All hosts scope across four paired hosts: one
    // waiting, one saved while offline and one with nothing to show.
    let populated = matches!(
        fixture.as_str(),
        "home" | "saved-home" | "all-hosts" | "home-scene"
    );
    let last = match fixture.as_str() {
        // Home includes a section heading before each group.
        "home" | "saved-home" => 5,
        // The band, a host header and that host's three threads.
        "all-hosts" => 6,
        // The expanded postcard shares the header with the launch controls.
        // Check through the first waiting thread below that header.
        "home-scene" => 2,
        "empty-home" => 3,
        "activity" => 2,
        _ => panic!("unknown alignment fixture {fixture}"),
    };
    app.screen = if fixture == "activity" {
        Screen::Catalog
    } else {
        Screen::Projects
    };
    app.directory.support.projects = true;
    app.directory.support.scratch = true;
    app.directory.routines = true;
    app.directory.host_name = Some("Studio".into());
    let projects = if populated {
        vec![Project {
            id: "ox".into(),
            name: "OX".into(),
            repository: Some("github.com/oxstack/ox".into()),
            repository_id: None,
            folders: vec!["/work/ox".into()],
            pinned_at: None,
            workers: None,
            new_session: None,
            yolo_grant_folders: Vec::new(),
        }]
    } else {
        Vec::new()
    };
    app.directory.defined = Some(projects);
    let scope = Scope {
        project: "/work/notes".into(),
        route: Route::CODEX_SUBSCRIPTION,
    };
    let rows = ["Hello", "Review the alignment of the phone interface with a session title that extends beyond the entire width of the display"]
        .into_iter().enumerate().map(|(i, title)| SessionView {
            id: format!("alignment-{i}"),
            title: title.into(),
            parent: None,
            status: "idle".into(),
            updated_at: 2 - i as i64,
            capabilities: Vec::new(),
            detail: serde_json::Value::Null,
        }).collect();
    app.catalog.receive_fixture_event(
        ox_desk_core::live_catalog::LiveCatalogEvent::Replace(scope, rows),
        cx,
    );
    if fixture == "saved-home" {
        app.show_fixture_saved_home(cx);
    }
    if matches!(fixture.as_str(), "all-hosts" | "home-scene") {
        app.show_all_hosts_fixture(cx);
        if fixture == "home-scene" {
            app.toggle_home_scene(cx);
            assert!(app.overview.prefs.scene());
        }
    }
    LAST_FIXTURE_ROW.set(Some(last));
    true
}

pub(super) fn observe(index: usize, row: Div) -> Div {
    let Some(last) = LAST_FIXTURE_ROW.get() else {
        return row;
    };
    row.on_children_prepainted(move |children, window, _| {
        // GPUI clips each list item to the viewport. Measure the rendered
        // child itself: ListState::bounds_for_item already reports that clip.
        let viewport = window.content_mask().bounds;
        let child = children[0];
        assert!(
            (child.left() - viewport.left()).abs() <= px(1.)
                && (child.right() - viewport.right()).abs() <= px(1.),
            "row {index} occupies {child:?} inside {viewport:?}"
        );
        if index == last && LAST_FIXTURE_ROW.take().is_some() {
            eprintln!("OX Mobile list rows align with the viewport");
        }
    })
}
