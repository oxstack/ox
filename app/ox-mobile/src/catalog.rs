//! The live multi-project sessions screen.
//!
//! The catalog follows a host-wide `WatchCatalog` link and shows sessions from
//! every project. Opening a row only selects an existing session: the shared
//! per-project subscription and its `Store` selection do the rest.
use crate::{
    arcade::{self, Palette, Tone},
    catalog_rows::{self, Filter, Row, Sort},
    keyboard_on_tap,
    live_sessions::LiveSessions,
    mobile::{
        Mobile, Screen, button, column, keyboard,
        scroll_rows::{ScrollRows, mobile_list},
    },
    reconnect::{self, Backoff},
    remote::{self, CatalogEvent},
    session_tree::{self, FoldState, ParentLookup, Role, TreeCounts, TreeInput, TreeRow},
};
use gpui::{
    App, AppContext, Context, Entity, Focusable as _, FontWeight, HighlightStyle,
    InteractiveElement as _, IntoElement, ParentElement as _, StatefulInteractiveElement as _,
    Styled as _, StyledText, Subscription, Task, Window, div, prelude::FluentBuilder, px, rgb,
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
use std::{cell::RefCell, collections::HashSet, io, time::Instant};

pub(crate) use crate::defined_projects::Status as ProjectStatus;

/// A host-local worker or subagent in the live catalog or saved session history.
#[derive(Clone)]
pub(crate) struct HostChild {
    pub(crate) scope: Scope,
    pub(crate) id: String,
    pub(crate) title: String,
    pub(crate) role: Role,
    pub(crate) status: ProjectStatus,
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
    /// Screen that initiated the open, so navigating away cancels it cleanly.
    pub(crate) from_screen: Screen,
}

struct CachedParent {
    local_title: Option<String>,
    child_scope: Scope,
    lookup: ParentLookup,
    resolution: Option<(Scope, Option<String>)>,
}

struct CachedChildren {
    scope: Scope,
    thread: String,
    children: Vec<HostChild>,
}

pub(crate) struct Catalog {
    token: u64,
    data_revision: u64,
    state: State,
    live: LiveSessions,
    /// The chips this catalog was last left on. Both reset with the watch, so
    /// they describe only the list currently on screen.
    filter: Filter,
    sort: Sort,
    fold: FoldState,
    search: Entity<InputState>,
    /// Shared with Home. Materialize the input rope only when its value changes.
    pub(crate) query: gpui::SharedString,
    scrolling: ScrollRows<Option<(Scope, String)>>,
    display_rows: Vec<TreeRow<Row>>,
    detached_expanded: bool,
    parent_cache: RefCell<Option<CachedParent>>,
    children_cache: RefCell<Option<CachedChildren>>,
    counts: TreeCounts,
    rows_dirty: bool,
    has_sessions: bool,
    approval_count: usize,
    pinned_projects: Vec<(Project, ProjectStatus)>,
    watch: Option<remote::CatalogWatch>,
    startup: Option<Task<()>>,
    backoff: Backoff,
    /// Wakes the view when the next attempt is due.
    retry_timer: Option<Task<()>>,
    /// This watch follows an interruption, so its first rows keep the list's
    /// folds as they are.
    resuming: bool,
    pending: Option<PendingOpen>,
    dismissed_disconnect: Option<String>,
    transcript_task: Option<Task<()>>,
    transcript_query: String,
    transcript_hits: Vec<ox_desk_core::transcript_search::TranscriptSearchHit>,
    transcript_error: Option<String>,
    _search: Subscription,
}

/// Whether the waiting requests are known in full after this batch and may have
/// changed with it. A snapshot can span many batches, and so can one change:
/// until its last event, a request that waits may be missing. `whole` is
/// whether this watch has a whole snapshot behind it.
fn requests_known(whole: &mut bool, batch: &[CatalogEvent]) -> bool {
    let mut known = false;
    for event in batch {
        match event {
            CatalogEvent::SnapshotComplete => {
                *whole = true;
                known = true;
            }
            CatalogEvent::RequestsChanged => known = *whole,
            CatalogEvent::Live(event) => match **event {
                LiveCatalogEvent::Reset => {
                    *whole = false;
                    known = false;
                }
                LiveCatalogEvent::Waiting(..) | LiveCatalogEvent::DraftWaiting(..) => known = false,
                _ => {}
            },
            CatalogEvent::Disconnected(_) => {}
        }
    }
    known
}

enum State {
    Loading,
    Ready,
    /// The link dropped a moment ago. The rows stay while it is opened again.
    Reconnecting,
    /// The host has been away too long for its rows. Attempts go on, unless
    /// its answer was one that another attempt cannot change.
    Disconnected(String),
    UpdateHost,
    /// The host no longer knows this phone.
    Refused,
}

impl State {
    fn shows_rows(&self) -> bool {
        matches!(self, Self::Ready | Self::Reconnecting)
    }
}

impl Catalog {
    pub(crate) fn new(window: &mut Window, cx: &mut Context<Mobile>) -> Self {
        let search =
            cx.new(|cx| InputState::new(window, cx).placeholder("Search sessions and projects"));
        let subscription = cx.subscribe_in(&search, window, |app, input, event, window, cx| {
            keyboard(event, window, cx);
            if matches!(event, gpui_component::input::InputEvent::Change) {
                app.catalog.query = input.read(cx).value();
                app.catalog.reset_query();
                app.catalog
                    .schedule_transcript_search(app.client.clone(), cx);
            }
            cx.notify();
        });
        Self {
            token: 0,
            data_revision: 0,
            state: State::Loading,
            live: LiveSessions::default(),
            filter: Filter::All,
            sort: Sort::Recent,
            fold: FoldState::default(),
            scrolling: ScrollRows::new(Some(search.read(cx).focus_handle(cx))),
            display_rows: Vec::new(),
            detached_expanded: false,
            parent_cache: RefCell::default(),
            children_cache: RefCell::default(),
            counts: TreeCounts::default(),
            rows_dirty: true,
            has_sessions: false,
            approval_count: 0,
            pinned_projects: Vec::new(),
            search,
            query: "".into(),
            watch: None,
            startup: None,
            backoff: Backoff::default(),
            retry_timer: None,
            resuming: false,
            pending: None,
            dismissed_disconnect: None,
            transcript_task: None,
            transcript_query: String::new(),
            transcript_hits: Vec::new(),
            transcript_error: None,
            _search: subscription,
        }
    }

    fn schedule_transcript_search(
        &mut self,
        client: Option<PairedClient>,
        cx: &mut Context<Mobile>,
    ) {
        self.transcript_task = None;
        let trimmed = self.query.trim().to_owned();
        if trimmed.is_empty() {
            if !self.transcript_hits.is_empty()
                || !self.transcript_query.is_empty()
                || self.transcript_error.is_some()
            {
                self.transcript_query.clear();
                self.transcript_hits.clear();
                self.transcript_error = None;
                self.invalidate_rows();
            }
            return;
        }
        let Some(client) = client else {
            return;
        };
        let token = self.token;
        self.transcript_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(140))
                .await;
            let expected = trimmed.clone();
            let bg = cx.background_spawn(async move {
                remote::search_transcripts(
                    client,
                    ox_desk_core::transcript_search::TranscriptSearchQuery {
                        query: trimmed,
                        project: None,
                        scope: None,
                        include_all_projects: true,
                        limit: Some(20),
                    },
                )
            });
            let result = bg.await;
            let _ = this.update(cx, |app, cx| {
                if app.catalog.token != token || app.catalog.query.trim() != expected {
                    return;
                }
                app.catalog.transcript_query = expected.to_lowercase();
                match result {
                    Ok(hits) => {
                        app.catalog.transcript_error = None;
                        app.catalog.transcript_hits = hits;
                    }
                    Err(error) => {
                        app.catalog.transcript_hits.clear();
                        app.catalog.transcript_error = Some(error.to_string());
                    }
                }
                app.catalog.invalidate_rows();
                cx.notify();
            });
        }));
    }

    fn snippet_for(
        &self,
        scope: &Scope,
        id: &str,
    ) -> Option<&ox_desk_core::transcript_search::TranscriptSearchHit> {
        let needle = self.query.trim().to_lowercase();
        if needle.is_empty() || self.transcript_query != needle {
            return None;
        }
        self.transcript_hits
            .iter()
            .find(|h| h.scope == *scope && h.thread_id == id && !h.snippet.trim().is_empty())
    }

    pub(crate) fn pending(&self) -> Option<&PendingOpen> {
        self.pending.as_ref()
    }

    pub(crate) fn begin_open(
        &mut self,
        scope: Scope,
        thread: String,
        origin: String,
        from_screen: Screen,
    ) -> PendingOpen {
        let open = PendingOpen {
            scope,
            thread,
            origin,
            token: self.token,
            from_screen,
        };
        self.pending = Some(open.clone());
        open
    }

    pub(crate) fn resolve_parent(
        &self,
        child_scope: &Scope,
        lookup: &ParentLookup,
        local_title: Option<&str>,
        history: &[(Scope, SessionView)],
    ) -> Option<(Scope, Option<String>)> {
        if let Some(cached) = self.parent_cache.borrow().as_ref()
            && cached.child_scope == *child_scope
            && cached.lookup == *lookup
            && cached.local_title.as_deref() == local_title
        {
            return cached.resolution.clone();
        }
        let id = lookup.id()?;
        let live = self
            .live
            .sessions
            .iter()
            .filter_map(|(scope, sessions)| sessions.get(id).map(|row| (scope, row)));
        let saved = history
            .iter()
            .filter(|(_, row)| row.id == id)
            .map(|(scope, row)| (scope, row));
        let candidates = local_title
            .map(|title| (child_scope, title))
            .into_iter()
            .chain(
                live.chain(saved)
                    .map(|(scope, row)| (scope, row.title.as_str())),
            )
            .filter(|(scope, _)| !self.archived_id(scope, id));
        let result = lookup
            .resolve(
                child_scope,
                candidates.map(|(scope, title)| (scope, (scope, title))),
            )
            .map(|(scope, title)| {
                (
                    scope.clone(),
                    (!title.trim().is_empty()).then(|| title.to_owned()),
                )
            });
        *self.parent_cache.borrow_mut() = Some(CachedParent {
            local_title: local_title.map(str::to_owned),
            child_scope: child_scope.clone(),
            lookup: lookup.clone(),
            resolution: result.clone(),
        });
        result
    }

    pub(crate) fn host_children_of(
        &self,
        parent_scope: &Scope,
        parent_id: &str,
        history: &[(Scope, SessionView)],
    ) -> Vec<HostChild> {
        if let Some(cached) = self.children_cache.borrow().as_ref()
            && cached.scope == *parent_scope
            && cached.thread == parent_id
        {
            return cached.children.clone();
        }
        let saved = session_tree::saved_sessions(history);
        let historical = saved.iter().map(|(&(scope, _), &row)| (scope, row));
        let live =
            self.live.sessions.iter().flat_map(|(scope, sessions)| {
                sessions.values().map(move |session| (scope, session))
            });
        // Resolve project-only and native parent references against every scope with this ID.
        let mut candidates: HashSet<_> = historical
            .clone()
            .chain(live.clone())
            .filter(|(scope, row)| row.id == parent_id && !self.archived_id(scope, parent_id))
            .map(|(scope, _)| scope)
            .collect();
        candidates.insert(parent_scope);

        let mut out = Vec::new();
        let live_only = live.filter(|(scope, row)| !saved.contains_key(&(*scope, row.id.as_str())));
        for (scope, row) in historical.chain(live_only) {
            if self.archived_id(scope, &row.id) {
                continue;
            }
            let current = self
                .live
                .sessions
                .get(scope)
                .and_then(|sessions| sessions.get(&row.id));
            let lineage = session_tree::child_record(scope, current, row);
            if !session_tree::is_host_child_of(scope, lineage, parent_scope, parent_id, &candidates)
            {
                continue;
            }
            let active = current.unwrap_or(row);
            let title = [&active.title, &row.title]
                .into_iter()
                .find(|s| !s.trim().is_empty())
                .cloned()
                .unwrap_or_else(|| row.id.clone());
            out.push(HostChild {
                scope: scope.clone(),
                id: row.id.clone(),
                title,
                role: session_tree::classify_session(lineage).0,
                // Saved history may still say running after the live
                // catalog dropped a finished checkout.
                status: current.map_or(ProjectStatus::Idle, |current| {
                    let waiting = self
                        .live
                        .waiting
                        .get(scope)
                        .is_some_and(|ids| ids.contains(&row.id));
                    crate::defined_projects::session_status(&current.status, waiting)
                }),
            });
        }
        out.sort_by(|a, b| {
            b.status
                .rank()
                .cmp(&a.status.rank())
                .then_with(|| a.title.cmp(&b.title))
                .then_with(|| a.id.cmp(&b.id))
        });
        *self.children_cache.borrow_mut() = Some(CachedChildren {
            scope: parent_scope.clone(),
            thread: parent_id.to_owned(),
            children: out.clone(),
        });
        out
    }

    fn toggle_branch(&mut self, key: (Scope, String), currently_expanded: bool) {
        self.fold.toggle(key, currently_expanded);
        self.invalidate_rows();
    }

    pub(crate) fn clear_pending(&mut self) {
        self.pending = None;
    }

    /// Number of non-archived live sessions currently waiting for operator approval.
    pub(crate) fn approval_count(&self) -> usize {
        self.approval_count
    }

    /// Live session rows and waiting ask sets for the active host.
    #[cfg_attr(not(any(target_os = "ios", target_os = "android")), allow(dead_code))]
    pub(crate) fn live_sessions(&self) -> &LiveSessions {
        &self.live
    }

    /// How many rows this catalog's own "Needs you" filter would draw
    /// right now. Home's shortcut is shown only while this is non-zero, so a
    /// loading, disconnected, archived or no-longer-listed row never leaves a
    /// stale shortcut behind.
    pub(crate) fn visible_waiting_count(&self) -> usize {
        if !self.state.shows_rows() {
            return 0;
        }
        self.live.draft_waiting.len()
            + self
                .live
                .waiting
                .iter()
                .map(|(scope, ids)| {
                    catalog_rows::visible_waiting(
                        ids.iter().map(String::as_str),
                        |id| {
                            self.live
                                .sessions
                                .get(scope)
                                .is_some_and(|sessions| sessions.contains_key(id))
                        },
                        |id| self.archived_id(scope, id),
                    )
                })
                .sum::<usize>()
    }

    /// The waiting conversations besides the open one.
    pub(crate) fn waiting_elsewhere(&self, scope: &Scope, thread: Option<&str>) -> usize {
        let here = match thread {
            Some(thread) => {
                self.live
                    .waiting
                    .get(scope)
                    .is_some_and(|ids| ids.contains(thread))
                    && self
                        .live
                        .sessions
                        .get(scope)
                        .is_some_and(|sessions| sessions.contains_key(thread))
                    && !self.archived_id(scope, thread)
            }
            None => self.live.draft_waiting.contains(scope),
        };
        self.visible_waiting_count()
            .saturating_sub(usize::from(here))
    }

    fn count_approvals(&self) -> usize {
        self.live.draft_waiting.len()
            + self
                .live
                .waiting
                .iter()
                .map(|(scope, ids)| ids.iter().filter(|id| !self.archived_id(scope, id)).count())
                .sum::<usize>()
    }

    /// Whether a catalog watch is open, opening or due to open again.
    pub(crate) fn is_active(&self) -> bool {
        self.watch.is_some()
            || self.startup.is_some()
            || self.backoff.wait(Instant::now()).is_some()
    }

    /// The host refused this phone; no attempt can change that.
    pub(crate) fn refused(&self) -> bool {
        matches!(self.state, State::Refused)
    }

    pub(crate) fn disconnect_reason(&self) -> Option<&str> {
        if let State::Disconnected(reason) = &self.state {
            Some(reason)
        } else {
            None
        }
    }
    pub(crate) fn disconnected(&self) -> bool {
        matches!(self.state, State::Disconnected(_))
    }

    /// The next lobby slot on this host. A thread waiting for approval
    /// still occupies a slot, even when it also reports a running turn.
    pub(crate) fn next_player(&self) -> Option<usize> {
        if !self.state.shows_rows() {
            return None;
        }
        let occupied: usize = self
            .live
            .sessions
            .iter()
            .map(|(scope, sessions)| {
                let waiting = self.live.waiting.get(scope);
                sessions
                    .iter()
                    .filter(|(id, row)| {
                        !self.archived_id(scope, id)
                            && (Filter::Running.keeps(&row.status, false)
                                || waiting.is_some_and(|ids| ids.contains(*id)))
                    })
                    .count()
            })
            .sum();
        Some(occupied + 1)
    }

    /// The live status of every scope the catalog lists, for a defined project
    /// to aggregate over the folders it owns.
    pub(crate) fn scope_statuses(&self) -> Vec<(&std::path::Path, ProjectStatus)> {
        let mut out = Vec::new();
        if !self.state.shows_rows() {
            return out;
        }
        for (scope, ids) in &self.live.waiting {
            if ids.iter().any(|id| !self.archived_id(scope, id)) {
                out.push((scope.project.as_path(), ProjectStatus::NeedsApproval));
            }
        }
        for (scope, sessions) in &self.live.sessions {
            if sessions.iter().any(|(id, row)| {
                !self.archived_id(scope, id) && Filter::Running.keeps(&row.status, false)
            }) {
                out.push((scope.project.as_path(), ProjectStatus::Live));
            }
        }
        out
    }

    /// Project-list rows use the same role and parent caption for live and historical sessions.
    pub(crate) fn recent_session(
        &self,
        scope: &Scope,
        row: &SessionView,
        live: bool,
    ) -> crate::defined_projects::Recent {
        self.live.recent_session(scope, row, live)
    }

    pub(crate) fn recent(&self) -> Vec<crate::defined_projects::Recent> {
        if !self.state.shows_rows() {
            return Vec::new();
        }
        self.live.recent()
    }

    /// The rows listed now, for Home's saved copy. Empty until the host's
    /// catalog has arrived.
    pub(crate) fn live_rows(&self) -> Vec<(Scope, SessionView)> {
        if !self.state.shows_rows() {
            return Vec::new();
        }
        self.live.rows()
    }

    pub(crate) fn archived_id(&self, scope: &Scope, id: &str) -> bool {
        self.live.archived_id(scope, id)
    }

    /// The host's catalog arrived and this list follows it.
    pub(crate) fn is_ready(&self) -> bool {
        matches!(self.state, State::Ready)
    }

    /// The host is too old to list its sessions across projects.
    pub(crate) fn needs_host_update(&self) -> bool {
        matches!(self.state, State::UpdateHost)
    }

    /// Projects whose draft waits for an approval, while the list is shown.
    pub(crate) fn draft_waiting_count(&self) -> usize {
        if self.state.shows_rows() {
            self.live.draft_waiting.len()
        } else {
            0
        }
    }

    /// The ready list, taken just before `stop` forgets it, so the All hosts
    /// overview can keep showing the host the phone is switching away from.
    pub(crate) fn take_live(&mut self) -> Option<LiveSessions> {
        self.state
            .shows_rows()
            .then(|| std::mem::take(&mut self.live))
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
        self.clear_search(window, cx);
        self.open_watch(client, window, cx);
    }

    /// Open the lost watch again when it is due, or wake up when it is. The
    /// list, its search and its filters stay as they are.
    pub(crate) fn drive(
        &mut self,
        client: PairedClient,
        window: &mut Window,
        cx: &mut Context<Mobile>,
    ) {
        let Some(wait) = self.backoff.wait(Instant::now()) else {
            return;
        };
        if wait.is_zero() {
            self.resuming = true;
            self.open_watch(client, window, cx);
        } else if self.retry_timer.is_none() {
            self.retry_timer = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(wait).await;
                let _ = this.update(cx, |app, cx| {
                    app.catalog.retry_timer = None;
                    cx.notify();
                });
            }));
        }
    }

    /// The host said so to another request.
    pub(crate) fn refuse(&mut self) {
        self.stop();
        self.state = State::Refused;
    }

    /// The app is not in front. The next activation starts over.
    pub(crate) fn pause_retries(&mut self) {
        self.retry_timer = None;
    }

    /// The app came back to the front: try a lost watch at once.
    pub(crate) fn activated(&mut self) {
        let now = Instant::now();
        if self.disconnected() && !self.is_active() {
            self.backoff.lost(now);
        }
        self.backoff.restart(now);
    }

    /// The watch is gone or could not be opened.
    fn lost(&mut self, message: String) {
        let _ = self.watch.take();
        self.backoff.lost(Instant::now());
        self.state = if self.backoff.exhausted() {
            State::Disconnected(message)
        } else if self.state.shows_rows() {
            State::Reconnecting
        } else if self.disconnected() {
            // Coming back to the app started the attempts over. The rows are
            // gone already, so the message stays until the host answers.
            State::Disconnected(message)
        } else {
            State::Loading
        };
    }

    fn open_watch(&mut self, client: PairedClient, window: &mut Window, cx: &mut Context<Mobile>) {
        self.token = self.token.wrapping_add(1);
        self.retry_timer = None;
        self.backoff.started();
        let token = self.token;
        let task = cx.background_spawn(async move { remote::watch_catalog(client) });
        self.startup = Some(cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |app, window, cx| {
                if app.catalog.token == token
                    && let Ok(watch) = &result
                {
                    app.remember_catalog_host(watch.host_id.as_deref());
                }
                app.catalog.started(token, result, window, cx);
            });
        }));
    }

    /// Stop following the catalog and close its link.
    pub(crate) fn stop(&mut self) {
        self.token = self.token.wrapping_add(1);
        let _ = self.startup.take();
        let _ = self.watch.take();
        self.transcript_task = None;
        self.transcript_query.clear();
        self.transcript_hits.clear();
        self.transcript_error = None;
        self.backoff = Backoff::default();
        self.retry_timer = None;
        self.resuming = false;
        self.pending = None;
        self.state = State::Loading;
        self.dismissed_disconnect = None;
        self.data_revision = self.data_revision.wrapping_add(1);
        self.live.clear();
        self.approval_count = 0;
        self.filter = Filter::All;
        self.sort = Sort::Recent;
        self.fold.clear();
        self.display_rows.clear();
        self.counts = TreeCounts::default();
        self.scrolling.replace(Vec::new());
        self.reset_query();
    }

    pub(crate) fn data_revision(&self) -> u64 {
        self.data_revision
    }

    pub(crate) fn invalidate_rows(&mut self) {
        self.rows_dirty = true;
        self.parent_cache.take();
        self.children_cache.take();
    }

    fn reset_query(&mut self) {
        self.detached_expanded = false;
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

    /// Home's "N conversations need you": show the existing Needs you
    /// filter on this list. Only the old search is cleared; the sort and the
    /// running watch stay exactly as they were.
    pub(crate) fn show_needs_approval(&mut self, window: &mut Window, cx: &mut Context<Mobile>) {
        // A changed chip already resets the derived rows; otherwise the
        // cleared search needs the one reset. Never both.
        let changed = self.filter != Filter::NeedsApproval;
        self.set_filter(Filter::NeedsApproval);
        self.clear_search(window, cx);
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
                match error.kind() {
                    io::ErrorKind::Unsupported
                        if crate::protocol_update::Mismatch::parse(&error.to_string())
                            .is_none() =>
                    {
                        self.state = State::UpdateHost
                    }
                    io::ErrorKind::PermissionDenied => self.state = State::Refused,
                    kind if reconnect::transient(kind) => self.lost(error.to_string()),
                    _ => self.state = State::Disconnected(error.to_string()),
                }
                self.data_revision = self.data_revision.wrapping_add(1);
                self.invalidate_rows();
                cx.notify();
                return;
            }
        };
        let incoming = watch.events();
        self.watch = Some(watch);
        // Detach so that selecting a row, which stops the catalog from inside
        // this task's update, does not cancel the task that is running.
        cx.spawn_in(window, async move |this, cx| {
            let mut whole = false;
            while let Ok(first) = incoming.recv_async().await {
                let mut batch = vec![first];
                batch.extend(incoming.try_iter().take(255));
                if this
                    .update_in(cx, |app, window, cx| {
                        let known = requests_known(&mut whole, &batch);
                        if app.catalog.receive(token, batch, cx) {
                            // The host's live rows are in: Home saves them for next time.
                            app.catalog_arrived(window, cx);
                        }
                        #[cfg(all(target_os = "ios", feature = "live-activity"))]
                        app.sync_live_activity(cx);
                        if known && app.catalog.follows(token) && app.catalog.nothing_waits() {
                            app.requests_settled(cx);
                        }
                    })
                    .is_err()
                {
                    break;
                }
            }
            let _ = this.update_in(cx, |app, _, cx| {
                app.catalog.ended(token, cx);
                #[cfg(all(target_os = "ios", feature = "live-activity"))]
                app.sync_live_activity(cx);
            });
        })
        .detach();
        cx.notify();
    }

    /// Whether the watch behind `token` is current and its link is open.
    fn follows(&self, token: u64) -> bool {
        token == self.token && self.is_ready()
    }

    /// Whether no listed request waits, archived conversations included.
    fn nothing_waits(&self) -> bool {
        self.live.draft_waiting.is_empty() && self.live.waiting.values().all(HashSet::is_empty)
    }

    /// Returns whether this batch made the catalog ready.
    fn receive(&mut self, token: u64, batch: Vec<CatalogEvent>, cx: &mut Context<Mobile>) -> bool {
        if token != self.token {
            return false;
        }
        self.data_revision = self.data_revision.wrapping_add(1);
        self.invalidate_rows();
        let mut ready = false;
        for event in batch {
            match event {
                CatalogEvent::Disconnected(message) => {
                    self.lost(message);
                    ready = false;
                    break;
                }
                CatalogEvent::Live(event) => self.apply(*event),
                // Activity applies a snapshot as it arrives, as before. The
                // reader task acts on the whole one.
                CatalogEvent::SnapshotComplete | CatalogEvent::RequestsChanged => {}
            }
            ready = !self.is_ready();
        }
        self.approval_count = self.count_approvals();
        if ready {
            self.state = State::Ready;
            self.backoff.opened(Instant::now());
            self.resuming = false;
            self.dismissed_disconnect = None;
        }
        cx.notify();
        ready
    }

    #[cfg(any(all(target_os = "ios", target_abi = "sim"), debug_assertions))]
    #[cfg_attr(not(all(target_os = "ios", target_abi = "sim")), allow(dead_code))]
    pub(crate) fn receive_fixture_event(
        &mut self,
        event: LiveCatalogEvent,
        cx: &mut Context<Mobile>,
    ) {
        let _ = self.receive(self.token, vec![CatalogEvent::Live(Box::new(event))], cx);
    }

    #[cfg(all(target_os = "ios", target_abi = "sim"))]
    pub(crate) fn disconnect_fixture_watch(&mut self, cx: &mut Context<Mobile>) {
        // A host away for longer than the first attempts.
        for _ in 0..3 {
            self.backoff.started();
        }
        self.ended(self.token, cx);
    }

    fn ended(&mut self, token: u64, cx: &mut Context<Mobile>) {
        // A `Disconnected` event has already released the watch it ended.
        if token == self.token && (self.watch.is_some() || self.is_ready()) {
            self.lost("The host stopped sending active sessions.".into());
            self.data_revision = self.data_revision.wrapping_add(1);
            self.invalidate_rows();
        }
        cx.notify();
    }

    fn apply(&mut self, event: LiveCatalogEvent) {
        if self.live.apply(event) && !self.resuming {
            self.fold.clear();
        }
    }

    pub(crate) fn has_draft_approval(&self, scope: &Scope) -> bool {
        matches!(self.state, State::Ready) && self.live.draft_waiting.contains(scope)
    }

    pub(crate) fn screen(
        &mut self,
        projects: Option<&[Project]>,
        history: &[(Scope, SessionView)],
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
            // A host that is away still has its history; one that refused this
            // phone shows nothing of what it said before.
            let (display_rows, counts) = if self.refused() {
                (Vec::new(), TreeCounts::default())
            } else {
                self.rows(projects, history)
            };
            self.display_rows = display_rows;
            self.counts = counts;
            self.has_sessions = self.has_sessions() || !history.is_empty();
            if let Some(split) = counts.first_unattached
                && !self.detached_open()
            {
                self.display_rows.truncate(split);
            }
            let mut keys = self
                .display_rows
                .iter()
                .map(|row| Some(row.key.clone()))
                .collect::<Vec<_>>();
            if let Some(split) = counts.first_unattached {
                keys.insert(split, None);
            }
            self.scrolling.replace(keys);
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
                catalog.header(app, &entity, window, cx)
            } else {
                let mut row_index = index - 1;
                if let Some(split) = catalog.counts.first_unattached {
                    if row_index == split {
                        return catalog.detached_heading(&entity, window, cx);
                    }
                    if row_index > split {
                        row_index -= 1;
                    }
                }
                match catalog.display_rows.get(row_index) {
                    Some(node) => catalog
                        .session_row(index, node, &entity, window, cx)
                        .into_any_element(),
                    None => catalog.footer(cx),
                }
            }
        })
    }

    fn detached_open(&self) -> bool {
        self.detached_expanded || self.filter != Filter::All || !self.query.trim().is_empty()
    }

    fn detached_heading(
        &self,
        entity: &Entity<Mobile>,
        window: &Window,
        cx: &App,
    ) -> gpui::AnyElement {
        let caption = session_tree::other_workers_label(
            self.counts.unattached,
            self.counts.unattached_waiting,
        );
        let view = column().px(px(12.)).py(px(4.));
        if self.filter != Filter::All || !self.query.trim().is_empty() {
            return view
                .child(arcade::section_rule(Palette::get(cx), caption, cx))
                .into_any_element();
        }
        let arrow = session_tree::chevron(self.detached_expanded);
        view.child(
            button("catalog-detached-workers", format!("{arrow} {caption}"))
                .min_h(px(arcade::TOUCH_TARGET))
                .w_full()
                .on_click(window.listener_for(entity, |app, _, _, cx| {
                    app.catalog.detached_expanded = !app.catalog.detached_expanded;
                    app.catalog.invalidate_rows();
                    cx.notify();
                })),
        )
        .into_any_element()
    }

    pub(crate) fn set_search(
        &mut self,
        query: gpui::SharedString,
        window: &mut Window,
        cx: &mut Context<Mobile>,
    ) {
        self.query = query.clone();
        self.search
            .update(cx, |input, cx| input.set_value(query, window, cx));
        self.reset_query();
    }

    pub(crate) fn clear_transcript_hits(&mut self) {
        self.transcript_task = None;
        self.transcript_query.clear();
        self.transcript_hits.clear();
        self.transcript_error = None;
    }

    #[cfg(all(target_os = "ios", target_abi = "sim"))]
    pub(crate) fn fixture_search(
        &self,
        value: &str,
        window: &mut Window,
        cx: &mut Context<Mobile>,
    ) {
        self.search.update(cx, |input, cx| {
            input.replace_all(value.to_owned(), window, cx)
        });
    }

    pub(crate) fn clear_search(&mut self, window: &mut Window, cx: &mut Context<Mobile>) {
        self.query = "".into();
        self.clear_transcript_hits();
        self.search
            .update(cx, |input, cx| input.set_value("", window, cx));
    }

    pub(crate) fn search_bar(
        &self,
        entity: &Entity<Mobile>,
        window: &Window,
        cx: &App,
    ) -> gpui::Div {
        let has_query = !self.query.is_empty();
        div()
            .flex()
            .items_center()
            .gap_2()
            .child(div().flex_1().min_w_0().child(keyboard_on_tap(
                Input::new(&self.search).min_h(px(arcade::TOUCH_TARGET)),
                self.search.read(cx).focus_handle(cx),
            )))
            .when(has_query, |row| {
                row.child(
                    button("catalog-clear-search", "Clear").on_click(window.listener_for(
                        entity,
                        |app, _, window, cx| {
                            arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                            app.catalog.clear_search(window, cx);
                            app.catalog.reset_query();
                            cx.notify();
                        },
                    )),
                )
            })
    }

    fn header(
        &self,
        app: &Mobile,
        entity: &Entity<Mobile>,
        window: &Window,
        cx: &App,
    ) -> gpui::AnyElement {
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
        view = view.child(self.search_bar(entity, window, cx));
        if !self.query.trim().is_empty()
            && let Some(err) = &self.transcript_error
        {
            view = view.child(arcade::banner_dismiss(
                palette,
                Tone::Warning,
                "TRANSCRIPT SEARCH",
                format!("Full-text transcript search unavailable (showing title matches): {err}"),
                "dismiss-catalog-transcript-error",
                window.listener_for(entity, |app, _, _, cx| {
                    app.catalog.transcript_error = None;
                    cx.notify();
                }),
                cx,
            ));
        }
        let retry = || {
            button("catalog-retry", "Retry")
                .disabled(self.pending.is_some())
                .on_click(
                    window.listener_for(entity, |app, _, window, cx| app.retry_catalog(window, cx)),
                )
        };
        // Only All lists history, so only All can miss some of it.
        let history = (self.filter == Filter::All)
            .then(|| app.history_notice(entity, window, cx))
            .flatten();
        match &self.state {
            State::Loading => {
                return view
                    .child(arcade::banner(
                        palette,
                        Tone::Accent,
                        "LOADING",
                        "Loading sessions…",
                        cx,
                    ))
                    .into_any_element();
            }
            State::UpdateHost => {
                view = view
                    .child(arcade::banner(
                        palette,
                        Tone::Warning,
                        "HOST UPDATE",
                        "Update OX on the host to list running sessions across projects.",
                        cx,
                    ))
                    .child(retry());
            }
            State::Refused => {
                view = view.child(entity.read(cx).refused_card(entity, true, window, cx));
            }
            State::Disconnected(message) => {
                if crate::protocol_update::Mismatch::parse(message).is_none()
                    && self.dismissed_disconnect.as_deref() != Some(message.as_str())
                {
                    let dismissed = message.clone();
                    let next = if self.is_active() {
                        "OX keeps trying."
                    } else {
                        "Tap Retry to ask again."
                    };
                    view = view.child(arcade::banner_dismiss(
                        palette,
                        Tone::Muted,
                        "OFFLINE",
                        format!("Sessions are not updating. {next} {message}"),
                        "dismiss-catalog-disconnected",
                        window.listener_for(entity, move |app, _, _, cx| {
                            app.catalog.dismissed_disconnect = Some(dismissed.clone());
                            cx.notify();
                        }),
                        cx,
                    ));
                }
                view = view.child(retry());
            }
            State::Ready | State::Reconnecting => {
                if !self.is_ready() {
                    view = view.child(arcade::status_pill(
                        palette,
                        Tone::Muted,
                        "RECONNECTING…",
                        cx,
                    ));
                }
                let rows = &self.display_rows;
                // Keep the chips on screen while they are what empties the
                // list, so the user can switch back.
                if self.has_sessions || !self.live.draft_waiting.is_empty() {
                    view =
                        view.child(arcade::card(palette).child(self.controls(entity, window, cx)));
                }
                let query = self.query.to_lowercase();
                let mut drafts: Vec<_> = self
                    .live
                    .draft_waiting
                    .iter()
                    .filter(|scope| {
                        self.filter != Filter::Running
                            && scope
                                .project
                                .to_string_lossy()
                                .to_lowercase()
                                .contains(query.trim())
                    })
                    .collect();
                drafts.sort_by_cached_key(|scope| (&scope.project, scope.route.label()));
                let no_drafts = drafts.is_empty();
                view = view.children(drafts.into_iter().enumerate().map(|(index, scope)| {
                    let scope = scope.clone();
                    let title = format!("{} · {}", scope.project.display(), scope.route.label());
                    arcade::tappable_card(("draft-approval", index), palette, false)
                        .child(arcade::status_pill(palette, Tone::Warning, "NEEDS YOU", cx))
                        .child(div().text_sm().text_color(rgb(palette.fg)).child(title))
                        .on_click(window.listener_for(entity, move |app, _, window, cx| {
                            app.open_catalog_draft_approval(scope.clone(), window, cx);
                        }))
                }));
                let unread = self.filter == Filter::All && !app.history_complete();
                let empty = self.counts.first_unattached.is_none() && rows.is_empty() && no_drafts;
                if empty && unread && history.is_some() {
                    // The notice below says why nothing is listed yet.
                } else if empty {
                    let searching = !self.query.trim().is_empty();
                    let filtered = self.filter != Filter::All || searching;
                    view = view.child(
                        arcade::card(palette)
                            .items_center()
                            .py(px(16.))
                            .when(!filtered && !unread, |card| {
                                card.child(arcade::ox(palette, 0, 2.))
                            })
                            .child(div().text_sm().text_color(rgb(palette.muted)).child(
                                catalog_rows::empty_message(self.filter, searching, !unread),
                            ))
                            .when(unread, |card| {
                                card.child(button("catalog-load-history", "Retry").on_click(
                                    window.listener_for(entity, |app, _, window, cx| {
                                        arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                                        app.load_history(window, cx);
                                        cx.notify();
                                    }),
                                ))
                            })
                            .when(filtered, |card| {
                                card.child(
                                    button("catalog-reset-filters", "Reset filters").on_click(
                                        window.listener_for(entity, |app, _, window, cx| {
                                            arcade::haptics::trigger(
                                                arcade::haptics::Haptic::Light,
                                            );
                                            app.catalog.set_filter(Filter::All);
                                            app.catalog.clear_search(window, cx);
                                            app.catalog.reset_query();
                                            cx.notify();
                                        }),
                                    ),
                                )
                            }),
                    );
                } else {
                    let heading = match self.filter {
                        Filter::NeedsApproval => {
                            format!("NEEDS YOU · {}", self.counts.matched)
                        }
                        Filter::Running => format!("RUNNING · {}", self.counts.matched),
                        Filter::All if self.counts.workers > 0 => {
                            let lead_noun = if self.counts.leads == 1 {
                                "LEAD"
                            } else {
                                "LEADS"
                            };
                            let worker_noun = if self.counts.workers == 1 {
                                "WORKER"
                            } else {
                                "WORKERS"
                            };
                            format!(
                                "SESSIONS · {} {lead_noun} · {} {worker_noun}",
                                self.counts.leads, self.counts.workers
                            )
                        }
                        Filter::All => format!("SESSIONS · {}", rows.len()),
                    };
                    view = view.child(arcade::section_rule(palette, heading, cx));
                }
            }
        }
        view.children(history).into_any_element()
    }

    fn session_row(
        &self,
        index: usize,
        node: &TreeRow<Row>,
        entity: &Entity<Mobile>,
        window: &Window,
        cx: &App,
    ) -> impl IntoElement {
        let palette = Palette::get(cx);
        let row = &node.item;
        let scope = row.scope.clone();
        let id = row.id.clone();
        let disabled = self.pending.is_some();
        let is_subordinate = node.depth > 0 || node.role.is_subordinate();
        let rolled_waiting = !node.expanded && node.rollup.waiting > 0;
        let rolled_live = !node.expanded && node.rollup.running > 0;
        let waiting = row.waiting || rolled_waiting;
        let live = !waiting && (row.status == "running" || rolled_live);
        let border = if waiting {
            palette.warning
        } else if live {
            palette.success
        } else {
            palette.line
        };

        if is_subordinate {
            let indent = px((node.depth.min(2) as f32) * 16.);
            let rail = if waiting {
                palette.warning
            } else if live {
                palette.success
            } else {
                palette.line_strong
            };
            let recessed = arcade::mix(palette.bg, palette.panel, 55);
            let active_bg = arcade::pressed_card_bg(palette);
            let eyebrow_text = match (node.role.eyebrow(), node.parent_label.as_deref()) {
                (Some(role), Some(parent)) => format!("{role} · {parent}"),
                (Some(role), None) => role,
                (None, Some(parent)) => format!("WORKER · {parent}"),
                (None, None) => "WORKER".into(),
            };
            let eyebrow_tone = if waiting {
                Tone::Warning
            } else if live {
                Tone::Success
            } else {
                Tone::Muted
            };
            let has_children = node.rollup.children > 0;
            let toggle_key = node.key.clone();
            let expanded = node.expanded;
            let branch_tone = if node.rollup.waiting > 0 {
                Tone::Warning
            } else if node.rollup.running > 0 {
                Tone::Success
            } else {
                Tone::Muted
            };
            let branch_bg = arcade::mix(palette.bg, palette.panel, 38);
            let branch_label = node.rollup.branch_label(expanded);
            let bottom_pad = if node.is_last_sibling && !expanded {
                px(8.)
            } else {
                px(4.)
            };
            return column().pb(bottom_pad).pl(indent).child(
                div()
                    .flex()
                    .flex_row()
                    .overflow_hidden()
                    .rounded(px(arcade::CARD_RADIUS))
                    .bg(rgb(recessed))
                    .border_1()
                    .border_color(rgb(border))
                    .child(arcade::stripe(rail))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .id(("catalog-session", index))
                                    .flex()
                                    .flex_col()
                                    .min_h(px(arcade::TOUCH_TARGET))
                                    .justify_center()
                                    .gap(px(4.))
                                    .pl(px(10.))
                                    .pr(px(12.))
                                    .py(px(8.))
                                    .active(move |style| style.bg(rgb(active_bg)))
                                    .on_click(window.listener_for(
                                        entity,
                                        move |app, _, window, cx| {
                                            if !disabled {
                                                arcade::haptics::trigger(
                                                    arcade::haptics::Haptic::Light,
                                                );
                                                app.open_catalog_row(
                                                    scope.clone(),
                                                    id.clone(),
                                                    window,
                                                    cx,
                                                );
                                            }
                                        },
                                    ))
                                    .child(arcade::eyebrow(palette, eyebrow_tone, eyebrow_text, cx))
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap(px(8.))
                                            .min_w_0()
                                            .child(arcade::cartridge(
                                                palette,
                                                ox_desk_core::cartridge::Cartridge::Worker,
                                                waiting || live,
                                            ))
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .min_w_0()
                                                    .truncate()
                                                    .text_sm()
                                                    .font_weight(gpui::FontWeight::MEDIUM)
                                                    .text_color(rgb(palette.fg))
                                                    .child(row.title.clone()),
                                            )
                                            .when(waiting, |item| {
                                                item.child(arcade::status_pill(
                                                    palette,
                                                    Tone::Warning,
                                                    "NEEDS YOU",
                                                    cx,
                                                ))
                                            })
                                            .when(live, |item| {
                                                item.child(arcade::status_pill(
                                                    palette,
                                                    Tone::Success,
                                                    "LIVE",
                                                    cx,
                                                ))
                                            })
                                            .when(!waiting && !live, |item| {
                                                item.children(row_age(palette, row.updated_at, cx))
                                            })
                                            .child(
                                                div()
                                                    .flex_shrink_0()
                                                    .font_family(
                                                        cx.theme().mono_font_family.clone(),
                                                    )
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
                                    )
                                    .when_some(
                                        self.snippet_for(&row.scope, &row.id),
                                        |item, hit| item.child(render_snippet_line(palette, hit)),
                                    ),
                            )
                            .when(has_children, |col| {
                                col.child(div().h(px(1.)).w_full().bg(rgb(palette.line)))
                                    .child(
                                        div()
                                            .id(("catalog-branch", index))
                                            .flex()
                                            .items_center()
                                            .min_h(px(arcade::TOUCH_TARGET))
                                            .pl(px(10.))
                                            .pr(px(12.))
                                            .py(px(8.))
                                            .bg(rgb(branch_bg))
                                            .active(move |style| style.bg(rgb(active_bg)))
                                            .on_click(window.listener_for(
                                                entity,
                                                move |app, _, _, cx| {
                                                    arcade::haptics::trigger(
                                                        arcade::haptics::Haptic::Light,
                                                    );
                                                    app.catalog.toggle_branch(
                                                        toggle_key.clone(),
                                                        expanded,
                                                    );
                                                    cx.notify();
                                                },
                                            ))
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .min_w_0()
                                                    .truncate()
                                                    .font_family(
                                                        cx.theme().mono_font_family.clone(),
                                                    )
                                                    .text_xs()
                                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                                    .text_color(rgb(branch_tone.color(palette)))
                                                    .child(branch_label),
                                            ),
                                    )
                            }),
                    ),
            );
        }

        let kind = arcade::cartridge_for_route(&scope.route);
        let active_bg = arcade::pressed_card_bg(palette);
        let has_children = node.rollup.children > 0;
        let toggle_key = node.key.clone();
        let expanded = node.expanded;
        let branch_tone = if node.rollup.waiting > 0 {
            Tone::Warning
        } else if node.rollup.running > 0 {
            Tone::Success
        } else {
            Tone::Muted
        };
        let branch_bg = arcade::mix(palette.bg, palette.panel, 45);
        let branch_label = node.rollup.branch_label(expanded);

        column().pb_2().child(
            arcade::card(palette)
                .p(px(0.))
                .gap(px(0.))
                .overflow_hidden()
                .border_color(rgb(border))
                .child(
                    div()
                        .id(("catalog-session", index))
                        .flex()
                        .flex_col()
                        .min_h(px(arcade::TOUCH_TARGET))
                        .justify_center()
                        .gap(px(4.))
                        .px(px(12.))
                        .py(px(10.))
                        .active(move |style| style.bg(rgb(active_bg)))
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
                                .when(waiting, |item| {
                                    item.child(arcade::status_pill(
                                        palette,
                                        Tone::Warning,
                                        "NEEDS YOU",
                                        cx,
                                    ))
                                })
                                .when(live, |item| {
                                    item.child(arcade::status_pill(
                                        palette,
                                        Tone::Success,
                                        "LIVE",
                                        cx,
                                    ))
                                })
                                .when(!waiting && !live, |item| {
                                    item.children(row_age(palette, row.updated_at, cx))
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
                        )
                        .when_some(self.snippet_for(&row.scope, &row.id), |item, hit| {
                            item.child(
                                div()
                                    .pl(px(22.))
                                    .flex()
                                    .items_center()
                                    .gap(px(6.))
                                    .min_w_0()
                                    .child(arcade::status_pill(
                                        palette,
                                        Tone::Accent,
                                        row.scope.route.runtime.name().to_ascii_uppercase(),
                                        cx,
                                    ))
                                    .child(render_snippet_text(palette, hit)),
                            )
                        }),
                )
                .when(has_children, |card| {
                    card.child(div().h(px(1.)).w_full().bg(rgb(palette.line)))
                        .child(
                            div()
                                .id(("catalog-branch", index))
                                .flex()
                                .items_center()
                                .min_h(px(arcade::TOUCH_TARGET))
                                .px(px(12.))
                                .py(px(8.))
                                .bg(rgb(branch_bg))
                                .active(move |style| style.bg(rgb(active_bg)))
                                .on_click(window.listener_for(entity, move |app, _, _, cx| {
                                    arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                                    app.catalog.toggle_branch(toggle_key.clone(), expanded);
                                    cx.notify();
                                }))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .font_family(cx.theme().mono_font_family.clone())
                                        .text_xs()
                                        .font_weight(gpui::FontWeight::SEMIBOLD)
                                        .text_color(rgb(branch_tone.color(palette)))
                                        .child(branch_label),
                                ),
                        )
                }),
        )
    }

    fn footer(&self, cx: &App) -> gpui::AnyElement {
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
        view.into_any_element()
    }

    /// Whether any scope lists a session this screen could draw, ignoring the
    /// search box and the filter.
    fn has_sessions(&self) -> bool {
        self.live
            .sessions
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

    fn rows(
        &self,
        projects: &[Project],
        history: &[(Scope, SessionView)],
    ) -> (Vec<TreeRow<Row>>, TreeCounts) {
        // All lists what Home's ACTIVITY does: live sessions, then this host's
        // history. Running and Needs you read facts only a live row carries.
        // A live child's parent may still exist only in the history.
        let saved = session_tree::saved_sessions(history);
        let needle = self.query.trim().to_lowercase();
        let filtering = !needle.is_empty() || self.filter != Filter::All;
        let make_row = |scope: &Scope, session: &SessionView, lineage: &SessionView, live: bool| {
            let id = &session.id;
            let project_path = scope.project.display().to_string();
            let title = if session.title.is_empty() {
                id.clone()
            } else {
                session.title.clone()
            };
            // A defined project's name says more than its folder's.
            let owner = ox_desk_core::projects::owner(projects, &scope.project);
            let project = owner
                .map(|project| project.name.clone())
                .or_else(|| {
                    scope
                        .project
                        .file_name()
                        .map(|name| name.to_string_lossy().into_owned())
                })
                .unwrap_or_else(|| project_path.clone());
            let route = scope.route.label();
            let waiting = live
                && self
                    .live
                    .waiting
                    .get(scope)
                    .is_some_and(|waiting| waiting.contains(id));
            let text_matches = catalog_rows::activity_matches(
                &needle,
                [
                    title.as_str(),
                    id.as_str(),
                    &project_path,
                    &project,
                    owner.and_then(|p| p.repository.as_deref()).unwrap_or(""),
                    &route,
                    scope.route.runtime.name(),
                ],
            );
            let transcript_matched = !needle.is_empty()
                && self.transcript_query == needle
                && self
                    .transcript_hits
                    .iter()
                    .any(|h| h.scope == *scope && h.thread_id == *id);
            // The filter reads the same signed status and waiting set the row
            // draws, never anything this screen inferred.
            let matched = (live || self.filter == Filter::All)
                && (text_matches || transcript_matched)
                && self.filter.keeps(&session.status, waiting);
            let (role, origin) = session_tree::classify_session(lineage);
            let parent = session_tree::parent_lookup(
                scope,
                origin.as_ref(),
                session_tree::session_parent_id(lineage),
            );
            // History can still say running after the turn finished.
            let status = if live { &session.status } else { "idle" };
            let running = !waiting && status == "running";
            let row = Row {
                scope: scope.clone(),
                id: id.clone(),
                title: title.clone(),
                project,
                route,
                status: status.to_owned(),
                updated_at: session.updated_at,
                waiting,
            };
            let updated_at = row.updated_at;
            TreeInput {
                key: (scope.clone(), id.clone()),
                item: row,
                title,
                role,
                parent,
                updated_at,
                running,
                waiting,
                matched,
            }
        };
        let mut inputs = Vec::new();
        let live_sessions = self.state.shows_rows().then_some(&self.live.sessions);
        for (scope, sessions) in live_sessions.into_iter().flatten() {
            for (id, session) in sessions {
                if self.archived_id(scope, id) {
                    continue;
                }
                let lineage = saved
                    .get(&(scope, id.as_str()))
                    .map_or(session, |previous| {
                        session_tree::child_record(scope, Some(session), previous)
                    });
                inputs.push(make_row(scope, session, lineage, true));
            }
        }
        if self.filter == Filter::All {
            let listed: HashSet<_> = inputs.iter().map(|input| input.key.clone()).collect();
            inputs.extend(
                saved
                    .iter()
                    .filter(|((scope, id), _)| {
                        !self.archived_id(scope, id)
                            && !listed.contains(&((*scope).clone(), (*id).to_owned()))
                    })
                    .map(|((scope, _), row)| make_row(scope, row, row, false)),
            );
            if !needle.is_empty() && self.transcript_query == needle {
                let mut seen: HashSet<_> = inputs.iter().map(|i| i.key.clone()).collect();
                for hit in &self.transcript_hits {
                    if self.archived_id(&hit.scope, &hit.thread_id)
                        || !seen.insert((hit.scope.clone(), hit.thread_id.clone()))
                    {
                        continue;
                    }
                    let synth = SessionView {
                        id: hit.thread_id.clone(),
                        title: hit.title.clone(),
                        parent: hit.parent_thread_id.clone(),
                        status: "idle".into(),
                        updated_at: hit.updated_at,
                        capabilities: vec!["open".into()],
                        detail: if hit.worker {
                            serde_json::json!({ "worker": true })
                        } else {
                            serde_json::Value::Null
                        },
                    };
                    inputs.push(make_row(&hit.scope, &synth, &synth, false));
                }
            }
        }
        session_tree::add_anchors(
            &mut inputs,
            saved,
            |scope, row| {
                !self.archived_id(scope, &row.id)
                    && row.capabilities.iter().any(|cap| cap == "open")
            },
            |scope, row| Some(make_row(scope, row, row, false)),
        );
        session_tree::build_tree(inputs, self.sort, filtering, &self.fold)
    }
}

