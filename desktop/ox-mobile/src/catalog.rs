//! The live multi-project sessions screen.
//!
//! The catalog follows a host-wide `WatchCatalog` link and shows sessions from
//! every project. Opening a row only selects an existing session: the shared
//! per-project subscription and its `Store` selection do the rest.
use crate::{
    arcade::{self, Palette, Tone},
    catalog_rows::{self, Filter, Row, Sort},
    keyboard_on_tap,
    mobile::{
        Mobile, button, column, keyboard,
        scroll_rows::{ScrollRows, mobile_list},
    },
    remote::{self, CatalogEvent},
};
use gpui::{
    App, AppContext, Context, Entity, Focusable as _, InteractiveElement as _, IntoElement,
    ParentElement as _, StatefulInteractiveElement as _, Styled as _, Subscription, Task, Window,
    div, prelude::FluentBuilder, px, rgb,
};
use gpui_component::{
    ActiveTheme as _, Disableable as _, Selectable as _,
    input::{Input, InputState},
};
use ox_desk_core::{
    host_protocol::{Project, Scope, SessionView},
    live_catalog::LiveCatalogEvent,
};
use ox_host_web::client::PairedClient;
use std::{
    collections::{HashMap, HashSet},
    io,
};

pub(crate) use crate::defined_projects::Status as ProjectStatus;

/// The screen a catalog row was opened from. The pending open is only claimed
/// by that screen, so Home, Activity and a Project Hub can each open a thread
/// without one path's check rejecting another's result.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OpenOrigin {
    /// Home's recent unassigned threads.
    Home,
    /// The Activity tab's live catalog.
    Activity,
    /// One defined project's hub.
    Project,
}

/// A row the user asked to open. `token` ties the request to one catalog
/// session, so a completion from a screen or pairing that has since changed is
/// discarded instead of navigating.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct PendingOpen {
    pub(crate) scope: Scope,
    pub(crate) thread: String,
    pub(crate) origin: String,
    pub(crate) token: u64,
    /// The screen that asked for this open.
    pub(crate) from: OpenOrigin,
    /// The live list had the row when it was opened, so it must still have it.
    pub(crate) live: bool,
}

