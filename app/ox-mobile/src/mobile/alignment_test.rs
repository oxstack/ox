//! Simulator fixtures for the real Home, All hosts and Activity lists and the Hosts
//! tab's host order editor, with screenshots captured by check-ios-launch.sh once both
//! short and long rows are on screen.
use super::{Mobile, Screen};
use gpui::{Context, Div, Window, px};
use ox_desk_core::{
    host_protocol::{Project, Scope, SessionView},
    runtime::Route,
};
use std::cell::Cell;

thread_local! {
    static LAST_FIXTURE_ROW: Cell<Option<usize>> = const { Cell::new(None) };
    static HOST_ORDER: Cell<bool> = const { Cell::new(false) };
    /// The fixture is taller than some simulators' list: it is ready once
    /// its last row or the viewport's bottom edge has been laid out.
    static UNTIL_FULL: Cell<bool> = const { Cell::new(false) };
}

pub(super) fn start(app: &mut Mobile, window: &mut Window, cx: &mut Context<Mobile>) -> bool {
    let Some(fixture) =
        std::env::args().find_map(|s| s.strip_prefix("--alignment=").map(str::to_owned))
    else {
        return false;
    };
    // `saved-home` is Home painted from the copy saved at the last visit,
    // while the host has not answered yet.
    // `all-hosts` is Home's All hosts scope across five paired hosts in a
    // saved order: the NEEDS YOU band, two host cards and three one-line
    // hosts (outdated, offline and quiet).
    // `all-hosts-search` searches them: a worker under its lead, and one
    // whose lead is on another host.
    // `hosts-reorder` is the Hosts tab with the host order editor open.
    let populated = matches!(
        fixture.as_str(),
        "home" | "saved-home" | "all-hosts" | "all-hosts-search" | "home-scene" | "host-workers"
    );
    let last = match fixture.as_str() {
        // Home includes a section heading before each group.
        "home" | "saved-home" => Some(5),
        // The band (title, two rows), n0rpan's card (header, two rows), the
        // outdated, offline and worker-only host lines, and Studio's card
        // (header, three rows).
        "all-hosts" => Some(13),
        // The note, n0rpan's header with a lead and its matching worker, the
        // hosts without a match, and Air's header, group heading and worker.
        "all-hosts-search" => Some(10),
        "home-scene" => Some(2),
        "host-workers" => Some(8),
        "empty-home" => Some(3),
        "activity" => Some(2),
        // Not a virtual list: the editor reports itself.
        "hosts-reorder" => None,
        _ => panic!("unknown alignment fixture {fixture}"),
    };
    app.screen = match fixture.as_str() {
        "activity" => Screen::Catalog,
        "hosts-reorder" => Screen::Hosts,
        _ => Screen::Projects,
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
            repo_actions: Vec::new(),
            worktree_hooks: None,
        }]
    } else {
        Vec::new()
    };
    app.directory.defined = Some(projects);
    let scope = Scope {
        project: "/work/notes".into(),
        route: Route::CODEX_SUBSCRIPTION,
    };
    // Two and three hours old, so rows show an age a user would see.
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_secs() as i64);
    let rows = ["Hello", "Review the alignment of the phone interface with a session title that extends beyond the entire width of the display"]
        .into_iter().enumerate().map(|(i, title)| SessionView {
            id: format!("alignment-{i}"),
            title: title.into(),
            parent: None,
            status: "idle".into(),
            updated_at: now - (2 + i as i64) * 3600,
            capabilities: Vec::new(),
            detail: serde_json::Value::Null,
        }).collect();
    app.catalog.receive_fixture_event(
        ox_desk_core::live_catalog::LiveCatalogEvent::Replace(scope, rows),
        cx,
    );
    if fixture == "home" {
        // Draw the same paired hosts and bottom tabs in both Home scopes.
        app.show_hosts_fixture();
        assert!(!app.all_hosts_selected());
        assert!(app.has_host_tab());
        assert_eq!(app.home_host_name(), "Studio");
    }
    if fixture == "saved-home" {
        app.show_fixture_saved_home(cx);
    }
    if matches!(
        fixture.as_str(),
        "all-hosts" | "all-hosts-search" | "home-scene" | "host-workers"
    ) {
        app.show_all_hosts_fixture(cx);
        assert!(app.all_hosts_selected());
        assert!(app.has_host_tab());
        assert_eq!(app.home_host_name(), "Studio");
        if fixture == "home-scene" {
            app.toggle_home_scene(cx);
            assert!(app.overview.prefs.scene());
        }
        if fixture == "host-workers" {
            app.expand_fixture_workers();
        }
        if fixture == "all-hosts-search" {
            app.catalog.set_search("test".into(), window, cx);
        }
        UNTIL_FULL.set(true);
    }
    if fixture == "hosts-reorder" {
        app.show_hosts_fixture();
        app.overview.reorder = Some(Screen::Hosts);
        HOST_ORDER.set(true);
    }
    LAST_FIXTURE_ROW.set(last);
    true
}

/// The host order editor in the `hosts-reorder` fixture: report once it is
/// laid out, so the launch check can capture it.
pub(super) fn observe_host_order(editor: Div) -> Div {
    if !HOST_ORDER.get() {
        return editor;
    }
    editor.on_children_prepainted(|children, _, _| {
        if children.len() >= 2 && HOST_ORDER.replace(false) {
            eprintln!("OX Mobile host order editor laid out");
        }
    })
}

/// Both halves of New thread touch. New project shares its baseline unless
/// larger text moves the whole button to a second line.
pub(super) fn observe_launch_row(row: Div, split: bool) -> Div {
    if LAST_FIXTURE_ROW.get().is_none() {
        return row;
    }
    row.on_children_prepainted(move |children, _, _| {
        let [left, right] = children.as_slice() else {
            panic!("expected two launch controls, got {children:?}");
        };
        for child in &children {
            assert!(child.size.width >= px(crate::arcade::TOUCH_TARGET));
            assert!(child.size.height >= px(crate::arcade::PRIMARY_HEIGHT));
        }
        if split || right.top() < left.bottom() {
            assert!((left.top() - right.top()).abs() <= px(1.));
            assert!((left.bottom() - right.bottom()).abs() <= px(1.));
            assert!(right.left() >= left.right() - px(1.));
            if split {
                assert!((right.left() - left.right()).abs() <= px(1.));
            }
        } else {
            assert!((left.left() - right.left()).abs() <= px(1.));
        }
    })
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
        // Rows are laid out top to bottom, and each one is checked above,
        // so once a row reaches the viewport's bottom edge every row on
        // screen has been checked.
        let full = UNTIL_FULL.get() && child.bottom() >= viewport.bottom() - px(1.);
        if (index == last || full) && LAST_FIXTURE_ROW.take().is_some() {
            eprintln!("OX Mobile list rows align with the viewport");
        }
    })
}
