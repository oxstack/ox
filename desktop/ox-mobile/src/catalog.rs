//! The live multi-project sessions screen.
//!
//! The catalog follows a host-wide `WatchCatalog` link and shows sessions from
//! every project. Opening a row only selects an existing session: the shared
//! per-project subscription and its `Store` selection do the rest.
use crate::{
    arcade::{self, Palette, Tone},
    catalog_rows::{self, Filter, Row, Sort},
    keyboard_on_tap,
    mobile::{Mobile, button, column, keyboard, scroll},
    remote::{self, CatalogEvent},
};
use gpui::{
    AppContext, Context, Entity, Focusable as _, IntoElement, ParentElement as _, Styled as _,
    Subscription, Task, Window, div, prelude::FluentBuilder, px, rgb,
};
use gpui_component::{
    ActiveTheme as _, Disableable as _, Selectable as _,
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
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ProjectStatus {
    NeedsApproval,
    Live,
    Idle,
}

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
    /// The chips this catalog was last left on. Both reset with the watch, so
    /// they describe only the list currently on screen.
    filter: Filter,
    sort: Sort,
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
            filter: Filter::All,
            sort: Sort::Recent,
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

    /// Number of non-archived live sessions currently waiting for operator approval.
    pub(crate) fn approval_count(&self) -> usize {
        self.waiting
            .iter()
            .map(|(scope, ids)| ids.iter().filter(|id| !self.archived_id(scope, id)).count())
            .sum()
    }

    /// Whether a catalog watch or startup handshake is currently active.
    pub(crate) fn is_active(&self) -> bool {
        self.watch.is_some() || self.startup.is_some()
    }

    /// Live status summary for a project directory across all its routes.
    pub(crate) fn project_status(&self, project: &std::path::Path) -> ProjectStatus {
        let mut live = false;
        for (scope, ids) in &self.waiting {
            if scope.project == project && ids.iter().any(|id| !self.archived_id(scope, id)) {
                return ProjectStatus::NeedsApproval;
            }
        }
        for (scope, sessions) in &self.sessions {
            if scope.project == project
                && sessions.iter().any(|(id, row)| {
                    !self.archived_id(scope, id) && Filter::Running.keeps(&row.status, false)
                })
            {
                live = true;
            }
        }
        if live {
            ProjectStatus::Live
        } else {
            ProjectStatus::Idle
        }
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
        self.filter = Filter::All;
        self.sort = Sort::Recent;
    }

    /// Choose a filter chip. The rows are derived on the next frame, so the
    /// signing and waiting facts behind them stay exactly as the host sent.
    fn set_filter(&mut self, filter: Filter) {
        self.filter = filter;
    }

    /// Choose the sort chip. `Recent` is the list's default order.
    fn set_sort(&mut self, sort: Sort) {
        self.sort = sort;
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
        self.startup = None;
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
        let palette = Palette::get(cx);
        let mut view = scroll("live-sessions").child(keyboard_on_tap(
            Input::new(&self.search),
            self.search.read(cx).focus_handle(cx),
        ));
        match &self.state {
            State::Loading => {
                return view
                    .child(
                        arcade::card(palette).child(
                            div()
                                .text_sm()
                                .text_color(rgb(palette.muted))
                                .child("Loading live sessions…"),
                        ),
                    )
                    .into_any_element();
            }
            State::UpdateHost => {
                view = view.child(arcade::banner(
                    palette,
                    Tone::Warning,
                    "HOST UPDATE",
                    "Update OX on the host to list sessions across projects.",
                    cx,
                ));
            }
            State::Disconnected(message) => {
                view = view.child(arcade::banner(
                    palette,
                    Tone::Error,
                    "DISCONNECTED",
                    format!("Live sessions are not updating. {message}"),
                    cx,
                ));
            }
            State::Ready => {
                let rows = self.rows(cx);
                // Keep the chips on screen while they are what empties the
                // list, so the user can switch back.
                if self.has_sessions() {
                    view = view.child(arcade::card(palette).child(self.controls(cx)));
                }
                if rows.is_empty() {
                    let searching = !self.search.read(cx).value().trim().is_empty();
                    view = view.child(
                        arcade::card(palette).child(
                            div()
                                .text_sm()
                                .text_color(rgb(palette.muted))
                                .child(catalog_rows::empty_message(self.filter, searching)),
                        ),
                    );
                } else {
                    view = view.child(arcade::section_rule(
                        palette,
                        format!("LIVE SESSIONS · {}", rows.len()),
                        cx,
                    ));
                    view = view.children(rows.into_iter().enumerate().map(|(index, row)| {
                        let scope = row.scope.clone();
                        let id = row.id.clone();
                        let kind = arcade::cartridge_for_route(&scope.route);
                        arcade::card(palette)
                            .child(
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .items_center()
                                    .justify_between()
                                    .gap(px(8.))
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .min_w_0()
                                            .gap(px(8.))
                                            .child(arcade::cartridge(palette, kind, true))
                                            .child(
                                                div()
                                                    .min_w_0()
                                                    .font_family(
                                                        cx.theme().mono_font_family.clone(),
                                                    )
                                                    .text_xs()
                                                    .truncate()
                                                    .text_color(rgb(palette.muted))
                                                    .child(format!(
                                                        "{} · {}",
                                                        row.project, row.route
                                                    )),
                                            ),
                                    )
                                    .when(row.waiting, |item| {
                                        item.child(arcade::status_pill(
                                            palette,
                                            Tone::Warning,
                                            "NEEDS APPROVAL",
                                            cx,
                                        ))
                                    }),
                            )
                            .child(
                                button(("catalog-session", index), row.title.clone())
                                    .disabled(self.pending.is_some())
                                    .on_click(cx.listener(move |app, _, window, cx| {
                                        app.open_catalog_row(scope.clone(), id.clone(), window, cx);
                                    })),
                            )
                    }));
                }
            }
        }
        if self.pending.is_some() {
            view = view.child(arcade::banner(
                palette,
                Tone::Accent,
                "OPENING",
                "Opening session…",
                cx,
            ));
        }
        if matches!(self.state, State::UpdateHost | State::Disconnected(_)) {
            view = view.child(
                arcade::primary_keycap(button("catalog-retry", "Retry"), palette)
                    .disabled(self.pending.is_some())
                    .on_click(cx.listener(|app, _, window, cx| app.retry_catalog(window, cx))),
            );
        }
        view.into_any_element()
    }

    /// Whether any scope lists a session this screen could draw, ignoring the
    /// search box and the filter.
    fn has_sessions(&self) -> bool {
        self.sessions
            .iter()
            .any(|(scope, sessions)| sessions.keys().any(|id| !self.archived_id(scope, id)))
    }

    /// The filter and sort chips. Both rows wrap, so a 320 px screen at the
    /// largest text size keeps every choice reachable instead of clipping one.
    fn controls(&self, cx: &mut Context<Mobile>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let pending = self.pending.is_some();
        let mut filters = div().flex().flex_wrap().gap_2();
        for (index, filter) in Filter::ALL.into_iter().enumerate() {
            let selected = self.filter == filter;
            filters = filters.child(
                button(("catalog-filter", index), filter.label())
                    .selected(selected)
                    .toggled(selected)
                    .accessibility_label(filter.accessibility_label())
                    .disabled(pending)
                    .on_click(cx.listener(move |app, _, _, cx| {
                        app.catalog.set_filter(filter);
                        cx.notify();
                    })),
            );
        }
        let mut sorts = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .child(div().text_xs().text_color(muted).child("Sort"));
        for (index, sort) in Sort::ALL.into_iter().enumerate() {
            let selected = self.sort == sort;
            sorts = sorts.child(
                button(("catalog-sort", index), sort.label())
                    .selected(selected)
                    .toggled(selected)
                    .accessibility_label(sort.accessibility_label())
                    .disabled(pending)
                    .on_click(cx.listener(move |app, _, _, cx| {
                        app.catalog.set_sort(sort);
                        cx.notify();
                    })),
            );
        }
        column().child(filters).child(sorts)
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
                let waiting = self
                    .waiting
                    .get(scope)
                    .is_some_and(|waiting| waiting.contains(id));
                rows.push(Row {
                    scope: scope.clone(),
                    id: id.clone(),
                    title,
                    project,
                    route: scope.route.label(),
                    status: session.status.clone(),
                    updated_at: session.updated_at,
                    waiting,
                });
            }
        }
        // The filter reads the same signed status and waiting set the row
        // draws, never anything this screen inferred.
        rows.retain(|row| self.filter.keeps(&row.status, row.waiting));
        catalog_rows::order(&mut rows, self.sort);
        rows
    }
}