pub(crate) struct Catalog {
    token: u64,
    data_revision: u64,
    state: State,
    sessions: HashMap<Scope, HashMap<String, SessionView>>,
    archived: HashMap<Scope, HashSet<String>>,
    waiting: HashMap<Scope, HashSet<String>>,
    /// The chips this catalog was last left on. Both reset with the watch, so
    /// they describe only the list currently on screen.
    filter: Filter,
    sort: Sort,
    search: Entity<InputState>,
    scrolling: ScrollRows<(Scope, String)>,
    display_rows: Vec<Row>,
    rows_dirty: bool,
    has_sessions: bool,
    approval_count: usize,
    pinned_projects: Vec<(Project, ProjectStatus)>,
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
        let subscription = cx.subscribe_in(&search, window, |app, _, event, _, cx| {
            keyboard(event);
            if matches!(event, gpui_component::input::InputEvent::Change) {
                app.catalog.reset_query();
            }
            cx.notify();
        });
        Self {
            token: 0,
            data_revision: 0,
            state: State::Loading,
            sessions: HashMap::new(),
            archived: HashMap::new(),
            waiting: HashMap::new(),
            filter: Filter::All,
            sort: Sort::Recent,
            scrolling: ScrollRows::new(Some(search.read(cx).focus_handle(cx))),
            display_rows: Vec::new(),
            rows_dirty: true,
            has_sessions: false,
            approval_count: 0,
            pinned_projects: Vec::new(),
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

    pub(crate) fn begin_open(
        &mut self,
        scope: Scope,
        thread: String,
        origin: String,
        from: OpenOrigin,
        live: bool,
    ) {
        self.pending = Some(PendingOpen {
            scope,
            thread,
            origin,
            token: self.token,
            from,
            live,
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
        self.approval_count
    }

    /// How many rows this catalog's own "Needs approval" filter would draw
    /// right now. Home's shortcut is shown only while this is non-zero, so a
    /// loading, disconnected, archived or no-longer-listed row never leaves a
    /// stale shortcut behind.
    pub(crate) fn visible_waiting_count(&self) -> usize {
        if !matches!(self.state, State::Ready) {
            return 0;
        }
        self.waiting
            .iter()
            .map(|(scope, ids)| {
                catalog_rows::visible_waiting(
                    ids.iter().map(String::as_str),
                    |id| {
                        self.sessions
                            .get(scope)
                            .is_some_and(|sessions| sessions.contains_key(id))
                    },
                    |id| self.archived_id(scope, id),
                )
            })
            .sum()
    }

    fn count_approvals(&self) -> usize {
        self.waiting
            .iter()
            .map(|(scope, ids)| ids.iter().filter(|id| !self.archived_id(scope, id)).count())
            .sum()
    }

    /// Whether a catalog watch or startup handshake is currently active.
    pub(crate) fn is_active(&self) -> bool {
        self.watch.is_some() || self.startup.is_some()
    }

    /// The live status of every scope the catalog lists, for a defined project
    /// to aggregate over the folders it owns.
    pub(crate) fn scope_statuses(&self) -> Vec<(&std::path::Path, ProjectStatus)> {
        let mut out = Vec::new();
        for (scope, ids) in &self.waiting {
            if ids.iter().any(|id| !self.archived_id(scope, id)) {
                out.push((scope.project.as_path(), ProjectStatus::NeedsApproval));
            }
        }
        for (scope, sessions) in &self.sessions {
            if sessions.iter().any(|(id, row)| {
                !self.archived_id(scope, id) && Filter::Running.keeps(&row.status, false)
            }) {
                out.push((scope.project.as_path(), ProjectStatus::Live));
            }
        }
        out
    }

    /// Every non-archived live session, for Home's recent unassigned threads.
    pub(crate) fn recent(&self) -> Vec<crate::defined_projects::Recent> {
        let mut out = Vec::new();
        for (scope, sessions) in &self.sessions {
            for (id, row) in sessions {
                if self.archived_id(scope, id) {
                    continue;
                }
                let waiting = self
                    .waiting
                    .get(scope)
                    .is_some_and(|waiting| waiting.contains(id));
                out.push(crate::defined_projects::Recent {
                    scope: scope.clone(),
                    id: id.clone(),
                    title: if row.title.is_empty() {
                        id.clone()
                    } else {
                        row.title.clone()
                    },
                    updated_at: row.updated_at,
                    status: crate::defined_projects::session_status(&row.status, waiting),
                    live: true,
                });
            }
        }
        out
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
        let executor = cx.background_executor().clone();
        let task = cx.background_spawn(async move {
            remote::read_with_retry(executor, || remote::watch_catalog(client.clone())).await
        });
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
        self.data_revision = self.data_revision.wrapping_add(1);
        self.sessions.clear();
        self.archived.clear();
        self.waiting.clear();
        self.approval_count = 0;
        self.filter = Filter::All;
        self.sort = Sort::Recent;
        self.display_rows.clear();
        self.scrolling.replace(Vec::new());
        self.reset_query();
    }

    pub(crate) fn data_revision(&self) -> u64 {
        self.data_revision
    }

    pub(crate) fn invalidate_rows(&mut self) {
        self.rows_dirty = true;
    }

    fn reset_query(&mut self) {
        self.invalidate_rows();
        self.scrolling.scroll_to_start();
    }

    /// Choose a filter chip. The rows are derived on the next frame, so the
    /// signing and waiting facts behind them stay exactly as the host sent.
    fn set_filter(&mut self, filter: Filter) {
        if self.filter != filter {
            self.filter = filter;
            self.reset_query();
        }
    }

    /// Home's "N conversations need you": show the existing Needs approval
    /// filter on this list. Only the old search is cleared; the sort and the
    /// running watch stay exactly as they were.
    pub(crate) fn show_needs_approval(&mut self, window: &mut Window, cx: &mut Context<Mobile>) {
        // A changed chip already resets the derived rows; otherwise the
        // cleared search needs the one reset. Never both.
        let changed = self.filter != Filter::NeedsApproval;
        self.set_filter(Filter::NeedsApproval);
        self.search
            .update(cx, |input, cx| input.set_value("", window, cx));
        if !changed {
            self.reset_query();
        }
    }

    /// Choose the sort chip. `Recent` is the list's default order.
    fn set_sort(&mut self, sort: Sort) {
        if self.sort != sort {
            self.sort = sort;
            self.reset_query();
        }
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
        self.data_revision = self.data_revision.wrapping_add(1);
        self.invalidate_rows();
        for event in batch {
            match event {
                CatalogEvent::Disconnected(message) => {
                    let _ = self.watch.take();
                    self.state = State::Disconnected(message);
                }
                CatalogEvent::Live(event) => self.apply(*event),
            }
        }
        self.approval_count = self.count_approvals();
        if matches!(self.state, State::Loading) {
            self.state = State::Ready;
        }
        cx.notify();
    }

    #[cfg(all(target_os = "ios", target_abi = "sim"))]
    pub(crate) fn seed_alignment_rows(
        &mut self,
        scope: Scope,
        rows: Vec<SessionView>,
        cx: &mut Context<Mobile>,
    ) {
        self.receive(
            self.token,
            vec![CatalogEvent::Live(Box::new(LiveCatalogEvent::Replace(
                scope, rows,
            )))],
            cx,
        );
    }

    fn ended(&mut self, token: u64, cx: &mut Context<Mobile>) {
        if token == self.token && matches!(self.state, State::Loading | State::Ready) {
            let _ = self.watch.take();
            self.state = State::Disconnected("The host stopped sending active sessions.".into());
            self.invalidate_rows();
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

    pub(crate) fn screen(
        &mut self,
        projects: Option<&[Project]>,
        cx: &Context<Mobile>,
    ) -> impl IntoElement {
        if self.rows_dirty {
            let projects = projects.unwrap_or_default();
            let statuses = self.scope_statuses();
            self.pinned_projects = crate::defined_projects::sections(projects)
                .pinned
                .into_iter()
                .map(|project| {
                    (
                        project.clone(),
                        crate::defined_projects::status(
                            projects,
                            &project.id,
                            statuses.iter().copied(),
                        ),
                    )
                })
                .collect();
            self.display_rows = if matches!(self.state, State::Ready) {
                self.rows(projects, cx)
            } else {
                Vec::new()
            };
            self.has_sessions = self.has_sessions();
            self.scrolling.replace(
                self.display_rows
                    .iter()
                    .map(|row| (row.scope.clone(), row.id.clone()))
                    .collect(),
            );
            self.rows_dirty = false;
        }
        let view = cx.weak_entity();
        mobile_list(self.scrolling.list.clone(), move |index, window, cx| {
            let Some(entity) = view.upgrade() else {
                return div().into_any_element();
            };
            let app = entity.read(cx);
            let catalog = &app.catalog;
            if index == 0 {
                catalog.header(&entity, window, cx)
            } else if let Some(row) = catalog.display_rows.get(index - 1) {
                catalog
                    .session_row(index, row, &entity, window, cx)
                    .into_any_element()
            } else {
                catalog.footer(&entity, window, cx)
            }
        })
    }

    fn header(&self, entity: &Entity<Mobile>, window: &Window, cx: &App) -> gpui::AnyElement {
        let palette = Palette::get(cx);
        let mut view = column().pb_2();
        if !self.pinned_projects.is_empty() {
            let mut strip = div().flex().flex_wrap().gap_2();
            for (index, (project, status)) in self.pinned_projects.iter().enumerate() {
                let status = *status;
                let id = project.id.clone();
                let active_bg = arcade::pressed_card_bg(palette);
                strip = strip.child(
                    arcade::card(palette)
                        .id(("pinned-project", index))
                        .min_h(px(arcade::TOUCH_TARGET))
                        .min_w(px(120.))
                        .flex_1()
                        .py(px(8.))
                        .px(px(12.))
                        .gap(px(4.))
                        .border_color(rgb(status_border(palette, status)))
                        .active(move |style| {
                            style.bg(rgb(active_bg)).border_color(rgb(palette.accent))
                        })
                        .on_click(window.listener_for(entity, move |app, _, window, cx| {
                            arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                            app.open_defined_project(id.clone(), window, cx);
                        }))
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(rgb(palette.fg))
                                .child(project.name.clone()),
                        )
                        .when_some(status_badge(status), |card, (tone, text)| {
                            card.child(arcade::status_pill(palette, tone, text, cx))
                        }),
                );
            }
            view = view
                .child(arcade::section_rule(palette, "PINNED", cx))
                .child(strip);
        }
        let has_query = !self.search.read(cx).value().is_empty();
        view = view.child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(div().flex_1().min_w_0().child(keyboard_on_tap(
                    Input::new(&self.search),
                    self.search.read(cx).focus_handle(cx),
                )))
                .when(has_query, |row| {
                    row.child(button("catalog-clear-search", "Clear").on_click(
                        window.listener_for(entity, |app, _, window, cx| {
                            arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                            app.catalog
                                .search
                                .update(cx, |input, cx| input.set_value("", window, cx));
                            app.catalog.reset_query();
                            cx.notify();
                        }),
                    ))
                }),
        );
        match &self.state {
            State::Loading => {
                return view
                    .child(arcade::banner(
                        palette,
                        Tone::Accent,
                        "LOADING",
                        "Loading active sessions…",
                        cx,
                    ))
                    .into_any_element();
            }
            State::UpdateHost => {
                view = view.child(arcade::banner(
                    palette,
                    Tone::Warning,
                    "HOST UPDATE",
                    "Update OX on the host to list active sessions across projects.",
                    cx,
                ));
            }
            State::Disconnected(message) => {
                view = view.child(arcade::banner(
                    palette,
                    Tone::Error,
                    "DISCONNECTED",
                    format!("Active sessions are not updating. {message}"),
                    cx,
                ));
            }
            State::Ready => {
                let rows = &self.display_rows;
                // Keep the chips on screen while they are what empties the
                // list, so the user can switch back.
                if self.has_sessions {
                    view =
                        view.child(arcade::card(palette).child(self.controls(entity, window, cx)));
                }
                if rows.is_empty() {
                    let searching = !self.search.read(cx).value().trim().is_empty();
                    let filtered = self.filter != Filter::All || searching;
                    view = view.child(
                        arcade::card(palette)
                            .items_center()
                            .py(px(16.))
                            .when(!filtered, |card| card.child(arcade::ox(palette, 0, 2.)))
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(rgb(palette.muted))
                                    .child(catalog_rows::empty_message(self.filter, searching)),
                            )
                            .when(filtered, |card| {
                                card.child(
                                    button("catalog-reset-filters", "Reset filters").on_click(
                                        window.listener_for(entity, |app, _, window, cx| {
                                            arcade::haptics::trigger(
                                                arcade::haptics::Haptic::Light,
                                            );
                                            app.catalog.set_filter(Filter::All);
                                            app.catalog.search.update(cx, |input, cx| {
                                                input.set_value("", window, cx)
                                            });
                                            app.catalog.reset_query();
                                            cx.notify();
                                        }),
                                    ),
                                )
                            }),
                    );
                } else {
                    view = view.child(arcade::section_rule(
                        palette,
                        format!("ACTIVE SESSIONS · {}", rows.len()),
                        cx,
                    ));
                }
            }
        }
        view.into_any_element()
    }

    fn session_row(
        &self,
        index: usize,
        row: &Row,
        entity: &Entity<Mobile>,
        window: &Window,
        cx: &App,
    ) -> impl IntoElement {
        let palette = Palette::get(cx);
        let scope = row.scope.clone();
        let id = row.id.clone();
        let kind = arcade::cartridge_for_route(&scope.route);
        let disabled = self.pending.is_some();
        let live = !row.waiting && row.status == "running";
        let border = if row.waiting {
            palette.warning
        } else if live {
            palette.success
        } else {
            palette.line
        };
        column().pb_2().child(
            arcade::tappable_card(("catalog-session", index), palette, false)
                .border_color(rgb(border))
                .on_click(window.listener_for(entity, move |app, _, window, cx| {
                    if !disabled {
                        arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                        app.open_catalog_row(scope.clone(), id.clone(), window, cx);
                    }
                }))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .min_w_0()
                        .child(arcade::cartridge(palette, kind, true))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(rgb(palette.fg))
                                .child(row.title.clone()),
                        )
                        .when(row.waiting, |item| {
                            item.child(arcade::status_pill(palette, Tone::Warning, "NEEDS YOU", cx))
                        })
                        .when(live, |item| {
                            item.child(arcade::status_pill(palette, Tone::Success, "LIVE", cx))
                        })
                        .child(
                            div()
                                .flex_shrink_0()
                                .font_family(cx.theme().mono_font_family.clone())
                                .text_sm()
                                .text_color(rgb(palette.muted))
                                .child("›"),
                        ),
                )
                .child(
                    div()
                        .pl(px(22.))
                        .min_w_0()
                        .font_family(cx.theme().mono_font_family.clone())
                        .text_xs()
                        .truncate()
                        .text_color(rgb(palette.muted))
                        .child(format!("{} · {}", row.project, row.route)),
                ),
        )
    }

