//! Signed phone + disposable host. Only the selected chat is seeded locally;
//! file contents, preview policy and both writes use the paired host transport.
use super::{Mobile, Screen};
use crate::{
    file_preview::LoadState,
    paired_terminal_smoke::{Config, report},
    remote::Session,
};
use gpui::{
    AnyElement, Context, IntoElement, ParentElement as _, PlatformInput, TouchEvent, TouchId,
    TouchPhase, Window, div,
};
use ox_desk_core::{
    actions::Action,
    host_protocol::{Cursor, ProjectEdit, Scope, ScopeState, Server, SessionView},
    links::LinkEvent,
    runtime::Route,
    store::{Profile, Store},
};
use serde::Deserialize;
use std::{cell::Cell, path::PathBuf, time::Duration};

#[derive(Deserialize)]
pub(crate) struct Fixture {
    project: PathBuf,
    path: PathBuf,
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Stage {
    Enable,
    Disable,
}
thread_local! { static TAP: Cell<Option<Stage>> = const { Cell::new(None) }; }

pub(super) fn tap_when_ready(control: impl IntoElement, stage: Stage, enabled: bool) -> AnyElement {
    if !enabled || TAP.get() != Some(stage) {
        return control.into_any_element();
    }
    div()
        .child(control)
        .on_children_prepainted(move |children, window, _| {
            let Some(bounds) = children.first() else {
                return;
            };
            let position = bounds.center();
            if !window.is_window_active()
                || !window.fully_visible_bounds().contains(&position)
                // Scrolled content also has bounds behind the bar below it,
                // where a touch reaches the bar.
                || !window.content_mask().bounds.contains(&position)
                || TAP.get() != Some(stage)
            {
                return;
            }
            TAP.set(None);
            window.on_next_frame(move |window, cx| {
                for phase in [TouchPhase::Started, TouchPhase::Ended] {
                    window.dispatch_event(
                        PlatformInput::Touch(TouchEvent {
                            id: TouchId(1),
                            position,
                            phase,
                            ..TouchEvent::default()
                        }),
                        cx,
                    );
                }
            });
        })
        .into_any_element()
}

impl Mobile {
    pub(crate) fn start_preview_smoke(
        &mut self,
        config: Config,
        fixture: Fixture,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let executor = cx.background_executor().clone();
        cx.spawn_in(window, async move |app, cx| {
            let folder = fixture.project.clone();
            let client = executor
                .spawn(async move {
                    let client = config.pair().expect("pair preview phone");
                    // Use the connected host. This fixture folder has no Git remote to discover.
                    let created = crate::remote::edit_project(client.clone(), ProjectEdit::Create {
                        name: "Preview".into(),
                        repository: Some("example/preview".into()),
                        folders: vec![folder.clone()],
                    }, None).expect("register preview project on the paired host");
                    assert!(created.projects.iter().any(|p| p.folders.contains(&folder)));
                    client
                })
                .await;
            app.update_in(cx, |app, window, cx| {
                app.abandon_host(window, cx);
                let scope = Scope {
                    project: fixture.project.clone(),
                    route: Route::CODEX_SUBSCRIPTION,
                };
                let mut store = Store::remote_client(
                    Profile {
                        project: scope.project.clone(),
                        route: scope.route.clone(),
                        provider: String::new(),
                    },
                    |_, _| Ok("preview-fixture".into()),
                );
                let thread = "preview-chat";
                store.apply(LinkEvent::Host(Box::new(Server::Snapshot {
                    cursor: Cursor {
                        epoch: "preview".into(),
                        seq: 1,
                    },
                    scopes: vec![ScopeState {
                        scope: scope.clone(),
                        connection: "ready".into(),
                        capabilities: vec![],
                        sessions: vec![SessionView {
                            id: thread.into(),
                            title: "Remote PNG".into(),
                            parent: None,
                            status: "idle".into(),
                            updated_at: 1,
                            capabilities: vec!["open".into()],
                            detail: serde_json::json!({"row": {"id":thread, "cwd":scope.project, "modelProvider":"", "name":"Remote PNG", "updatedAt":1}}),
                        }],
                        asks: vec![],
                        transcripts: Default::default(),
                        detail: serde_json::json!({"ready":true}),
                        synced: Default::default(),
                    }],
                })));
                store.dispatch(Action::SelectThread(thread.into())).unwrap();
                app.scope = Some(scope);
                app.session = Some(Session::scroll_fixture(store));
                app.origin = client.origin().into();
                app.pairing = Some("preview-fixture".into());
                app.client = Some(client);
                app.navigate(Screen::Conversation, window, cx);
                TAP.set(Some(Stage::Enable));
                app.activate_markdown_link(
                    fixture.path.to_str().unwrap(),
                    &fixture.project,
                    window,
                    cx,
                );
            })
            .unwrap();
            let (sheet_image, decoded_pixels) = loop {
                executor.timer(Duration::from_millis(100)).await;
                let image = app.update_in(cx, |app, _, cx| match app.file_preview.current().map(|file| &file.state) {
                    Some(LoadState::Image(image)) => {
                        assert!(app.cabinet.is_none(), "preview tap opened the arcade");
                        assert_eq!(image.dimensions, (120,80));
                        Some((image.image.downgrade(), std::sync::Arc::downgrade(image.image.read(cx))))
                    }
                    Some(LoadState::Error(message) | LoadState::OutsideWorkspace { error: Some(message) }) =>
                        panic!("preview phone: {message}"),
                    _ => None,
                }).unwrap();
                if let Some(image) = image { break image; }
            };
            assert!(
                TAP.get().is_none(),
                "the native enable button had to be tapped"
            );
            report("preview image");
            let proceed = crate::storage::path("terminal-smoke-input-0").unwrap();
            while !proceed.is_file() {
                executor.timer(Duration::from_millis(150)).await;
            }
            app.update_in(cx, |app, window, cx| {
                TAP.set(Some(Stage::Disable));
                app.navigate(Screen::Settings, window, cx);
            })
            .unwrap();
            loop {
                executor.timer(Duration::from_millis(100)).await;
                let disabled = app.update_in(cx, |app, _, cx| {
                    // The switch is below the first screenful. Bring it into
                    // view; it is tapped once a frame shows it. It cannot be
                    // tapped while its state loads, so do not scroll past it.
                    if TAP.get().is_some() && !app.preview_access.busy() {
                        app.scroll_settings_by(60., cx);
                    }
                    TAP.get().is_none() && !app.preview_access.busy() && app.preview_access.status.is_some_and(|state| !state.enabled())
                }).unwrap();
                if disabled { break }
            }
            assert!(sheet_image.upgrade().is_none(), "dismissed sheet still owns its image");
            assert!(decoded_pixels.upgrade().is_none(), "dismissed sheet still retains decoded pixels");
            report("preview disabled");
        })
        .detach();
    }
}