fn render_snippet_text(
    palette: Palette,
    hit: &ox_desk_core::transcript_search::TranscriptSearchHit,
) -> gpui::Div {
    let hl: Vec<_> = hit
        .highlights
        .iter()
        .filter(|sp| {
            sp.start < sp.end
                && sp.end <= hit.snippet.len()
                && hit.snippet.is_char_boundary(sp.start)
                && hit.snippet.is_char_boundary(sp.end)
        })
        .map(|sp| {
            (
                sp.start..sp.end,
                HighlightStyle {
                    color: Some(rgb(palette.accent).into()),
                    font_weight: Some(FontWeight::SEMIBOLD),
                    ..Default::default()
                },
            )
        })
        .collect();
    div()
        .flex_1()
        .min_w_0()
        .truncate()
        .text_xs()
        .text_color(rgb(palette.muted))
        .child(StyledText::new(hit.snippet.clone()).with_highlights(hl))
}

fn render_snippet_line(
    palette: Palette,
    hit: &ox_desk_core::transcript_search::TranscriptSearchHit,
) -> gpui::Div {
    div()
        .pl(px(22.))
        .min_w_0()
        .child(render_snippet_text(palette, hit))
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

/// How long ago an idle row changed, where a live one shows its pill.
pub(crate) fn row_age(palette: Palette, updated_at: i64, cx: &App) -> Option<gpui::Div> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_secs() as i64);
    (updated_at > 0).then(|| {
        div()
            .flex_shrink_0()
            .font_family(cx.theme().mono_font_family.clone())
            .text_xs()
            .text_color(rgb(palette.muted))
            .child(crate::all_hosts::age(now - updated_at))
    })
}