    fn footer(&self, entity: &Entity<Mobile>, window: &Window, cx: &App) -> gpui::AnyElement {
        let palette = Palette::get(cx);
        let mut view = column();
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
            view =
                view.child(
                    arcade::primary_keycap(button("catalog-retry", "Retry"), palette)
                        .disabled(self.pending.is_some())
                        .on_click(window.listener_for(entity, |app, _, window, cx| {
                            app.retry_catalog(window, cx)
                        })),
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
    fn controls(&self, entity: &Entity<Mobile>, window: &Window, cx: &App) -> impl IntoElement {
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
                    .on_click(window.listener_for(entity, move |app, _, _, cx| {
                        arcade::haptics::trigger(arcade::haptics::Haptic::Light);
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
                    .on_click(window.listener_for(entity, move |app, _, _, cx| {
                        arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                        app.catalog.set_sort(sort);
                        cx.notify();
                    })),
            );
        }
        column().child(filters).child(sorts)
    }

    fn rows(&self, projects: &[Project], cx: &App) -> Vec<Row> {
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
                // A defined project's name says more than its folder's.
                let project = crate::defined_projects::owner_name(projects, &scope.project)
                    .map(str::to_owned)
                    .or_else(|| {
                        scope
                            .project
                            .file_name()
                            .map(|name| name.to_string_lossy().into_owned())
                    })
                    .unwrap_or_else(|| project_path.clone());
                let route = scope.route.label();
                if !needle.is_empty()
                    && !activity_matches(
                        &needle,
                        &[
                            &title,
                            &project_path,
                            &project,
                            &route,
                            scope.route.runtime.name(),
                        ],
                    )
                {
                    continue;
                }
                let waiting = self
                    .waiting
                    .get(scope)
                    .is_some_and(|waiting| waiting.contains(id));
                rows.push(Row {
                    scope: scope.clone(),
                    id: id.clone(),
                    title,
                    project,
                    route,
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

/// Multi-word Activity search over a session's title, folder, defined-project
/// name and route/harness. Every whitespace-separated word must appear in at
/// least one field, case-insensitively.
fn activity_matches(needle: &str, fields: &[&str]) -> bool {
    let fields: Vec<String> = fields.iter().map(|field| field.to_lowercase()).collect();
    needle.split_whitespace().all(|word| {
        let word = word.to_lowercase();
        fields.iter().any(|field| field.contains(&word))
    })
}

#[cfg(test)]
mod tests {
    use super::activity_matches;

    #[test]
    fn activity_search_matches_project_names_and_harness_routes() {
        let fields = [
            "Fix the flaky test",
            "/work/studio",
            "Studio Builder",
            "Codex · subscription",
            "Codex",
        ];
        // A defined project's display name, which is not in the folder path.
        assert!(activity_matches("studio builder", &fields));
        assert!(activity_matches("STUDIO flaky", &fields));
        // The route label and the harness name.
        assert!(activity_matches("codex", &fields));
        assert!(activity_matches("subscription", &fields));
        assert!(!activity_matches("claude", &fields));
        // Every word must match somewhere.
        assert!(!activity_matches("studio claude", &fields));
    }
}

/// The border a project card or row takes for its live state.
pub(crate) fn status_border(palette: Palette, status: ProjectStatus) -> u32 {
    match status {
        ProjectStatus::NeedsApproval => palette.warning,
        ProjectStatus::Live => palette.success,
        ProjectStatus::Idle => palette.line,
    }
}

/// The pill a project card or row shows for its live state, if any.
pub(crate) fn status_badge(status: ProjectStatus) -> Option<(Tone, &'static str)> {
    match status {
        ProjectStatus::NeedsApproval => Some((Tone::Warning, "NEEDS YOU")),
        ProjectStatus::Live => Some((Tone::Success, "LIVE")),
        ProjectStatus::Idle => None,
    }
}
