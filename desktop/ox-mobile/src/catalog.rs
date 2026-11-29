//! The live multi-project sessions screen.
//!
//! The catalog follows a host-wide `WatchCatalog` link and shows sessions from
//! every project. Opening a row only selects an existing session: the shared
//! per-project subscription and its `Store` selection do the rest.
use crate::{
    keyboard_on_tap,
    mobile::{Mobile, button, keyboard, scroll},
    remote::{self, CatalogEvent},
};
use gpui::{
    AppContext, Context, Entity, Focusable as _, IntoElement, ParentElement as _, Styled as _,
    Subscription, Task, Window, div, prelude::FluentBuilder,
};
use gpui_component::{
    ActiveTheme as _, Disableable as _,
    input::{Input, InputState},
};
use ox_desk_core::{
    host_protocol::{Scope, SessionView},
    live_catalog::LiveCatalogEvent,
};
use ox_host_web::client::PairedClient;
use std::{
    collections::{HashMap, HashSet},
    io,
};

/// A row the user asked to open. `token` ties the request to one catalog
/// session, so a completion from a screen or pairing that has since changed is
/// discarded instead of navigating.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct PendingOpen {
    pub(crate) scope: Scope,
    pub(crate) thread: String,
    pub(crate) origin: String,
    pub(crate) token: u64,
}

pub(crate) struct Catalog {
    token: u64,
    state: State,
    sessions: HashMap<Scope, HashMap<String, SessionView>>,
    archived: HashMap<Scope, HashSet<String>>,
    waiting: HashMap<Scope, HashSet<String>>,
    search: Entity<InputState>,
    watch: Option<remote::CatalogWatch>,
    startup: Option<Task<()>>,
    pending: Option<PendingOpen>,
    _search: Subscription,
}

enum State {
    Loading,
    Ready,
    Disconnected(String),
    UpdateHost,
}

impl Catalog {
    pub(crate) fn new(window: &mut Window, cx: &mut Context<Mobile>) -> Self {
        let search =
            cx.new(|cx| InputState::new(window, cx).placeholder("Search by title or project"));
        let subscription = cx.subscribe_in(&search, window, |_, _, event, _, cx| {
            keyboard(event);
            cx.notify();
        });
        Self {
            token: 0,
            state: State::Loading,
            sessions: HashMap::new(),
            archived: HashMap::new(),
            waiting: HashMap::new(),
            search,
            watch: None,
            startup: None,
            pending: None,
            _search: subscription,
        }
    }

    pub(crate) fn pending(&self) -> Option<&PendingOpen> {
        self.pending.as_ref()
    }

    pub(crate) fn begin_open(&mut self, scope: Scope, thread: String, origin: String) {
        self.pending = Some(PendingOpen {
            scope,
            thread,
            origin,
            token: self.token,
        });
    }

    pub(crate) fn clear_pending(&mut self) {
        self.pending = None;
    }

    pub(crate) fn row_exists(&self, scope: &Scope, id: &str) -> bool {
        matches!(self.state, State::Ready)
            && !self.archived_id(scope, id)
            && self
                .sessions
                .get(scope)
                .is_some_and(|sessions| sessions.contains_key(id))
    }

    fn archived_id(&self, scope: &Scope, id: &str) -> bool {
        self.archived
            .get(scope)
            .is_some_and(|archived| archived.contains(id))
    }