/// A row's pill, or its age while it is idle.
pub(crate) fn status_or_age(
    palette: Palette,
    status: ProjectStatus,
    updated_at: i64,
    cx: &App,
) -> Option<gpui::Div> {
    match status_badge(status) {
        Some((tone, text)) => Some(arcade::status_pill(palette, tone, text, cx)),
        None => row_age(palette, updated_at, cx),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ox_desk_core::runtime::Route;

    fn live(event: LiveCatalogEvent) -> CatalogEvent {
        CatalogEvent::Live(Box::new(event))
    }

    #[test]
    fn requests_are_known_after_a_whole_snapshot_and_after_each_whole_change() {
        let scope = Scope {
            project: "/work".into(),
            route: Route::CODEX_SUBSCRIPTION,
        };
        let waiting = |ids: &[&str]| {
            live(LiveCatalogEvent::Waiting(
                scope.clone(),
                ids.iter().map(|id| (*id).to_owned()).collect(),
            ))
        };
        let draft = || live(LiveCatalogEvent::DraftWaiting(scope.clone(), false));
        let reset = || live(LiveCatalogEvent::Reset);
        let mut whole = false;
        // A snapshot in several batches: until the last, nothing may seem to wait.
        assert!(!requests_known(&mut whole, &[reset(), draft()]));
        assert!(!requests_known(
            &mut whole,
            &[live(LiveCatalogEvent::Replace(scope.clone(), vec![]))]
        ));
        assert!(!requests_known(
            &mut whole,
            &[CatalogEvent::RequestsChanged]
        ));
        assert!(requests_known(
            &mut whole,
            &[waiting(&["a"]), CatalogEvent::SnapshotComplete]
        ));
        // Answered elsewhere: one change, whole or split over two batches.
        assert!(requests_known(
            &mut whole,
            &[draft(), waiting(&[]), CatalogEvent::RequestsChanged]
        ));
        assert!(!requests_known(&mut whole, &[draft()]));
        assert!(requests_known(
            &mut whole,
            &[waiting(&["b"]), CatalogEvent::RequestsChanged]
        ));
        // The next change has begun behind this one.
        assert!(!requests_known(
            &mut whole,
            &[CatalogEvent::RequestsChanged, draft()]
        ));
        // Changes to rows say nothing about requests.
        assert!(!requests_known(
            &mut whole,
            &[live(LiveCatalogEvent::Replace(scope.clone(), vec![]))]
        ));
        // Another snapshot starts over.
        assert!(!requests_known(
            &mut whole,
            &[CatalogEvent::SnapshotComplete, reset(), draft()]
        ));
        assert!(!whole);
    }
}