    /// Start a fresh watch, replacing any earlier one. The token makes every
    /// completion from the earlier watch stale.
    pub(crate) fn start(
        &mut self,
        client: PairedClient,
        window: &mut Window,
        cx: &mut Context<Mobile>,
    ) {
        self.stop();
        self.state = State::Loading;
        self.search
            .update(cx, |input, cx| input.set_value("", window, cx));
        let token = self.token;
        let task = cx.background_spawn(async move { remote::watch_catalog(client) });
        self.startup = Some(cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |app, window, cx| {
                app.catalog.started(token, result, window, cx);
            });
        }));
    }

    /// Stop following the catalog and close its link.
    pub(crate) fn stop(&mut self) {
        self.token = self.token.wrapping_add(1);
        let _ = self.startup.take();
        let _ = self.watch.take();
        self.pending = None;
        self.state = State::Loading;
        self.sessions.clear();
        self.archived.clear();
        self.waiting.clear();
    }

    fn started(
        &mut self,
        token: u64,
        result: io::Result<remote::CatalogWatch>,
        window: &mut Window,
        cx: &mut Context<Mobile>,
    ) {
        if token != self.token {
            return;
        }
        let watch = match result {
            Ok(watch) => watch,
            Err(error) => {
                self.state = if error.kind() == io::ErrorKind::Unsupported {
                    State::UpdateHost
                } else {
                    State::Disconnected(error.to_string())
                };
                cx.notify();
                return;
            }
        };
        let incoming = watch.events();
        self.watch = Some(watch);
        // Detach so that selecting a row, which stops the catalog from inside
        // this task's update, does not cancel the task that is running.
        cx.spawn_in(window, async move |this, cx| {
            while let Ok(first) = incoming.recv_async().await {
                let mut batch = vec![first];
                batch.extend(incoming.try_iter().take(255));
                if this
                    .update_in(cx, |app, _, cx| app.catalog.receive(token, batch, cx))
                    .is_err()
                {
                    break;
                }
            }
            let _ = this.update_in(cx, |app, _, cx| app.catalog.ended(token, cx));
        })
        .detach();
        cx.notify();
    }

    fn receive(&mut self, token: u64, batch: Vec<CatalogEvent>, cx: &mut Context<Mobile>) {
        if token != self.token {
            return;
        }
        for event in batch {
            match event {
                CatalogEvent::Disconnected(message) => {
                    let _ = self.watch.take();
                    self.state = State::Disconnected(message);
                }
                CatalogEvent::Live(event) => self.apply(*event),
            }
        }
        if matches!(self.state, State::Loading) {
            self.state = State::Ready;
        }
        cx.notify();
    }

    fn ended(&mut self, token: u64, cx: &mut Context<Mobile>) {
        if token == self.token && matches!(self.state, State::Loading | State::Ready) {
            let _ = self.watch.take();
            self.state = State::Disconnected("The host stopped sending live sessions.".into());
        }
        cx.notify();
    }

    fn apply(&mut self, event: LiveCatalogEvent) {
        match event {
            LiveCatalogEvent::Reset => {
                self.sessions.clear();
                self.archived.clear();
                self.waiting.clear();
            }
            LiveCatalogEvent::Archived(scope, ids) => {
                self.archived.insert(scope, ids);
            }
            LiveCatalogEvent::Waiting(scope, ids) => {
                self.waiting.insert(scope, ids);
            }
            LiveCatalogEvent::Replace(scope, rows) => {
                self.sessions.insert(
                    scope,
                    rows.into_iter().map(|row| (row.id.clone(), row)).collect(),
                );
            }
            LiveCatalogEvent::Update(scope, row) => {
                self.sessions
                    .entry(scope)
                    .or_default()
                    .insert(row.id.clone(), row);
            }
            // The screen lists sessions; a draft approval has no thread to open.
            LiveCatalogEvent::DraftWaiting(..) => {}
            LiveCatalogEvent::Notice(_) => {}
        }
    }

    pub(crate) fn screen(&self, cx: &mut Context<Mobile>) -> impl IntoElement {
        let mut view = scroll("live-sessions").child(keyboard_on_tap(
            Input::new(&self.search),
            self.search.read(cx).focus_handle(cx),
        ));
        match &self.state {
            State::Loading => {
                return view
                    .child(div().text_sm().child("Loading live sessions…"))
                    .into_any_element();
            }
            State::UpdateHost => {
                view = view.child(
                    div()
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                        .child("Update OX on the host to list sessions across projects."),
                );
            }
            State::Disconnected(message) => {
                view = view
                    .child(div().text_sm().child("Live sessions are not updating."))
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(message.clone()),
                    );
            }
            State::Ready => {
                let rows = self.rows(cx);
                if rows.is_empty() {
                    let searching = !self.search.read(cx).value().trim().is_empty();
                    view = view.child(
                        div()
                            .text_sm()
                            .text_color(cx.theme().muted_foreground)
                            .child(if searching {
                                "No sessions match this search."
                            } else {
                                "No live sessions right now. Start one from a project."
                            }),
                    );
                } else {
                    view = view.child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(format!(
                                "{} live session{}",
                                rows.len(),
                                if rows.len() == 1 { "" } else { "s" }
                            )),
                    );
                    view = view.children(rows.into_iter().enumerate().map(|(index, row)| {
                        let scope = row.scope.clone();
                        let id = row.id.clone();
                        div()
                            .p_2()
                            .rounded_md()
                            .bg(cx.theme().secondary)
                            .child(
                                button(("catalog-session", index), row.title.clone())
                                    .disabled(self.pending.is_some())
                                    .on_click(cx.listener(move |app, _, window, cx| {
                                        app.open_catalog_row(scope.clone(), id.clone(), window, cx);
                                    })),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .truncate()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(format!("{} · {}", row.project, row.route)),
                            )
                            .when(row.waiting, |row| {
                                row.child(
                                    div()
                                        .text_xs()
                                        .font_weight(gpui::FontWeight::SEMIBOLD)
                                        .child("Needs approval"),
                                )
                            })
                    }));
                }
            }
        }
        if self.pending.is_some() {
            view = view.child(div().text_sm().child("Opening session…"));
        }
        if matches!(self.state, State::UpdateHost | State::Disconnected(_)) {
            view = view.child(
                button("catalog-retry", "Retry")
                    .disabled(self.pending.is_some())
                    .on_click(cx.listener(|app, _, window, cx| app.retry_catalog(window, cx))),
            );
        }
        view.into_any_element()
    }

    fn rows(&self, cx: &mut Context<Mobile>) -> Vec<Row> {
        let needle = self.search.read(cx).value().trim().to_lowercase();
        let mut rows = Vec::new();
        for (scope, sessions) in &self.sessions {
            for (id, session) in sessions {
                if self.archived_id(scope, id) {
                    continue;
                }
                let project_path = scope.project.display().to_string();
                let title = if session.title.is_empty() {
                    id.clone()
                } else {
                    session.title.clone()
                };
                if !needle.is_empty()
                    && !title.to_lowercase().contains(&needle)
                    && !project_path.to_lowercase().contains(&needle)
                {
                    continue;
                }
                let project = scope
                    .project
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or(project_path);
                rows.push(Row {
                    scope: scope.clone(),
                    id: id.clone(),
                    title,
                    project,
                    route: scope.route.label(),
                    updated_at: session.updated_at,
                    waiting: self
                        .waiting
                        .get(scope)
                        .is_some_and(|waiting| waiting.contains(id)),
                });
            }
        }
        rows.sort_by(|a, b| {
            b.updated_at
                .cmp(&a.updated_at)
                .then_with(|| a.title.cmp(&b.title))
                .then_with(|| a.id.cmp(&b.id))
        });
        rows
    }
}

struct Row {
    scope: Scope,
    id: String,
    title: String,
    project: String,
    route: String,
    updated_at: i64,
    waiting: bool,
}
