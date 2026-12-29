//! Paged native metadata and the merged navigation index. Opening a row is the only
//! operation here that creates a project workbench.
use super::*;
use crate::sidebar_state::{GroupingMode, ThreadMetaKey};
use ox_desk_core::host_protocol::{Scope as HostScope, SessionOutcome, SessionResult};
use ox_desk_core::origin::{
    LinkedWorkerSession, LinkedWorkerSummary, Origin, Relation, linked_worker_roster,
};
use ox_desk_core::runtime::Runtime;
use std::{
    collections::{HashMap, HashSet},
    hash::Hash,
    path::Path,
};

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct Scope {
    pub runtime: Runtime,
    pub api: bool,
}
impl From<&Route> for Scope {
    fn from(route: &Route) -> Self {
        Self {
            runtime: route.runtime,
            api: route.is_api(),
        }
    }
}
impl Scope {
    pub(super) fn saved_route(
        self,
        row: &ThreadRow,
        aliases: &[String],
        provider: Option<&str>,
    ) -> Option<Route> {
        match self.runtime {
            Runtime::Claude => row.saved_runtime_route(aliases).filter(|r| self.matches(r)),
            Runtime::Codex if !self.api && row.model_provider == "openai" => {
                Some(Route::CODEX_SUBSCRIPTION)
            }
            Runtime::Codex if self.api && provider == Some(&row.model_provider) => row
                .model
                .as_ref()
                .filter(|m| aliases.contains(m))
                .cloned()
                .map(Route::codex_api),
            Runtime::Antigravity if !self.api && row.model_provider == "antigravity" => {
                Some(Runtime::Antigravity.route(None))
            }
            _ => None,
        }
    }

    pub fn matches(self, route: &Route) -> bool {
        self.runtime == route.runtime && self.api == route.is_api()
    }
}

#[derive(Clone, Copy)]
pub(super) enum Location {
    Live(usize, usize),
    Saved(usize),
    Hosted(usize),
    PinnedCache(usize),
}

#[derive(Clone, PartialEq)]
pub(super) struct Saved {
    pub row: ThreadRow,
    pub scope: Scope,
    origin: Option<Box<Origin>>,
    /// The exact route when the host marked this history row openable.
    available_route: Option<Route>,
}
impl From<platform::DiscoveredSession> for Saved {
    fn from(session: platform::DiscoveredSession) -> Self {
        Self {
            row: session.row,
            scope: (&session.scope.route).into(),
            origin: session.origin,
            available_route: session.available.then_some(session.scope.route),
        }
    }
}

#[derive(PartialEq)]
struct Hosted {
    saved: Saved,
    route: Route,
    status: String,
    /// The model the runtime confirmed, once it has answered.
    actual_model: Option<String>,
    result: Option<SessionResult>,
    /// Jobs this session dispatched to linked worker hosts, from its compact
    /// catalog roster. Older hosts send none.
    linked: Vec<LinkedWorkerSummary>,
}
impl Hosted {
    fn from_view(
        scope: &ox_desk_core::host_protocol::Scope,
        view: &ox_desk_core::host_protocol::SessionView,
    ) -> Option<Self> {
        if view.detail["owned"] != true {
            return None;
        }
        let row = ox_desk_core::store::replica::row(view)?;
        if row.cwd != scope.project {
            return None;
        }
        Some(Self {
            saved: Saved {
                row,
                scope: (&scope.route).into(),
                origin: serde_json::from_value(view.detail["origin"].clone()).ok(),
                available_route: None,
            },
            route: scope.route.clone(),
            status: view.status.clone(),
            actual_model: view.detail["worker_model"]["actual_model"]
                .as_str()
                .or_else(|| view.detail["worker_marks"]["actual_model"].as_str())
                .map(str::to_owned),
            result: view.last_result(),
            linked: linked_worker_roster(&view.detail["linked_workers"]),
        })
    }
}
#[derive(Debug, PartialEq, Eq)]
pub(super) struct PaneCatalogVersion {
    pub(super) pane: usize,
    revision: u64,
}

impl PaneCatalogVersion {
    fn capture(pane: usize, store: &ox_desk_core::store::Store) -> Self {
        Self {
            pane,
            revision: store.catalog_revision(),
        }
    }
}

#[derive(PartialEq, Eq)]
pub(super) struct IndexState {
    revision: usize,
    query: String,
    host: String,
    selected: Option<WorkerKey>,
    project: Option<crate::defined::Group>,
    fleet: bool,
}

#[derive(Default)]
pub(super) struct Discovery {
    pub rows: Vec<Saved>,
    /// Locate historical routes without scanning the full catalog for each sidebar row.
    historical_by_id: Vec<usize>,
    hosted: Vec<Hosted>,
    /// Index into `hosted` by thread ID so `route_status` and `archived` avoid O(H) linear scans.
    hosted_by_id: HashMap<String, Vec<usize>>,
    pub pinned_cache: Vec<Saved>,
    // Cold host rows carry worker updates even before native discovery supplies their titles.
    worker_notices: HashMap<ox_desk_core::host_protocol::Scope, HashMap<String, String>>,
    archived: HashMap<ox_desk_core::host_protocol::Scope, HashSet<String>>,
    /// Folders whose unsent first message waits for an approval.
    drafts_waiting: HashSet<HostScope>,
    /// The live list is current. After a disconnect it keeps its last rows.
    connected: bool,
    watch: Option<platform::CatalogWatch>,
    pub revision: usize,
    pub indexed: Option<IndexState>,
    selected_row: Option<usize>,
    pub pending: usize,
    /// The last discovery failure, so a later success can clear the banner it raised.
    pub error: Option<String>,
    removed: HashMap<Scope, HashMap<PathBuf, HashSet<String>>>,
    /// Explicit fold choices for parent rows, by project, runtime, billing and thread id (`true` = expanded, `false` = collapsed).
    pub fold_overrides: HashMap<WorkerKey, bool>,
    /// Day groups the user folded in the sidebar.
    pub folded_days: HashSet<Option<chrono::NaiveDate>>,
    /// Each indexed child's parent, by its catalog identity, from the last index.
    pub parents: HashMap<WorkerKey, WorkerKey>,
    /// Ancestors of the currently selected thread from the last index, used to auto-expand its branch.
    pub selected_ancestors: HashSet<WorkerKey>,
    /// The projects this host defines; None for a host without them, which keeps one
    /// header per folder.
    pub defined: Option<crate::defined::Defined>,
    /// Counts behind the sidebar filter chips, computed over the deduplicated
    /// catalog before the `is:` status filter narrows it. Cached so switching a
    /// chip cannot change the other chips' numbers.
    pub filter_counts: FilterCounts,
    /// Bumped by every listing and edit, so a slower answer cannot replace a newer one.
    pub defined_request: u64,
    /// A repair of the host's projects file from this window, and its notes.
    pub repair: crate::defined::Repair,
    pub thread_ask: Option<ThreadRouteAsk>,
    /// When the window last asked the host for its defined projects on activation.
    pub defined_refreshed: Option<std::time::Instant>,
}

/// A route choice for a new thread in an existing folder or a new scratch folder.
#[derive(Clone)]
pub(super) struct ThreadRouteAsk {
    pub report: Option<ox_desk_core::error_report::ErrorReport>,
    pub project: Option<PathBuf>,
    pub scoped: bool,
    pub unavailable: Option<Route>,
}

/// What a parent session has under it, counted over all descendants.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Tree {
    /// Direct children.
    pub children: usize,
    /// Total descendants at every depth.
    pub descendants: usize,
    pub running: usize,
    pub waiting: usize,
    /// Newest activity timestamp among descendants.
    pub latest_activity: i64,
    /// The first running descendant, in catalog order.
    pub first_running: Option<ParentLink>,
}

/// Mirror the catalog's runtime and billing identity when reading worker metadata.
type WorkerKey = (PathBuf, Scope, String);

/// Tree counts for every parent in the navigation index.
/// Set by `index_catalog`; read by the workbench activity line and the sidebar rows.
#[derive(Default)]
pub(crate) struct WorkerIndex {
    pub trees: HashMap<WorkerKey, Tree>,
    pub parents: HashMap<WorkerKey, ParentLink>,
    pub origins: HashMap<WorkerKey, Origin>,
    pub native_results: HashMap<WorkerKey, Vec<WorkerRow>>,
    pub results: HashMap<(HostScope, String), Vec<WorkerRow>>,
}

#[derive(Clone, PartialEq)]
pub(crate) struct WorkerRow {
    pub target: ParentLink,
    pub status: &'static str,
    pub active: bool,
    pub billing: String,
    pub access: String,
    pub model: Option<String>,
}

fn worker_status(status: &str, result: Option<&SessionResult>) -> &'static str {
    match status {
        "needs_input" => "Needs you",
        "running" => "Running",
        "queued" => "Queued",
        "failed" => "Failed",
        "interrupted" => "Interrupted",
        _ => match result.map(|result| result.outcome) {
            Some(SessionOutcome::Completed) => "Completed",
            Some(SessionOutcome::Failed) => "Failed",
            Some(SessionOutcome::Stopped) => "Stopped",
            None => "Open",
        },
    }
}

/// Where a worker's recorded parent lives. The origin stamp carries the parent's
/// full host scope and session key, so navigation works across projects, routes
/// and filtered views without looking the parent up in the child's project.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ParentLink {
    pub project: PathBuf,
    /// The exact parent route when the host recorded a hosted parent scope.
    pub route: Option<Route>,
    pub id: String,
    /// The parent's title when it is visible in the current index.
    pub title: Option<String>,
}
impl ParentLink {
    /// A launch stamp names its parent. Handoffs record a source rather than a
    /// worker parent and keep their existing presentation.
    pub(super) fn from_origin(origin: &Origin) -> Option<Self> {
        if origin.relation == Relation::Handoff
            || origin.handoff.is_some()
            || origin.linked.is_some()
        {
            return None;
        }
        let id = origin.parent.session.clone()?;
        let (project, route) = match &origin.parent.scope {
            Some(scope) => (scope.project.clone(), Some(scope.route.clone())),
            // A terminal parent has no host scope. Its project and native ID still
            // let a same-project catalog row resolve it.
            None => (origin.parent.project.clone(), None),
        };
        Some(Self {
            project,
            route,
            id,
            title: None,
        })
    }

    /// A hosted lead can be opened from its stamp even before its row arrives.
    /// A terminal lead needs the index to resolve one concrete, matching route.
    pub(crate) fn navigable(origin: &Origin, indexed: Option<&Self>) -> Option<Self> {
        let recorded = Self::from_origin(origin)?;
        let indexed = indexed.filter(|link| {
            link.project == recorded.project
                && link.id == recorded.id
                && link
                    .route
                    .as_ref()
                    .is_some_and(|route| match &recorded.route {
                        Some(exact) => route == exact,
                        None => origin
                            .parent
                            .runtime
                            .is_none_or(|runtime| runtime == route.runtime),
                    })
        });
        indexed
            .cloned()
            .or_else(|| recorded.route.is_some().then_some(recorded))
    }
}
/// A hosted launch stamp names an exact route. A terminal stamp names its checkout.
type ProjectParentKey = (PathBuf, String, Option<Runtime>);

fn resolve_parent_key<'a, K: ?Sized>(
    parent: &ParentLink,
    runtime: Option<Runtime>,
    by_route: &HashMap<(PathBuf, Route, String), &'a K>,
    by_project: &HashMap<ProjectParentKey, Option<&'a K>>,
) -> Option<&'a K> {
    if let Some(route) = &parent.route {
        by_route
            .get(&(parent.project.clone(), route.clone(), parent.id.clone()))
            .copied()
    } else {
        by_project
            .get(&(parent.project.clone(), parent.id.clone(), runtime))
            .copied()
            .flatten()
    }
}

fn resolve_native_parent<'a, K>(
    project: &Path,
    scope: Scope,
    id: &str,
    by_scope: &HashMap<(PathBuf, Scope, String), &'a K>,
    by_runtime: &HashMap<(Runtime, String), Option<&'a K>>,
) -> Option<&'a K> {
    by_scope
        .get(&(project.to_path_buf(), scope, id.to_owned()))
        .copied()
        .or_else(|| {
            by_runtime
                .get(&(scope.runtime, id.to_owned()))
                .copied()
                .flatten()
        })
}

/// Collects every ancestor of `start`, bounded by `parents.len()` so a malformed cycle terminates.
pub(super) fn ancestor_chain(
    parents: &HashMap<WorkerKey, WorkerKey>,
    start: WorkerKey,
) -> HashSet<WorkerKey> {
    let mut ancestors = HashSet::new();
    let mut at = start;
    for _ in 0..parents.len() {
        let Some(parent) = parents.get(&at).cloned() else {
            break;
        };
        if !ancestors.insert(parent.clone()) {
            break;
        }
        at = parent;
    }
    ancestors
}

/// Emit `root` and, while its branch is expanded, every worker and subagent under it,
/// depth first, one level deeper per generation. Each child list is taken out of
/// `children`, so a malformed parent cycle cannot repeat a row.
fn walk_branch<K: Copy + Eq + Hash, N: Copy>(
    root: N,
    node: impl Fn(&N) -> (K, i64),
    children: &mut HashMap<K, Vec<N>>,
    expanded: impl Fn(K) -> bool,
    mut emit: impl FnMut(K, i64, usize, bool),
) {
    let (key, timestamp) = node(&root);
    let mut stack = vec![(key, timestamp, 0, true)];
    while let Some((key, timestamp, depth, is_last_child)) = stack.pop() {
        emit(key, timestamp, depth, is_last_child);
        if !expanded(key) {
            continue;
        }
        if let Some(next) = children.remove(&key) {
            let count = next.len();
            stack.extend(next.iter().enumerate().rev().map(|(idx, child)| {
                let (key, timestamp) = node(child);
                (key, timestamp, depth + 1, idx + 1 == count)
            }));
        }
    }
}

/// A node in the sidebar's worker tree: a catalog row, or the `index`th job its
/// lead `K` dispatched to a linked worker host. Linked jobs are leaves.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum Branch<K> {
    Thread(K),
    Linked(K, usize),
}

/// Whether a linked job counts as running or waiting in its lead's branch badge.
fn linked_activity(worker: &LinkedWorkerSummary) -> (bool, bool) {
    let waiting = worker.status == "waiting_for_operator";
    let running = !waiting && ox_desk_core::worker_roster::linked_active(&worker.status);
    (running, waiting)
}

/// The linked jobs to nest under a lead. A job whose receiving session is
/// already a row of this catalog shows there instead, so it is not listed twice.
pub(super) fn linked_children(
    roster: &[LinkedWorkerSummary],
    present: impl Fn(&LinkedWorkerSummary, &LinkedWorkerSession) -> bool,
) -> Vec<&LinkedWorkerSummary> {
    roster
        .iter()
        .filter(|worker| worker.target.as_ref().is_none_or(|t| !present(worker, t)))
        .collect()
}

/// Count a lead's linked jobs into its branch totals.
fn add_linked(tree: &mut Tree, workers: &[&LinkedWorkerSummary]) {
    for worker in workers {
        let (running, waiting) = linked_activity(worker);
        tree.children += 1;
        tree.descendants += 1;
        tree.running += usize::from(running);
        tree.waiting += usize::from(waiting);
    }
}

/// The tree the sidebar lays out: each parent's catalog children, then the jobs
/// it dispatched to linked hosts (`linked[parent]` of them), which fold with it.
pub(super) fn nest_linked<K: Copy + Eq + Hash>(
    children: impl IntoIterator<Item = (K, Vec<(K, i64)>)>,
    linked: impl IntoIterator<Item = (K, usize)>,
) -> HashMap<Branch<K>, Vec<(Branch<K>, i64)>> {
    let mut tree: HashMap<Branch<K>, Vec<_>> = HashMap::new();
    for (parent, kids) in children {
        tree.entry(Branch::Thread(parent))
            .or_default()
            .extend(kids.into_iter().map(|(k, ts)| (Branch::Thread(k), ts)));
    }
    for (lead, count) in linked {
        tree.entry(Branch::Thread(lead))
            .or_default()
            .extend((0..count).map(|i| (Branch::Linked(lead, i), 0)));
    }
    tree.retain(|_, kids| !kids.is_empty());
    tree
}

/// One row of the Recent (timeline) sidebar.
#[derive(Debug, PartialEq)]
pub(super) enum TimelineRow<K, D> {
    Day {
        day: D,
        count: usize,
        folded: bool,
    },
    Thread {
        key: K,
        timestamp: i64,
        depth: usize,
        is_last_child: bool,
    },
}

/// Lay out Recent: leads (`roots`, newest first) grouped by day, each followed by its
/// nested workers and subagents. Recent once listed every worker flat beside its
/// lead while Folders nested them, so nesting looked like it kept regressing
/// whenever the sidebar was on Recent. Both views now nest the same way.
pub(super) fn timeline_rows<K: Copy + Eq + Hash, N: Copy, D: Copy + PartialEq>(
    roots: &[N],
    node: impl Fn(&N) -> (K, i64) + Copy,
    children: &mut HashMap<K, Vec<N>>,
    day_of: impl Fn(i64) -> D,
    folded_day: impl Fn(&D) -> bool,
    expanded: impl Fn(K) -> bool + Copy,
) -> Vec<TimelineRow<K, D>> {
    let mut rows = Vec::new();
    for group in roots.chunk_by(|a, b| day_of(node(a).1) == day_of(node(b).1)) {
        let day = day_of(node(&group[0]).1);
        let folded = folded_day(&day);
        rows.push(TimelineRow::Day {
            day,
            count: group.len(),
            folded,
        });
        if folded {
            continue;
        }
        for &root in group {
            walk_branch(
                root,
                node,
                children,
                expanded,
                |key, timestamp, depth, last| {
                    rows.push(TimelineRow::Thread {
                        key,
                        timestamp,
                        depth,
                        is_last_child: last,
                    })
                },
            );
        }
    }
    rows
}

/// Whether a parent row's worker/subagent branch should be expanded.
///
/// Branches start collapsed by default so leads stay easy to scan. They expand
/// automatically while filtering, when a descendant needs user input, or when
/// the currently selected session sits inside the branch — unless the user
/// explicitly toggled that parent.
pub(super) fn branch_expanded(
    overrides: &HashMap<WorkerKey, bool>,
    key: &WorkerKey,
    tree: &Tree,
    selected_ancestors: &HashSet<WorkerKey>,
    filtering: bool,
) -> bool {
    if filtering {
        return true;
    }
    if let Some(&explicit) = overrides.get(key) {
        return explicit;
    }
    tree.waiting > 0 || selected_ancestors.contains(key)
}

/// Explicitly unfolds every ancestor of `start`. Returns whether any override changed.
/// Bounded by the parent map's size, so a malformed parent cycle cannot spin.
fn unfold_ancestors(
    parents: &HashMap<WorkerKey, WorkerKey>,
    overrides: &mut HashMap<WorkerKey, bool>,
    start: WorkerKey,
) -> bool {
    let mut unfolded = false;
    for parent in ancestor_chain(parents, start) {
        if overrides.insert(parent, true) != Some(true) {
            unfolded = true;
        }
    }
    unfolded
}

/// The identity of one catalog row: project, scope, thread id and provider.
type Key = (PathBuf, Scope, String, String);

/// One deduplicated sidebar row before parent links are resolved.
struct Indexed {
    order: (i64, u128),
    loc: Location,
    parent: Option<String>,
    worker: bool,
    route: Option<Route>,
    /// Route computed by `project_row_state` for the winning `loc` (before
    /// `Location::Saved::available_route` override), kept so later passes avoid
    /// recomputing `project_row_state`.
    row_route: Option<Route>,
    /// Status computed by `project_row_state` for the winning `loc`, kept so
    /// later passes avoid recomputing `status_at`.
    status: Option<&'static str>,
    quality: (bool, bool, bool, bool, bool, bool, i64),
    origin: Option<Origin>,
    result: Option<(HostScope, SessionResult)>,
    matched: bool,
    linked: Vec<LinkedWorkerSummary>,
}

impl Indexed {
    fn subordinate(&self) -> bool {
        self.origin
            .as_ref()
            .map_or(self.worker || self.parent.is_some(), |origin| {
                origin.relation != Relation::Handoff && origin.handoff.is_none()
            })
    }

    fn merge(&mut self, mut incoming: Self) {
        // Display quality and activity can differ across catalogs. Preserve
        // the host stamp even when a native row has a better title.
        let order = self.order.max(incoming.order);
        let matched = self.matched || incoming.matched;
        let worker = self.worker || incoming.worker;
        if incoming.quality > self.quality {
            std::mem::swap(self, &mut incoming);
        }
        self.order = order;
        self.matched = matched;
        self.worker = worker;
        self.parent = self.parent.take().or(incoming.parent);
        self.route = self.route.take().or(incoming.route);
        self.origin = self.origin.take().or(incoming.origin);
        if self.linked.is_empty() {
            self.linked = incoming.linked;
        }
        if incoming.result.as_ref().is_some_and(|(_, incoming)| {
            self.result
                .as_ref()
                .is_none_or(|(_, current)| incoming.completed_at > current.completed_at)
        }) {
            self.result = incoming.result;
        }
    }
}

impl Discovery {
    pub(super) fn all(&self) -> impl Iterator<Item = &Saved> {
        self.hosted.iter().map(|h| &h.saved).chain(&self.rows)
    }
    /// Count of sessions waiting on operator input in `(project, route)`, from the live catalog.
    pub(super) fn waiting_count(&self, project: &Path, route: &Route) -> usize {
        self.hosted
            .iter()
            .filter(|h| {
                h.saved.row.cwd == project && &h.route == route && h.status == "needs_input"
            })
            .count()
    }
    /// What this host's threads are doing, for the Home scene. Nothing while the host is
    /// offline: its last answer may no longer be true.
    pub(super) fn fleet(&self) -> ox_desk_core::home_scene::Fleet {
        let mut fleet = ox_desk_core::home_scene::Fleet::default();
        if !self.connected {
            return fleet;
        }
        fleet.waiting = self.drafts_waiting.len();
        for h in &self.hosted {
            let archived = self.archived.iter().any(|(origin, ids)| {
                origin.route == h.route
                    && origin.project == h.saved.row.cwd
                    && ids.contains(&h.saved.row.id)
            });
            match h.status.as_str() {
                "running" if !archived => fleet.live += 1,
                "needs_input" => fleet.waiting += 1,
                _ => {}
            }
        }
        fleet
    }
    /// Fold or unfold one day group of the sidebar.
    pub(super) fn toggle_day(&mut self, day: Option<chrono::NaiveDate>) {
        if !self.folded_days.remove(&day) {
            self.folded_days.insert(day);
        }
        self.revision += 1;
    }
    /// Fold or unfold a parent's children in the sidebar, flipping its current effective state.
    pub(super) fn toggle(&mut self, key: WorkerKey, currently_expanded: bool) {
        self.fold_overrides.insert(key, !currently_expanded);
        self.revision += 1;
    }
    pub(super) fn is_branch_expanded(&self, key: &WorkerKey, tree: &Tree, filtering: bool) -> bool {
        branch_expanded(
            &self.fold_overrides,
            key,
            tree,
            &self.selected_ancestors,
            filtering,
        )
    }
    pub(super) fn worker_notice(&self, project: &Path, route: &Route, id: &str) -> Option<&str> {
        let scope = ox_desk_core::host_protocol::Scope {
            project: project.to_owned(),
            route: route.clone(),
        };
        self.worker_notices.get(&scope)?.get(id).map(String::as_str)
    }
    /// Take one event of the live list. Returns whether anything shown from it changed.
    fn live_event(&mut self, event: platform::CatalogEvent) -> bool {
        let connected = !matches!(event, platform::CatalogEvent::Disconnected(_));
        let switched = std::mem::replace(&mut self.connected, connected) != connected;
        self.apply_live(event) || switched
    }
    fn apply_live(&mut self, event: platform::CatalogEvent) -> bool {
        use platform::CatalogEvent;
        let summary = |view: &ox_desk_core::host_protocol::SessionView| {
            let event = &view.detail["worker_notice"];
            let job = event["job_id"].as_u64()?;
            let status = event["status"].as_str()?.replace('_', " ");
            Some(match event["host"].as_str() {
                Some(host) => format!("Worker #{job} {status} on {host}"),
                None => format!("Worker #{job} {status}"),
            })
        };
        match event {
            CatalogEvent::Defined(defined) => {
                self.defined_request = self.defined_request.wrapping_add(1);
                crate::defined::take_listing(&mut self.defined, defined)
            }
            CatalogEvent::Projects(_)
            | CatalogEvent::NoHostStatus
            | CatalogEvent::Host(_)
            | CatalogEvent::Waiting(..)
            | CatalogEvent::Disconnected(_)
            | CatalogEvent::Notice(_) => false,
            CatalogEvent::DraftWaiting(scope, true) => self.drafts_waiting.insert(scope),
            CatalogEvent::DraftWaiting(scope, false) => self.drafts_waiting.remove(&scope),
            CatalogEvent::Reset => {
                let changed = !self.hosted.is_empty()
                    || !self.archived.is_empty()
                    || !self.drafts_waiting.is_empty()
                    || !self.worker_notices.is_empty();
                self.worker_notices.clear();
                self.drafts_waiting.clear();
                self.archived.clear();
                self.hosted.clear();
                self.hosted_by_id.clear();
                changed
            }
            CatalogEvent::Archived(scope, ids) => {
                if ids.is_empty() {
                    return self.archived.remove(&scope).is_some();
                }
                if self.archived.get(&scope) == Some(&ids) {
                    return false;
                }
                self.archived.insert(scope, ids);
                true
            }
            CatalogEvent::Replace(scope, views) => {
                let updates: HashMap<_, _> = views
                    .iter()
                    .filter_map(|v| Some((v.id.clone(), summary(v)?)))
                    .collect();
                let previous = self.worker_notices.remove(&scope).unwrap_or_default();
                let changed = previous != updates;
                if !updates.is_empty() {
                    self.worker_notices.insert(scope.clone(), updates);
                }
                let rows: Vec<_> = views
                    .iter()
                    .filter_map(|v| Hosted::from_view(&scope, v))
                    .collect();
                let matches =
                    |r: &Hosted| r.route == scope.route && r.saved.row.cwd == scope.project;
                if self.hosted.iter().filter(|r| matches(r)).eq(&rows) {
                    return changed;
                }
                self.hosted.retain(|r| !matches(r));
                self.hosted.extend(rows);
                self.index_hosted();
                true
            }
            CatalogEvent::Update(scope, view) => {
                let changed = if let Some(label) = summary(&view) {
                    let old = self
                        .worker_notices
                        .entry(scope.clone())
                        .or_default()
                        .insert(view.id.clone(), label.clone());
                    old.as_ref() != Some(&label)
                } else {
                    self.worker_notices
                        .get_mut(&scope)
                        .and_then(|rows| rows.remove(&view.id))
                        .is_some()
                };
                let Some(row) = Hosted::from_view(&scope, &view) else {
                    return changed;
                };
                if let Some(old) = self.hosted.iter_mut().find(|r| {
                    r.route == scope.route
                        && r.saved.row.cwd == scope.project
                        && r.saved.row.id == view.id
                }) {
                    if *old == row {
                        return changed;
                    }
                    *old = row;
                } else {
                    let index = self.hosted.len();
                    self.hosted_by_id
                        .entry(row.saved.row.id.clone())
                        .or_default()
                        .push(index);
                    self.hosted.push(row);
                }
                true
            }
        }
    }
    fn index_hosted(&mut self) {
        self.hosted_by_id.clear();
        for (i, h) in self.hosted.iter().enumerate() {
            self.hosted_by_id
                .entry(h.saved.row.id.clone())
                .or_default()
                .push(i);
        }
    }
    fn index_history(&mut self) {
        self.historical_by_id.clear();
        self.historical_by_id
            .extend((0..self.rows.len()).filter(|&i| self.rows[i].available_route.is_some()));
        self.historical_by_id
            .sort_unstable_by(|&a, &b| self.rows[a].row.id.cmp(&self.rows[b].row.id));
    }

    pub(super) fn historical_route(
        &self,
        project: &Path,
        scope: Scope,
        row: &ThreadRow,
    ) -> Option<&Route> {
        let first = self
            .historical_by_id
            .partition_point(|&i| self.rows[i].row.id < row.id);
        let mut candidates = self.historical_by_id[first..]
            .iter()
            .map(|&i| &self.rows[i])
            .take_while(|saved| saved.row.id == row.id)
            .filter(|saved| {
                saved.scope == scope
                    && saved.row.cwd == project
                    && saved.row.model_provider == row.model_provider
                    && saved.row.model == row.model
            })
            .filter_map(|saved| saved.available_route.as_ref());
        let route = candidates.next()?;
        candidates.all(|other| other == route).then_some(route)
    }

    pub(super) fn route_status(
        &self,
        project: &Path,
        scope: Scope,
        row: &ThreadRow,
    ) -> Option<(Route, Option<&'static str>)> {
        let indices = self.hosted_by_id.get(&row.id)?;
        let h = indices
            .iter()
            .filter_map(|&i| self.hosted.get(i))
            .find(|h| {
                h.saved.scope == scope
                    && h.saved.row.cwd == project
                    && h.saved.row.id == row.id
                    && h.saved.row.model_provider == row.model_provider
            })?;
        let status = match h.status.as_str() {
            "needs_input" => Some("Needs you"),
            "running" => Some("Running"),
            "failed" => Some("Error"),
            "interrupted" => Some("Interrupted"),
            "native_live" => Some(match h.route.runtime {
                Runtime::Codex => "Live in Codex",
                Runtime::Claude => "Live in Claude Code",
                Runtime::Antigravity => "Live in Antigravity",
                Runtime::OpenCode => "Live in OpenCode",
                Runtime::Oxa => "Live in Oxa",
            }),
            _ => None,
        };
        Some((h.route.clone(), status))
    }

    fn worker_results(
        &self,
        resolve_terminal: impl Fn(&Origin) -> Option<HostScope>,
    ) -> HashMap<(HostScope, String), Vec<WorkerRow>> {
        let mut workers = HashMap::<_, Vec<_>>::new();
        // A live entry supplies current status. Cold entries carry the same immutable
        // origin and should remain in their lead's Workers panel after a host restart.
        let mut present = HashSet::new();
        let mut ordered = Vec::new();
        for hosted in &self.hosted {
            if let Some(origin) = hosted.saved.origin.as_deref() {
                present.insert((&hosted.saved.row.cwd, &hosted.route, &hosted.saved.row.id));
                ordered.push((
                    &hosted.saved.row,
                    &hosted.route,
                    origin,
                    hosted.status.as_str(),
                    hosted.result.as_ref(),
                    hosted.actual_model.as_ref(),
                ));
            }
        }
        for saved in &self.rows {
            if let (Some(origin), Some(route)) =
                (saved.origin.as_deref(), saved.available_route.as_ref())
                && !present.contains(&(&saved.row.cwd, route, &saved.row.id))
            {
                ordered.push((&saved.row, route, origin, "saved", None, None));
            }
        }
        ordered.sort_by(|a, b| {
            b.0.updated_at
                .cmp(&a.0.updated_at)
                .then_with(|| a.0.id.cmp(&b.0.id))
        });
        for (row, route, origin, status, result, model) in ordered {
            if origin.relation != Relation::Worker || origin.linked.is_some() {
                continue;
            }
            let Some(session) = &origin.parent.session else {
                continue;
            };
            let Some(parent) = origin
                .parent
                .scope
                .clone()
                .or_else(|| resolve_terminal(origin))
            else {
                continue;
            };
            workers
                .entry((parent, session.clone()))
                .or_default()
                .push(WorkerRow {
                    target: ParentLink {
                        project: row.cwd.clone(),
                        route: Some(route.clone()),
                        title: Some(row.title().to_owned()),
                        id: row.id.clone(),
                    },
                    status: worker_status(status, result),
                    active: matches!(status, "queued" | "running" | "needs_input"),
                    billing: route.label(),
                    access: origin.ceiling.label(origin.runtime).to_owned(),
                    model: model.cloned(),
                });
        }
        workers
    }

    fn replace(&mut self, runtime: Runtime, api: Option<bool>, rows: Vec<Saved>) {
        self.rows.retain(|saved| {
            let belongs =
                saved.scope.runtime == runtime && api.is_none_or(|api| saved.scope.api == api);
            if belongs {
                self.removed
                    .entry(saved.scope)
                    .or_default()
                    .entry(saved.row.cwd.clone())
                    .or_default()
                    .insert(saved.row.id.clone());
            }
            !belongs
        });
        for saved in rows.into_iter().filter(|s| s.row.cwd.is_absolute()) {
            if let Some(ids) = self
                .removed
                .get_mut(&saved.scope)
                .and_then(|m| m.get_mut(&saved.row.cwd))
            {
                ids.remove(&saved.row.id);
            }
            self.rows.push(saved);
        }
        self.removed.retain(|_, projects| {
            projects.retain(|_, ids| !ids.is_empty());
            !projects.is_empty()
        });
        self.revision += 1;
    }

    fn removed(&self, project: &Path, scope: Scope, id: &str) -> bool {
        self.removed
            .get(&scope)
            .and_then(|projects| projects.get(project))
            .is_some_and(|ids| ids.contains(id))
    }
}

impl Host {
    pub(super) fn watch_sessions(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (watch, events) = match self.link.watch_catalog(false) {
            Ok(pair) => pair,
            Err(error) => {
                self.message = Some(error.to_string());
                return;
            }
        };
        self.discovery.watch = Some(watch);
        cx.spawn_in(window, async move |this, cx| {
            while let Ok(first) = events.recv_async().await {
                if this
                    .update_in(cx, |s, window, cx| {
                        let mut changed = false;
                        for event in std::iter::once(first).chain(events.try_iter()) {
                            if let platform::CatalogEvent::Notice(notice) = &event {
                                notice.show(&s.link, cx);
                            } else {
                                if let platform::CatalogEvent::Waiting(scope, ids) = &event {
                                    crate::app::notifications::resolved(&s.link, scope, ids, cx);
                                }
                                changed |= s.discovery.live_event(event);
                            }
                        }
                        if changed {
                            s.publish_defined(cx);
                            s.discovery.revision += 1;
                            if window.is_visible() {
                                cx.notify();
                            }
                        }
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
    }

    pub(super) fn start_discovery(&mut self, cx: &mut Context<Self>) {
        if self.discovery.pending != 0 {
            return;
        }
        self.discovery.pending = 1;
        self.refresh_defined(cx);
        let link = self.link.clone();
        let task = cx.background_spawn(async move { link.discover() });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |s, cx| {
                s.discovery.pending = 0;
                match result {
                    Ok((rows, errors)) => {
                        // A failure the user already saw is over once discovery works again.
                        if s.discovery
                            .error
                            .take()
                            .is_some_and(|e| s.message.as_ref() == Some(&e))
                        {
                            s.message = None;
                        }
                        let mut groups = HashMap::<(Runtime, Option<bool>), Vec<Saved>>::new();
                        for session in rows {
                            let runtime = session.scope.route.runtime;
                            let api = (runtime != Runtime::Claude)
                                .then_some(session.scope.route.is_api());
                            groups
                                .entry((runtime, api))
                                .or_default()
                                .push(session.into());
                        }
                        let sources = [
                            (Runtime::Claude, None),
                            (Runtime::Codex, Some(false)),
                            (Runtime::Codex, Some(true)),
                            (Runtime::Antigravity, Some(false)),
                            (Runtime::OpenCode, Some(true)),
                        ];
                        for (runtime, api) in sources {
                            let mut page = groups.remove(&(runtime, api)).unwrap_or_default();
                            // A failed source must not erase previously visible histories.
                            if !errors.is_empty() {
                                let seen: HashSet<_> = page
                                    .iter()
                                    .map(|r| {
                                        (
                                            r.row.cwd.clone(),
                                            r.scope,
                                            r.row.id.clone(),
                                            r.available_route.clone(),
                                        )
                                    })
                                    .collect();
                                for saved in &s.discovery.rows {
                                    let belongs = saved.scope.runtime == runtime
                                        && api.is_none_or(|api| saved.scope.api == api);
                                    if belongs
                                        && !seen.contains(&(
                                            saved.row.cwd.clone(),
                                            saved.scope,
                                            saved.row.id.clone(),
                                            saved.available_route.clone(),
                                        ))
                                    {
                                        page.push(saved.clone());
                                    }
                                }
                            }
                            s.discovery.replace(runtime, api, page);
                        }
                        s.discovery.index_history();
                        for message in errors {
                            eprintln!("Could not discover saved sessions: {message}");
                        }
                    }
                    Err(e) => {
                        let message = e.to_string();
                        s.discovery.error = Some(message.clone());
                        s.message = Some(message);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn archived(&self, project: &Path, scope: Scope, id: &str, cx: &App) -> bool {
        self.discovery.archived.iter().any(|(origin, ids)| {
            origin.project == project && scope.matches(&origin.route) && ids.contains(id)
        }) || (self.discovery.removed(project, scope, id)
            && !self.discovery.hosted_by_id.get(id).is_some_and(|indices| {
                indices
                    .iter()
                    .filter_map(|&i| self.discovery.hosted.get(i))
                    .any(|h| {
                        h.saved.row.id == id && h.saved.scope == scope && h.saved.row.cwd == project
                    })
            }))
            || self.panes.iter().any(|p| {
                let p = p.read(cx);
                p.project == project
                    && scope.matches(&p.route)
                    && p.store
                        .as_ref()
                        .is_some_and(|s| s.archived_threads().contains(id))
            })
    }

    pub(super) fn located<'a>(
        &'a self,
        loc: Location,
        cx: &'a App,
    ) -> Option<(&'a ThreadRow, &'a Path, Scope)> {
        match loc {
            Location::Live(pane, index) => {
                let pane = self.panes.get(pane)?.read(cx);
                let row = pane.store.as_ref()?.threads().get(index)?;
                let scope = Scope {
                    runtime: pane.route.runtime,
                    api: row.saved_claude_api().unwrap_or(pane.route.is_api()),
                };
                Some((row, &pane.project, scope))
            }
            Location::Hosted(index) => {
                let h = self.discovery.hosted.get(index)?;
                Some((&h.saved.row, &h.saved.row.cwd, h.saved.scope))
            }
            Location::Saved(index) => {
                let saved = self.discovery.rows.get(index)?;
                Some((&saved.row, &saved.row.cwd, saved.scope))
            }
            Location::PinnedCache(index) => {
                let saved = self.discovery.pinned_cache.get(index)?;
                Some((&saved.row, &saved.row.cwd, saved.scope))
            }
        }
    }

    pub(super) fn located_entry<'a>(
        &'a self,
        entry: &CatalogEntry,
        cx: &'a App,
    ) -> Option<(&'a ThreadRow, &'a Path, Scope)> {
        let CatalogEntry::Thread { loc, .. } = entry else {
            return None;
        };
        self.located(*loc, cx)
    }

    /// The launch stamp for an indexed row. Only host-owned sessions carry one.
    pub(super) fn origin_at(&self, loc: Location, cx: &App) -> Option<Origin> {
        match loc {
            Location::Live(pane, index) => {
                let pane = self.panes.get(pane)?.read(cx);
                let store = pane.store.as_ref()?;
                let row = store.threads().get(index)?;
                store.origin(&row.id).cloned()
            }
            Location::Hosted(index) => self
                .discovery
                .hosted
                .get(index)?
                .saved
                .origin
                .as_deref()
                .cloned(),
            Location::Saved(index) => self.discovery.rows.get(index)?.origin.as_deref().cloned(),
            Location::PinnedCache(index) => {
                let saved = self.discovery.pinned_cache.get(index)?;
                let key = ThreadMetaKey::new(
                    saved.row.cwd.clone(),
                    saved.scope.runtime,
                    saved.row.id.clone(),
                );
                self.sidebar.thread(&key)?.cached_origin.clone()
            }
        }
    }

    /// The model the runtime confirmed for an indexed row, when the host saw it.
    pub(super) fn actual_model_at(&self, loc: Location, cx: &App) -> Option<String> {
        match loc {
            Location::Live(pane, index) => {
                let pane = self.panes.get(pane)?.read(cx);
                let store = pane.store.as_ref()?;
                let row = store.threads().get(index)?;
                store.actual_model(&row.id).map(str::to_owned)
            }
            Location::Hosted(index) => self.discovery.hosted.get(index)?.actual_model.clone(),
            Location::Saved(_) | Location::PinnedCache(_) => None,
        }
    }

    /// The jobs an indexed row dispatched to linked worker hosts.
    fn linked_at(&self, loc: Location, cx: &App) -> Vec<LinkedWorkerSummary> {
        match loc {
            Location::Live(pane, index) => {
                let Some(pane) = self.panes.get(pane).map(|pane| pane.read(cx)) else {
                    return Vec::new();
                };
                pane.store
                    .as_ref()
                    .and_then(|store| {
                        let row = store.threads().get(index)?;
                        store.session_mark(&row.id, "linked_workers")
                    })
                    .map(linked_worker_roster)
                    .unwrap_or_default()
            }
            Location::Hosted(index) => self
                .discovery
                .hosted
                .get(index)
                .map(|hosted| hosted.linked.clone())
                .unwrap_or_default(),
            Location::Saved(_) | Location::PinnedCache(_) => Vec::new(),
        }
    }

    fn result_at(
        &self,
        loc: Location,
        row: &ThreadRow,
        cx: &App,
    ) -> Option<(HostScope, SessionResult)> {
        let (route, result) = match loc {
            Location::Live(pane, _) => {
                let pane = self.panes.get(pane)?.read(cx);
                (&pane.route, pane.store.as_ref()?.last_result(&row.id)?)
            }
            Location::Hosted(index) => {
                let hosted = self.discovery.hosted.get(index)?;
                (&hosted.route, hosted.result.as_ref()?)
            }
            Location::Saved(_) | Location::PinnedCache(_) => return None,
        };
        Some((
            HostScope {
                project: row.cwd.clone(),
                route: route.clone(),
            },
            result.clone(),
        ))
    }

    /// Find a session by its recorded identity, even when a search or status
    /// filter keeps it out of the rendered catalog. Discovery rows cover every
    /// project; open workbenches cover rows a scope has already loaded.
    pub(super) fn find_row(
        &self,
        project: &Path,
        id: &str,
        route: Option<&Route>,
        cx: &App,
    ) -> Option<(ThreadRow, Scope)> {
        for hosted in &self.discovery.hosted {
            if hosted.saved.row.cwd == project
                && hosted.saved.row.id == id
                && route.is_none_or(|route| hosted.route == *route)
            {
                return Some((hosted.saved.row.clone(), hosted.saved.scope));
            }
        }
        for saved in &self.discovery.rows {
            if saved.row.cwd == project
                && saved.row.id == id
                && route.is_none_or(|route| {
                    saved
                        .available_route
                        .as_ref()
                        .map_or_else(|| saved.scope.matches(route), |verified| route == verified)
                })
            {
                return Some((saved.row.clone(), saved.scope));
            }
        }
        for pane in &self.panes {
            let pane = pane.read(cx);
            if pane.project != project {
                continue;
            }
            let Some(store) = &pane.store else {
                continue;
            };
            let Some(row) = store.catalog_row(id) else {
                continue;
            };
            let scope = Scope {
                runtime: pane.route.runtime,
                api: row
                    .saved_claude_api()
                    .unwrap_or_else(|| pane.route.is_api()),
            };
            if route.is_none_or(|route| scope.matches(route)) {
                return Some((row.clone(), scope));
            }
        }
        None
    }

    /// Aggregate of everything under `key`, recording every parent that has children.
    fn walk_tree(
        &self,
        key: &Key,
        entries: &HashMap<Key, Indexed>,
        children: &HashMap<&Key, Vec<(&Key, i64, Location)>>,
        linked: &HashMap<&Key, Vec<&LinkedWorkerSummary>>,
        cx: &App,
        out: &mut HashMap<WorkerKey, Tree>,
    ) -> Tree {
        let mut total = Tree::default();
        for (child, ts, loc) in children.get(key).into_iter().flatten() {
            let child_entry = &entries[*child];
            let own = child_entry.status;
            let below = self.walk_tree(child, entries, children, linked, cx, out);
            let running = own == Some("Running");
            total.children += 1;
            total.descendants += 1 + below.descendants;
            total.running += below.running + usize::from(running);
            total.waiting += below.waiting + usize::from(own == Some("Needs you"));
            total.latest_activity = total.latest_activity.max(*ts).max(below.latest_activity);
            if running
                && total.first_running.is_none()
                && let Some((row, project, _)) = self.located(*loc, cx)
            {
                total.first_running = Some(ParentLink {
                    project: project.to_path_buf(),
                    route: child_entry.row_route.clone(),
                    id: row.id.clone(),
                    title: Some(row.title().to_owned()),
                });
            }
            if let Some(first) = below.first_running {
                total.first_running.get_or_insert(first);
            }
        }
        add_linked(
            &mut total,
            linked.get(key).map(Vec::as_slice).unwrap_or_default(),
        );
        if total.children > 0 {
            out.insert((key.0.clone(), key.1, key.2.clone()), total.clone());
        }
        total
    }

    /// Open a session from the sidebar index, unfolding its parent if needed.
    pub(super) fn open_thread(
        &mut self,
        owner: &Entity<Workbench>,
        link: ParentLink,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let project = link.project.clone();
        let id = link.id.clone();
        let pane = owner.read(cx);
        let selected = pane
            .store
            .as_ref()
            .and_then(|s| s.selected())
            .map(|id| (pane.project.clone(), (&pane.route).into(), id.to_owned()));
        // The target may be a worker folded under the session being viewed, or under
        // any other folded ancestor. Unfold the whole chain so its row shows.
        let mut unfolded = selected.is_some_and(|selected| {
            self.discovery.fold_overrides.insert(selected, true) != Some(true)
        });
        if let Some(route) = &link.route {
            unfolded |= unfold_ancestors(
                &self.discovery.parents,
                &mut self.discovery.fold_overrides,
                (project.clone(), route.into(), id.clone()),
            );
        }
        if unfolded {
            self.discovery.revision += 1;
            self.index_catalog(cx);
        }
        let mut found = self.find_row(&project, &id, link.route.as_ref(), cx);
        // The target may sit in a folded day group: open the groups and look again.
        if found.is_none() && !self.discovery.folded_days.is_empty() {
            self.discovery.folded_days.clear();
            self.discovery.revision += 1;
            self.index_catalog(cx);
            found = self.find_row(&project, &id, link.route.as_ref(), cx);
        }
        if let Some(route) = link.route {
            if let Some((row, _)) = found {
                self.show_thread(
                    HostScope { project, route },
                    Some(id),
                    Some(row),
                    window,
                    cx,
                );
                return;
            }
            // Discovery has not listed the parent yet. Its recorded scope is
            // enough to open the right workbench and select the session there.
            let row = ThreadRow {
                worker: true,
                parent_thread_id: None,
                agent_nickname: None,
                id,
                cwd: project.clone(),
                model_provider: String::new(),
                model: None,
                name: link.title,
                preview: String::new(),
                generated_title: None,
                updated_at: 0,
                status: None,
                unread: false,
                activity_order: 0,
            };
            self.open_catalog(project, row, route, window, cx);
        } else if let Some((row, scope)) = found {
            self.activate_row(project, scope, row, window, cx);
        }
    }

    pub(super) fn index_catalog(&mut self, cx: &mut App) {
        let versions: Vec<_> = self
            .panes
            .iter()
            .enumerate()
            .filter_map(|(i, p)| Some(PaneCatalogVersion::capture(i, p.read(cx).store.as_ref()?)))
            .collect();
        let raw_query = self.filter.read(cx).value().trim().to_lowercase();
        let active_selection = {
            let pane = self.panes[self.active].read(cx);
            pane.store
                .as_ref()
                .and_then(|s| s.selected())
                .map(|id| (pane.project.clone(), (&pane.route).into(), id.to_owned()))
        };
        let host = self
            .workspace
            .as_ref()
            .and_then(WeakEntity::upgrade)
            .and_then(|workspace| {
                workspace
                    .read(cx)
                    .session_host_name(&self.link.remote().map(|host| host.id.clone()), cx)
            })
            .or_else(|| self.link.remote().map(|host| host.name.clone()))
            .unwrap_or_else(|| "This computer".to_owned());
        let state = IndexState {
            revision: self.discovery.revision,
            query: raw_query.clone(),
            host: host.clone(),
            selected: active_selection.clone(),
            project: self.navigator.project.clone(),
            fleet: self.navigator.fleet,
        };
        // `is:running`, `is:waiting` and `is:finished` filter by live status.
        let (status_filter, query) = split_status_filter(&raw_query);
        let running_only = status_filter == Some(StatusFilter::Running);
        if versions == self.catalog_versions && self.discovery.indexed.as_ref() == Some(&state) {
            return;
        }
        let anchor = self.discovery.selected_row.and_then(|row| {
            if self.navigator.fleet || self.discovery.indexed.as_ref() != Some(&state) {
                return None;
            }
            let scroll = self.list_scroll.0.borrow();
            if scroll.deferred_scroll_to_item.is_some() {
                return None;
            }
            let top = (-f32::from(scroll.base_handle.offset().y) / crate::kit::ROW_HEIGHT) as usize;
            let height = f32::from(scroll.base_handle.bounds().size.height);
            let offset = row.checked_sub(top)?;
            ((offset as f32) * crate::kit::ROW_HEIGHT < height).then_some((row, offset))
        });
        self.discovery.indexed = Some(state);
        self.catalog_versions = versions;
        // Synthesize cached rows for pinned threads so they survive restart and render
        // even before discovery completes or if the thread dropped out of the live catalog.
        let mut pinned_cache = Vec::new();
        for (encoded, meta) in &self.sidebar.threads {
            if meta.pinned_at.is_some()
                && !meta.hidden
                && let Some(key) = ThreadMetaKey::decode(encoded)
            {
                pinned_cache.push(Saved {
                    row: meta.cached_row(&key),
                    origin: None,
                    available_route: None,
                    scope: Scope {
                        runtime: key.runtime,
                        api: meta.cached_api.unwrap_or(false),
                    },
                });
            }
        }
        self.discovery.pinned_cache = pinned_cache;
        let locations = self
            .catalog_versions
            .iter()
            .flat_map(|version| {
                let i = version.pane;
                (0..self.panes[i]
                    .read(cx)
                    .store
                    .as_ref()
                    .unwrap()
                    .threads()
                    .len())
                    .map(move |j| Location::Live(i, j))
            })
            .chain((0..self.discovery.hosted.len()).map(Location::Hosted))
            .chain((0..self.discovery.rows.len()).map(Location::Saved))
            .chain((0..self.discovery.pinned_cache.len()).map(Location::PinnedCache));
        let mut entries: HashMap<Key, Indexed> = HashMap::new();
        // Counts for the filter menu, over the deduplicated rows the text
        // query leaves, before the `is:` status filter narrows the list.
        let mut count_keys: HashMap<Key, (Option<&'static str>, bool, bool)> = HashMap::new();
        let removed_count;
        let defined = self.discovery.defined.as_ref();
        {
            // Pre-index panes, archived IDs, and defined project names once per pass
            // so the per-row loop stays O(1) instead of scanning all panes/archives N times.
            let models = self.models.read(cx);
            let mut panes_by_key: HashMap<(&Path, Scope, &str), Vec<&Workbench>> = HashMap::new();
            let mut archived_lookup: HashSet<(&Path, Scope, &str)> = HashSet::new();
            for (origin, ids) in &self.discovery.archived {
                let scope: Scope = (&origin.route).into();
                for id in ids {
                    archived_lookup.insert((origin.project.as_path(), scope, id.as_str()));
                }
            }
            for pane in &self.panes {
                let view = pane.read(cx);
                let scope: Scope = (&view.route).into();
                if let Some(store) = &view.store {
                    panes_by_key
                        .entry((
                            view.project.as_path(),
                            scope,
                            store.profile().provider.as_str(),
                        ))
                        .or_default()
                        .push(view);
                    for id in store.archived_threads() {
                        archived_lookup.insert((view.project.as_path(), scope, id.as_str()));
                    }
                }
            }
            let has_removed = !self.discovery.removed.is_empty();
            let track_pinned = !self.discovery.pinned_cache.is_empty();
            let mut seen_non_pinned: HashSet<(&Path, Runtime, &str)> = HashSet::new();
            let mut defined_names: HashMap<&Path, &str> = HashMap::new();
            let mut removed_keys: HashSet<(&Path, Runtime, &str)> = HashSet::new();

            for loc in locations {
                let Some((r, project, scope)) = self.located(loc, cx) else {
                    continue;
                };
                let is_archived = archived_lookup.contains(&(project, scope, r.id.as_str()))
                    || (has_removed
                        && self.discovery.removed(project, scope, &r.id)
                        && !self
                            .discovery
                            .hosted_by_id
                            .get(&r.id)
                            .is_some_and(|indices| {
                                indices
                                    .iter()
                                    .filter_map(|&i| self.discovery.hosted.get(i))
                                    .any(|h| {
                                        h.saved.row.id == r.id
                                            && h.saved.scope == scope
                                            && h.saved.row.cwd == project
                                    })
                            }));
                if is_archived {
                    continue;
                }
                let meta_key =
                    ThreadMetaKey::new(project.to_path_buf(), scope.runtime, r.id.clone());
                let meta = self.sidebar.thread(&meta_key);
                let hidden = meta.is_some_and(|m| m.hidden);
                if matches!(loc, Location::PinnedCache(_)) {
                    if seen_non_pinned.contains(&(project, scope.runtime, r.id.as_str())) {
                        continue;
                    }
                } else if track_pinned {
                    seen_non_pinned.insert((project, scope.runtime, r.id.as_str()));
                }
                let custom_title = meta.and_then(|m| m.custom_title.as_deref());
                let project_path = project.to_string_lossy();
                let matching_panes = panes_by_key
                    .get(&(project, scope, r.model_provider.as_str()))
                    .map(Vec::as_slice)
                    .unwrap_or_default();
                let (row_route, state) =
                    self.project_row_state_for_panes(project, r, scope, matching_panes, models);
                if hidden {
                    removed_keys.insert((project, scope.runtime, r.id.as_str()));
                }
                // A removed thread that asks for something is listed again until it is answered.
                if !candidate(hidden, state == Some("Needs you"), status_filter) {
                    continue;
                }
                let mut owner_route = row_route.clone();
                if let Location::Saved(index) = loc
                    && let Some(verified) = &self.discovery.rows[index].available_route
                {
                    owner_route = Some(verified.clone());
                }
                let route = owner_route.as_ref().map(Route::label).unwrap_or_default();
                let project_name = *defined_names.entry(project).or_insert_with(|| {
                    self.defined_owner(project)
                        .map(|project| project.name.as_str())
                        .unwrap_or_default()
                });
                let fields = [
                    project_name,
                    host.as_str(),
                    r.title(),
                    custom_title.unwrap_or_default(),
                    r.preview.as_str(),
                    project_path.as_ref(),
                    route.as_str(),
                    r.model_provider.as_str(),
                    scope.runtime.name(),
                ];
                let text_match = query.is_empty()
                    || matches_all_words(&query, fields)
                    || matches!(loc, Location::Live(i, _) if self.panes[i].read(cx).query.to_lowercase() == query);
                let result = self.result_at(loc, r, cx);
                let running = matches!(state, Some("Running")) || result.is_some();
                let needs = matches!(state, Some("Needs you"));
                if text_match && listed(hidden, needs) {
                    count_keys
                        .entry((
                            project.to_owned(),
                            scope,
                            r.id.clone(),
                            r.model_provider.clone(),
                        ))
                        .and_modify(|slot| {
                            slot.0 = slot.0.or(state);
                            slot.1 |= running;
                            slot.2 |= needs;
                        })
                        .or_insert((state, running, needs));
                }
                let status_match = match status_filter {
                    None => true,
                    Some(wanted) => match wanted {
                        StatusFilter::Running => running,
                        StatusFilter::Waiting => needs,
                        StatusFilter::Finished => !matches!(state, Some("Running" | "Needs you")),
                        StatusFilter::Pinned => meta.and_then(|m| m.pinned_at).is_some(),
                        StatusFilter::Removed => hidden,
                    },
                };
                let matched = text_match && status_match;
                let key = (
                    project.to_owned(),
                    scope,
                    r.id.clone(),
                    r.model_provider.clone(),
                );
                let activity_at = result.as_ref().map_or(r.updated_at, |(_, result)| {
                    r.updated_at.max(result.completed_at)
                });
                let order = (activity_at, r.activity_order);
                // Prefer authoritative, richer identity for rendering. Keep the newest
                // positive activity date independently when two catalogs describe the same row.
                let quality = (
                    !matches!(loc, Location::PinnedCache(_)),
                    r.worker || r.activity_order != 0,
                    r.name.is_some() || r.agent_nickname.is_some(),
                    r.generated_title.is_some(),
                    !r.preview.trim().is_empty(),
                    matches!(loc, Location::Live(..) | Location::Hosted(..)),
                    r.updated_at,
                );
                let candidate = Indexed {
                    order,
                    loc,
                    parent: r.parent_thread_id.clone(),
                    worker: r.worker,
                    route: owner_route,
                    row_route,
                    status: state,
                    quality,
                    origin: self.origin_at(loc, cx),
                    result,
                    matched,
                    linked: self.linked_at(loc, cx),
                };
                match entries.entry(key) {
                    std::collections::hash_map::Entry::Occupied(mut slot) => {
                        slot.get_mut().merge(candidate)
                    }
                    std::collections::hash_map::Entry::Vacant(slot) => {
                        slot.insert(candidate);
                    }
                }
            }
            removed_count = removed_keys.len();
        }
        let mut all_ordered: Vec<_> = entries.keys().collect();
        all_ordered.sort_unstable_by(|a, b| {
            entries[b]
                .order
                .cmp(&entries[a].order)
                .then_with(|| a.2.cmp(&b.2))
                .then_with(|| a.0.cmp(&b.0))
                .then_with(|| a.1.runtime.name().cmp(b.1.runtime.name()))
                .then_with(|| a.1.api.cmp(&b.1.api))
                .then_with(|| a.3.cmp(&b.3))
        });
        let unseen_results: HashMap<_, _> = entries
            .iter()
            .filter_map(|(key, entry)| {
                let (scope, result) = entry.result.as_ref()?;
                (!self.seen_results.contains(scope, &key.2, result)
                    && !matches!(entry.status, Some("Running" | "Needs you")))
                .then_some((key, result))
            })
            .collect();
        let filtering = !query.is_empty() || status_filter.is_some();
        // Resolve every parent edge across the full unfiltered catalog first so a worker
        // that matches a filter (`is:running`, `is:waiting`, or search) still stays anchored
        // under its lead conversation even when the lead itself is idle.
        let by_scope: HashMap<_, _> = all_ordered
            .iter()
            .rev()
            .map(|&k| ((k.0.clone(), k.1, k.2.clone()), k))
            .collect();
        let mut by_project = HashMap::new();
        let mut by_runtime = HashMap::new();
        let mut by_route = HashMap::new();
        for &key in all_ordered.iter().rev() {
            for runtime in [Some(key.1.runtime), None] {
                crate::session_forest::record_candidate(
                    &mut by_project,
                    (key.0.clone(), key.2.clone(), runtime),
                    key,
                );
            }
            crate::session_forest::record_candidate(
                &mut by_runtime,
                (key.1.runtime, key.2.clone()),
                key,
            );
            if let Some(route) = entries[key].route.as_ref() {
                by_route.insert((key.0.clone(), route.clone(), key.2.clone()), key);
            }
        }
        let mut resolved_parents: HashMap<&Key, &Key> = HashMap::new();
        let mut links: HashMap<WorkerKey, ParentLink> = HashMap::new();
        let mut native_results: HashMap<_, Vec<_>> = HashMap::new();
        for &key in &all_ordered {
            let entry = &entries[key];
            let recorded = entry.origin.as_ref().and_then(ParentLink::from_origin);
            let mut resolved = recorded.as_ref().and_then(|parent| {
                resolve_parent_key(
                    parent,
                    entry
                        .origin
                        .as_ref()
                        .and_then(|origin| origin.parent.runtime),
                    &by_route,
                    &by_project,
                )
            });
            // Native subagents can run in a separate checkout. Keep ambiguous IDs detached.
            if entry.origin.is_none()
                && let Some(parent) = &entry.parent
            {
                resolved = entry
                    .route
                    .as_ref()
                    .and_then(|route| {
                        by_route
                            .get(&(key.0.clone(), route.clone(), parent.clone()))
                            .copied()
                    })
                    .or_else(|| {
                        resolve_native_parent(&key.0, key.1, parent, &by_scope, &by_runtime)
                    });
            }
            if let Some(parent_key) = resolved.filter(|parent| *parent != key) {
                resolved_parents.insert(key, parent_key);
                if entry.origin.is_none()
                    && key.0 != parent_key.0
                    && let Some((row, _, _)) = self.located(entry.loc, cx)
                {
                    let status = entry.status;
                    native_results
                        .entry((parent_key.0.clone(), parent_key.1, parent_key.2.clone()))
                        .or_default()
                        .push(WorkerRow {
                            target: ParentLink {
                                project: key.0.clone(),
                                route: entry.route.clone(),
                                id: key.2.clone(),
                                title: Some(row.title().to_owned()),
                            },
                            status: status.unwrap_or(if entry.worker {
                                "Worker"
                            } else {
                                "Subagent"
                            }),
                            active: matches!(status, Some("Running" | "Needs you")),
                            billing: entry.route.as_ref().map(Route::label).unwrap_or_default(),
                            access: if entry.worker {
                                "Worker".into()
                            } else {
                                "Subagent".into()
                            },
                            model: row.model.clone(),
                        });
                }
            }
            if let Some(mut link) = recorded {
                if let Some((row, _, _)) = resolved.and_then(|k| self.located(entries[k].loc, cx)) {
                    link.title = Some(row.title().to_owned());
                    if link.route.is_none() {
                        link.route = resolved.and_then(|k| entries[k].route.clone());
                    }
                }
                links.insert((key.0.clone(), key.1, key.2.clone()), link);
            } else if entry.origin.is_none()
                && let Some(parent_id) = &entry.parent
            {
                let (title, route, project) = resolved
                    .and_then(|k| {
                        let parent_entry = &entries[k];
                        let (row, project, _) = self.located(parent_entry.loc, cx)?;
                        Some((
                            Some(row.title().to_owned()),
                            parent_entry.row_route.clone(),
                            project.to_path_buf(),
                        ))
                    })
                    .unwrap_or_else(|| (None, None, key.0.clone()));
                links.insert(
                    (key.0.clone(), key.1, key.2.clone()),
                    ParentLink {
                        project,
                        route,
                        id: parent_id.clone(),
                        title,
                    },
                );
            }
        }
        let mut project_roots = HashMap::new();
        if self.navigator.project.is_some() {
            let unfiltered: Vec<_> = all_ordered
                .iter()
                .map(|&key| {
                    (
                        key,
                        resolved_parents.get(key).copied(),
                        entries[key].subordinate(),
                        true,
                    )
                })
                .collect();
            project_roots.extend(
                crate::session_forest::project(&unfiltered)
                    .into_iter()
                    .map(|row| (all_ordered[row.index], all_ordered[row.root])),
            );
        }
        let in_project = |key: &Key| {
            self.navigator.project.as_ref().is_none_or(|scope| {
                *scope == crate::defined::group(defined, &key.0)
                    || project_roots
                        .get(key)
                        .is_some_and(|root| *scope == crate::defined::group(defined, &root.0))
            })
        };
        count_keys.retain(|key, _| in_project(key));
        let mut counts = FilterCounts::default();
        for (_, running, needs) in count_keys.values() {
            counts.all += 1;
            counts.live += usize::from(*running);
            counts.needs += usize::from(*needs);
        }
        // A pinned row outside the text query is not in `count_keys`; count it
        // through the same metadata the filter reads, over the same rows.
        counts.pinned = count_keys
            .keys()
            .filter(|key| {
                self.sidebar
                    .thread(&ThreadMetaKey::new(
                        key.0.clone(),
                        key.1.runtime,
                        key.2.clone(),
                    ))
                    .is_some_and(|meta| meta.pinned_at.is_some())
            })
            .count();
        counts.removed = removed_count;
        self.discovery.filter_counts = counts;
        // A receiving catalog row replaces the dispatch roster entry only when
        // its actual local edge already points to this lead.
        let workspace = self.workspace.as_ref().and_then(WeakEntity::upgrade);
        let host_id = self.link.remote().map(|host| host.id.as_str());
        let linked: HashMap<&Key, Vec<&LinkedWorkerSummary>> = entries
            .iter()
            .filter_map(|(key, entry)| {
                let workers: Vec<_> = linked_children(&entry.linked, |worker, target| {
                    let child = by_scope.get(&(
                        target.scope.project.clone(),
                        Scope {
                            runtime: target.scope.route.runtime,
                            api: target.scope.route.is_api(),
                        },
                        target.session.clone(),
                    ));
                    child
                        .and_then(|child| resolved_parents.get(child))
                        .is_some_and(|parent| *parent == key)
                        && workspace.as_ref().is_some_and(|workspace| {
                            workspace
                                .read(cx)
                                .linked_session(&worker.host, &target.scope, &target.session, cx)
                                .is_some_and(|destination| destination.host.as_deref() == host_id)
                        })
                })
                .into_iter()
                .filter(|worker| {
                    let (running, waiting) = linked_activity(worker);
                    let status_match = match status_filter {
                        Some(StatusFilter::Running) => running,
                        Some(StatusFilter::Waiting) => waiting,
                        Some(StatusFilter::Finished) => !running && !waiting,
                        Some(StatusFilter::Pinned | StatusFilter::Removed) => false,
                        None => true,
                    };
                    status_match
                        && (query.is_empty()
                            || entry.matched
                            || matches_all_words(
                                &query,
                                [
                                    worker.title.as_deref().unwrap_or("Worker"),
                                    worker.name.as_str(),
                                    worker.status_label(),
                                    &worker.route.label(),
                                ],
                            ))
                })
                .collect();
                (!workers.is_empty()).then_some((key, workers))
            })
            .collect();
        let mut just_finished = Vec::new();
        let mut matched_main: HashSet<&Key> = HashSet::new();
        for &key in &all_ordered {
            let entry = &entries[key];
            if !entry.matched || !in_project(key) {
                continue;
            }
            if running_only {
                let status = entry.status;
                if status == Some("Running") {
                    matched_main.insert(key);
                } else if let Some(result) = unseen_results.get(key) {
                    just_finished.push((key, result.completed_at));
                }
            } else {
                matched_main.insert(key);
            }
        }
        if filtering {
            matched_main.extend(linked.keys().copied().filter(|lead| in_project(lead)));
        }
        just_finished.sort_by_key(|(_, completed_at)| std::cmp::Reverse(*completed_at));
        const VISIBLE_RESULTS: usize = 4;
        let has_more_finished = just_finished.len() > VISIBLE_RESULTS;
        just_finished.truncate(VISIBLE_RESULTS);
        // Keep finished workers in their branch, including when their lead is idle.
        let finished_workers: HashSet<_> = just_finished
            .iter()
            .filter(|(key, _)| entries[key].subordinate())
            .map(|(key, _)| *key)
            .collect();
        matched_main.extend(&finished_workers);
        let forest: Vec<_> = all_ordered
            .iter()
            .map(|&key| {
                (
                    key,
                    resolved_parents.get(key).copied(),
                    entries[key].subordinate(),
                    matched_main.contains(key),
                )
            })
            .collect();
        let mut projected = crate::session_forest::project(&forest);
        let kept: HashSet<_> = projected.iter().map(|row| all_ordered[row.index]).collect();
        just_finished.retain(|(key, _)| !kept.contains(key) && !entries[key].subordinate());
        projected.sort_unstable_by_key(|row| row.index);
        let mut roots = Vec::new();
        let mut detached = Vec::new();
        let mut children = HashMap::new();
        let mut branch_pins: HashMap<&Key, (i64, i64)> = HashMap::new();
        let mut branch_sections: HashMap<&Key, String> = HashMap::new();
        let mut parents: HashMap<WorkerKey, WorkerKey> = HashMap::new();
        let mut open_for_context = HashSet::new();
        for row in projected {
            let key = all_ordered[row.index];
            let entry = &entries[key];
            let node = (key, entry.order.0, entry.loc);
            let root = all_ordered[row.root];
            let meta_key = ThreadMetaKey::new(key.0.clone(), key.1.runtime, key.2.clone());
            if !row.detached
                && let Some(meta) = self.sidebar.thread(&meta_key)
            {
                if let Some(pinned) = meta.pinned_at {
                    let rank = (meta.order.unwrap_or(i64::MAX), -pinned.saturating_abs());
                    branch_pins
                        .entry(root)
                        .and_modify(|p| *p = (*p).min(rank))
                        .or_insert(rank);
                }
                if let Some(section) = meta
                    .section
                    .as_ref()
                    .filter(|id| self.sidebar.sections.iter().any(|s| &s.id == *id))
                {
                    let slot = branch_sections
                        .entry(root)
                        .or_insert_with(|| section.clone());
                    if root == key {
                        slot.clone_from(section);
                    }
                }
            }
            if let Some(parent) = row.parent {
                let parent = all_ordered[parent];
                let parent_identity = (parent.0.clone(), parent.1, parent.2.clone());
                if !matched_main.contains(parent)
                    || self
                        .sidebar
                        .thread(&meta_key)
                        .is_some_and(|meta| meta.pinned_at.is_some() || meta.section.is_some())
                {
                    open_for_context.insert(parent_identity.clone());
                }
                parents.insert((key.0.clone(), key.1, key.2.clone()), parent_identity);
                children.entry(parent).or_insert_with(Vec::new).push(node);
            } else if row.detached {
                detached.push(node);
            } else {
                roots.push(node);
            }
        }
        // Counts cover the whole tree, folded or not, so a collapsed parent can still
        // say what is running under it.
        let mut tree = HashMap::new();
        for (key, _, _) in roots.iter().chain(&detached) {
            self.walk_tree(key, &entries, &children, &linked, cx, &mut tree);
        }
        let worker_results = self.discovery.worker_results(|origin| {
            let parent = ParentLink::from_origin(origin)?;
            let key = resolve_parent_key(&parent, origin.parent.runtime, &by_route, &by_project)?;
            Some(HostScope {
                project: key.0.clone(),
                route: entries[key].route.clone()?,
            })
        });
        let origins = all_ordered
            .iter()
            .rev()
            .filter_map(|key| {
                Some((
                    (key.0.clone(), key.1, key.2.clone()),
                    entries[*key].origin.clone()?,
                ))
            })
            .collect();
        let selected_ancestors = active_selection
            .map(|sel| ancestor_chain(&parents, sel))
            .unwrap_or_default();
        self.discovery.parents = parents;
        self.discovery.selected_ancestors = selected_ancestors;
        self.discovery.selected_ancestors.extend(open_for_context);
        // Roll newest descendant activity onto each root so a lead whose workers are
        // actively working stays near the top of its folder even when folded.
        for (key, timestamp, _) in &mut roots {
            if let Some(sub) = tree.get(&(key.0.clone(), key.1, key.2.clone())) {
                *timestamp = (*timestamp).max(sub.latest_activity);
            }
        }
        let mut pinned_roots = Vec::new();
        let mut unpinned_roots = Vec::new();
        for root in roots {
            if let Some(&(order, pinned_at)) = branch_pins.get(root.0) {
                pinned_roots.push((order, pinned_at, root));
            } else {
                unpinned_roots.push(root);
            }
        }
        // Pinned threads sort by explicit order first, then most recently pinned first.
        pinned_roots.sort_by(|a, b| {
            a.0.cmp(&b.0)
                .then_with(|| a.1.cmp(&b.1))
                .then_with(|| (b.2).1.cmp(&(a.2).1))
        });
        let mut children = nest_linked(
            children.into_iter().map(|(parent, kids)| {
                (parent, kids.into_iter().map(|(k, ts, _)| (k, ts)).collect())
            }),
            linked.iter().map(|(lead, workers)| (*lead, workers.len())),
        );
        let home = self.navigator.project.is_none() && !self.navigator.fleet;
        let mut catalog = if home && !filtering {
            let mut groups = HashMap::<_, (i64, usize)>::new();
            for (key, (_, _, needs)) in &count_keys {
                let group = groups
                    .entry(crate::defined::group(defined, &key.0))
                    .or_default();
                group.0 = group.0.max(entries[key].order.0);
                group.1 += usize::from(*needs);
            }
            self.home_shortcuts(groups, &self.panes[self.active].read(cx).project)
        } else {
            Vec::new()
        };
        if home && !filtering && (!pinned_roots.is_empty() || !unpinned_roots.is_empty()) {
            catalog.push(CatalogEntry::NavigatorHeading("Activity"));
        }
        let mut ordinal = 0;
        let push_thread = |catalog: &mut Vec<CatalogEntry>,
                           ordinal: &mut usize,
                           key: &Key,
                           timestamp,
                           depth,
                           is_last_child,
                           in_finished_shelf| {
            catalog.push(CatalogEntry::Thread {
                loc: entries[key].loc,
                timestamp,
                ordinal: *ordinal,
                depth,
                is_last_child,
                result: unseen_results.get(key).map(|result| result.outcome),
                in_finished_shelf: in_finished_shelf || finished_workers.contains(key),
            });
            *ordinal += 1;
        };
        let push_linked =
            |catalog: &mut Vec<CatalogEntry>, lead: &Key, index: usize, depth, is_last_child| {
                catalog.push(CatalogEntry::Linked {
                    lead: entries[lead].loc,
                    worker: Box::new(linked[lead][index].clone()),
                    depth,
                    is_last_child,
                });
            };
        fn node_key<'a>(node: &(Branch<&'a Key>, i64)) -> (Branch<&'a Key>, i64) {
            *node
        }
        fn branch_root(node: (&Key, i64, Location)) -> (Branch<&Key>, i64) {
            (Branch::Thread(node.0), node.1)
        }
        let expanded = |node: Branch<&Key>| {
            let Branch::Thread(key) = node else {
                return false;
            };
            let fold_key = (key.0.clone(), key.1, key.2.clone());
            tree.get(&fold_key)
                .is_some_and(|sub| self.discovery.is_branch_expanded(&fold_key, sub, filtering))
        };
        let push_tree = |catalog: &mut Vec<CatalogEntry>,
                         children: &mut HashMap<_, Vec<_>>,
                         ordinal: &mut usize,
                         root| {
            walk_branch(
                branch_root(root),
                node_key,
                children,
                expanded,
                |node, timestamp, depth, is_last_child| match node {
                    Branch::Thread(key) => push_thread(
                        catalog,
                        ordinal,
                        key,
                        timestamp,
                        depth,
                        is_last_child,
                        false,
                    ),
                    Branch::Linked(lead, index) => {
                        push_linked(catalog, lead, index, depth, is_last_child)
                    }
                },
            );
        };
        let node_rollup = |nodes: &[(&Key, i64, Location)], tree: &HashMap<WorkerKey, Tree>| {
            let mut running = 0;
            let mut waiting = 0;
            for (key, _, _) in nodes {
                let own = entries[*key].status;
                if own == Some("Running") {
                    running += 1;
                } else if own == Some("Needs you") {
                    waiting += 1;
                }
                if let Some(sub) = tree.get(&(key.0.clone(), key.1, key.2.clone())) {
                    running += sub.running;
                    waiting += sub.waiting;
                }
            }
            (running, waiting)
        };
        if self.navigator.project.is_none() && !pinned_roots.is_empty() {
            let nodes: Vec<_> = pinned_roots.iter().map(|(_, _, r)| *r).collect();
            let (running, waiting) = node_rollup(&nodes, &tree);
            let folded = !filtering && self.sidebar.pinned_collapsed;
            catalog.push(CatalogEntry::Pinned {
                count: nodes.len(),
                folded,
                running,
                waiting,
            });
            if !folded {
                for node in nodes {
                    push_tree(&mut catalog, &mut children, &mut ordinal, node);
                }
            }
        }
        match (self.navigator.project.is_some(), self.sidebar.grouping) {
            (true, _) => {
                let mut buckets = [Vec::new(), Vec::new(), Vec::new()];
                unpinned_roots.sort_by_key(|root| std::cmp::Reverse(root.1));
                for node in pinned_roots
                    .into_iter()
                    .map(|(_, _, node)| node)
                    .chain(unpinned_roots)
                {
                    let (running, waiting) = node_rollup(&[node], &tree);
                    let bucket = if waiting > 0 {
                        0
                    } else if running > 0 {
                        1
                    } else {
                        2
                    };
                    buckets[bucket].push(node);
                }
                for (title, nodes) in ["Needs you", "Live", "Recent"].into_iter().zip(buckets) {
                    if !nodes.is_empty() {
                        catalog.push(CatalogEntry::NavigatorHeading(title));
                        for node in nodes {
                            push_tree(&mut catalog, &mut children, &mut ordinal, node);
                        }
                    }
                }
            }
            (false, GroupingMode::Timeline) => {
                // Workers and subagents sit under their lead, as in Folders. A lead
                // carries its newest descendant's activity, so it lands on the day
                // its branch last did work.
                let mut recent = unpinned_roots;
                recent.sort_by(|a, b| {
                    b.1.cmp(&a.1)
                        .then_with(|| entries[b.0].order.1.cmp(&entries[a.0].order.1))
                        .then_with(|| (a.0).2.cmp(&(b.0).2))
                        .then_with(|| (a.0).0.cmp(&(b.0).0))
                });
                let recent: Vec<_> = recent.into_iter().map(branch_root).collect();
                let rows = timeline_rows(
                    &recent,
                    node_key,
                    &mut children,
                    session_day,
                    |day| !filtering && self.discovery.folded_days.contains(day),
                    expanded,
                );
                for row in rows {
                    match row {
                        TimelineRow::Day { day, count, folded } => {
                            // In the ordinary Home timeline, the first day disclosure can
                            // share Activity's keyline and bring a session into view sooner.
                            let starts_activity = matches!(
                                catalog.last(),
                                Some(CatalogEntry::NavigatorHeading("Activity"))
                            );
                            if starts_activity {
                                catalog.pop();
                            }
                            catalog.push(CatalogEntry::Day {
                                day,
                                count,
                                folded,
                                starts_activity,
                            })
                        }
                        TimelineRow::Thread {
                            key: Branch::Thread(key),
                            timestamp,
                            depth,
                            is_last_child,
                        } => push_thread(
                            &mut catalog,
                            &mut ordinal,
                            key,
                            timestamp,
                            depth,
                            is_last_child,
                            false,
                        ),
                        TimelineRow::Thread {
                            key: Branch::Linked(lead, index),
                            depth,
                            is_last_child,
                            ..
                        } => push_linked(&mut catalog, lead, index, depth, is_last_child),
                    }
                }
            }
            (false, GroupingMode::Folders) => {
                use crate::defined::Group;
                let defined = self.discovery.defined.as_ref();
                let mut by_section: HashMap<String, Vec<(&Key, i64, Location)>> = HashMap::new();
                let mut by_group: HashMap<Group, Vec<(&Key, i64, Location)>> = HashMap::new();
                for root in unpinned_roots {
                    if let Some(sec_id) = branch_sections.get(root.0).cloned() {
                        by_section.entry(sec_id).or_default().push(root);
                    } else {
                        by_group
                            .entry(crate::defined::group(defined, &(root.0).0))
                            .or_default()
                            .push(root);
                    }
                }
                let sort_threads = |list: &mut Vec<(&Key, i64, Location)>| {
                    list.sort_by(|a, b| {
                        let ka =
                            ThreadMetaKey::new((a.0).0.clone(), (a.0).1.runtime, (a.0).2.clone());
                        let kb =
                            ThreadMetaKey::new((b.0).0.clone(), (b.0).1.runtime, (b.0).2.clone());
                        let oa = self
                            .sidebar
                            .thread(&ka)
                            .and_then(|m| m.order)
                            .unwrap_or(i64::MAX);
                        let ob = self
                            .sidebar
                            .thread(&kb)
                            .and_then(|m| m.order)
                            .unwrap_or(i64::MAX);
                        oa.cmp(&ob).then_with(|| b.1.cmp(&a.1))
                    });
                };
                // Ensure the active project always has a header when not filtering, so a
                // fresh project shows even with zero threads. A pinned defined project
                // keeps its header too. Sessions outside every project have no header of
                // their own to keep.
                let active_project = self.panes[self.active].read(cx).project.clone();
                if !filtering {
                    let active = crate::defined::group(defined, &active_project);
                    if active != Group::Recent {
                        by_group.entry(active).or_default();
                    }
                    for project in defined.iter().flat_map(|d| &d.projects) {
                        if project.pinned_at.is_some() {
                            by_group
                                .entry(Group::Project(project.id.clone()))
                                .or_default();
                        }
                    }
                }
                let recent = by_group.remove(&Group::Recent);
                let mut project_groups: Vec<_> = by_group
                    .into_iter()
                    .filter(|(group, _)| match group {
                        Group::Project(id) => defined.is_some_and(|d| d.find(id).is_some()),
                        _ => true,
                    })
                    .collect();
                let active_group = crate::defined::group(defined, &active_project);
                project_groups.sort_by(|(ga, la), (gb, lb)| match (ga, gb) {
                    (Group::Folder(pa), Group::Folder(pb)) => {
                        let star_a = self.sidebar.is_project_starred(pa);
                        let star_b = self.sidebar.is_project_starred(pb);
                        let order_a = self.sidebar.project_order(pa).unwrap_or(i64::MAX);
                        let order_b = self.sidebar.project_order(pb).unwrap_or(i64::MAX);
                        let star_ts_a = self.sidebar.project_starred_at(pa).unwrap_or(0);
                        let star_ts_b = self.sidebar.project_starred_at(pb).unwrap_or(0);
                        let active_a = *pa == active_project;
                        let active_b = *pb == active_project;
                        let newest_a = la.first().map_or(0, |r| r.1);
                        let newest_b = lb.first().map_or(0, |r| r.1);
                        star_b
                            .cmp(&star_a)
                            .then_with(|| order_a.cmp(&order_b))
                            .then_with(|| star_ts_b.cmp(&star_ts_a))
                            .then_with(|| active_b.cmp(&active_a))
                            .then_with(|| newest_b.cmp(&newest_a))
                            .then_with(|| pa.cmp(pb))
                    }
                    (Group::Project(a), Group::Project(b)) => {
                        let rank = |id: &String, list: &[(&Key, i64, Location)]| {
                            let project = defined.and_then(|d| d.find(id)).expect("kept above");
                            crate::defined::Rank {
                                pinned_at: project.pinned_at,
                                order: self.sidebar.defined_project(id, &project.folders).order,
                                active: active_group == Group::Project(id.clone()),
                                newest: list.iter().map(|r| r.1).max().unwrap_or(0),
                                name: &project.name,
                            }
                        };
                        crate::defined::compare(&rank(a, la), &rank(b, lb)).then_with(|| a.cmp(b))
                    }
                    _ => ga.cmp(gb),
                });
                let pinned_projects = project_groups
                    .iter()
                    .take_while(|(group, _)| {
                        matches!(group, Group::Project(id)
                        if defined.and_then(|d| d.find(id)).is_some_and(|p| p.pinned_at.is_some()))
                    })
                    .count();
                let push_group = |catalog: &mut Vec<CatalogEntry>,
                                  ordinal: &mut usize,
                                  children: &mut HashMap<_, Vec<_>>,
                                  group: Group,
                                  mut list: Vec<_>| {
                    sort_threads(&mut list);
                    let (running, waiting) = node_rollup(&list, &tree);
                    let count = list.len();
                    let folded = match group {
                        Group::Folder(project) => {
                            let folded = !filtering && self.sidebar.is_project_collapsed(&project);
                            let color = self.sidebar.project_color(&project);
                            let starred = self.sidebar.is_project_starred(&project);
                            catalog.push(CatalogEntry::Project {
                                project,
                                starred,
                                color,
                                count,
                                folded,
                                running,
                                waiting,
                            });
                            folded
                        }
                        Group::Project(id) => {
                            let project = defined.and_then(|d| d.find(&id)).expect("kept");
                            let meta = self.sidebar.defined_project(&id, &project.folders);
                            let folded = !filtering && meta.collapsed;
                            catalog.push(CatalogEntry::Defined {
                                id,
                                name: project.name.clone(),
                                folders: project.folders.clone(),
                                pinned: project.pinned_at.is_some(),
                                color: meta.color,
                                count,
                                folded,
                                running,
                                waiting,
                            });
                            folded
                        }
                        Group::Recent => {
                            let folded = !filtering && self.sidebar.recent_collapsed;
                            catalog.push(CatalogEntry::Unassigned {
                                count,
                                folded,
                                running,
                                waiting,
                            });
                            folded
                        }
                    };
                    if !folded {
                        for node in list {
                            push_tree(catalog, children, ordinal, node);
                        }
                    }
                };
                let mut project_groups = project_groups.into_iter();
                // Pinned projects come right below the pinned threads, above user sections.
                for (group, list) in project_groups.by_ref().take(pinned_projects) {
                    push_group(&mut catalog, &mut ordinal, &mut children, group, list);
                }
                // Sort threads inside user sections by explicit order when set, else newest first.
                for section in &self.sidebar.sections {
                    let mut list = by_section.remove(&section.id).unwrap_or_default();
                    if filtering && list.is_empty() {
                        continue;
                    }
                    sort_threads(&mut list);
                    let (running, waiting) = node_rollup(&list, &tree);
                    let folded = !filtering && section.collapsed;
                    catalog.push(CatalogEntry::Section {
                        id: section.id.clone(),
                        name: section.name.clone(),
                        color: section.color,
                        count: list.len(),
                        folded,
                        running,
                        waiting,
                    });
                    if !folded {
                        for node in list {
                            push_tree(&mut catalog, &mut children, &mut ordinal, node);
                        }
                    }
                }
                for (group, list) in project_groups {
                    push_group(&mut catalog, &mut ordinal, &mut children, group, list);
                }
                if let Some(list) = recent {
                    push_group(
                        &mut catalog,
                        &mut ordinal,
                        &mut children,
                        Group::Recent,
                        list,
                    );
                }
            }
        }
        if !detached.is_empty() {
            catalog.push(CatalogEntry::NavigatorHeading(
                "Workers without a visible lead",
            ));
            for node in detached {
                push_tree(&mut catalog, &mut children, &mut ordinal, node);
            }
        }
        if !just_finished.is_empty() {
            catalog.push(CatalogEntry::JustFinished);
            for (key, completed_at) in &just_finished {
                push_thread(
                    &mut catalog,
                    &mut ordinal,
                    key,
                    *completed_at,
                    0,
                    true,
                    true,
                );
            }
        }
        if has_more_finished {
            catalog.push(CatalogEntry::ViewFinished);
        } else if running_only && catalog.is_empty() {
            catalog.push(CatalogEntry::NoRunning);
        }
        // Release immutable borrows of `self`/`entries` before updating `self.workers`.
        drop(entries);
        self.workers.update(cx, |index, cx| {
            let changed = index.results != worker_results
                || index.native_results != native_results
                || index.parents != links;
            index.results = worker_results;
            index.native_results = native_results;
            index.trees = tree;
            index.parents = links;
            index.origins = origins;
            if changed {
                cx.notify();
            }
        });
        let pane = self.panes[self.active].read(cx);
        self.discovery.selected_row = pane.store.as_ref().and_then(|store| {
            let id = store.selected()?;
            catalog.iter().position(|entry| {
                self.located_entry(entry, cx)
                    .is_some_and(|(row, project, scope)| {
                        row.id == id && project == pane.project && scope.matches(&pane.route)
                    })
            })
        });
        if let (Some((before, offset)), Some(after)) = (anchor, self.discovery.selected_row)
            && before != after
        {
            self.list_scroll
                .scroll_to_item_strict_with_offset(after, ScrollStrategy::Top, offset);
        }
        self.catalog = catalog;
    }
}

#[cfg(test)]
mod linked_worker_tests {
    use super::{
        Branch, TimelineRow, Tree, add_linked, linked_children, nest_linked, timeline_rows,
    };
    use ox_desk_core::host_protocol::Scope;
    use ox_desk_core::origin::{LinkedWorkerSession, LinkedWorkerSummary};
    use ox_desk_core::store::Route;
    use std::collections::HashSet;

    fn job(job: u64, status: &str, session: Option<&str>) -> LinkedWorkerSummary {
        LinkedWorkerSummary {
            job,
            host: "n0rpan-id".into(),
            name: "n0rpan".into(),
            title: Some(format!("Job {job}")),
            route: Route::CODEX_SUBSCRIPTION,
            status: status.into(),
            ceiling: None,
            actual_model: None,
            target: session.map(|session| LinkedWorkerSession {
                scope: Scope {
                    project: "/work/ox".into(),
                    route: Route::CODEX_SUBSCRIPTION,
                },
                session: session.into(),
            }),
            phone_target: None,
        }
    }

    #[test]
    fn a_linked_job_already_listed_in_this_catalog_is_not_nested_twice() {
        let roster = [
            job(1, "running", Some("here")),
            job(2, "running", Some("remote")),
            job(3, "starting", None),
        ];
        let nested = linked_children(&roster, |_, target| target.session == "here");
        assert_eq!(
            nested.iter().map(|w| w.job).collect::<Vec<_>>(),
            [2, 3],
            "a job without a session yet still nests"
        );
    }

    #[test]
    fn linked_jobs_count_in_the_leads_branch_badge() {
        let roster = [
            job(1, "running", None),
            job(2, "returning_result", None),
            job(3, "waiting_for_operator", None),
            job(4, "completed", None),
        ];
        let mut tree = Tree {
            children: 1,
            descendants: 2,
            running: 1,
            ..Tree::default()
        };
        add_linked(&mut tree, &roster.iter().collect::<Vec<_>>());
        assert_eq!(
            (tree.children, tree.descendants, tree.running, tree.waiting),
            (5, 6, 3, 1)
        );
        assert_eq!(
            tree.first_running, None,
            "a remote job cannot open as a thread"
        );
    }

    #[test]
    fn linked_jobs_nest_after_local_workers_and_fold_with_their_lead() {
        let lay_out = |expanded: &[&str]| {
            let mut tree = nest_linked([("lead", vec![("local", 50)])], [("lead", 2), ("solo", 1)]);
            let expanded: HashSet<_> = expanded.iter().copied().collect();
            let roots = [(Branch::Thread("lead"), 100), (Branch::Thread("solo"), 90)];
            timeline_rows(
                &roots,
                |node| *node,
                &mut tree,
                |_| 0,
                |_| false,
                |node| matches!(node, Branch::Thread(key) if expanded.contains(key)),
            )
            .into_iter()
            .filter_map(|row| match row {
                TimelineRow::Thread {
                    key,
                    depth,
                    is_last_child,
                    ..
                } => Some((key, depth, is_last_child)),
                TimelineRow::Day { .. } => None,
            })
            .collect::<Vec<_>>()
        };
        assert_eq!(
            lay_out(&["lead", "solo"]),
            [
                (Branch::Thread("lead"), 0, true),
                (Branch::Thread("local"), 1, false),
                (Branch::Linked("lead", 0), 1, false),
                (Branch::Linked("lead", 1), 1, true),
                (Branch::Thread("solo"), 0, true),
                (Branch::Linked("solo", 0), 1, true),
            ]
        );
        assert_eq!(
            lay_out(&[]),
            [
                (Branch::Thread("lead"), 0, true),
                (Branch::Thread("solo"), 0, true)
            ]
        );
    }
}

#[cfg(test)]
mod timeline_tests {
    use super::{TimelineRow, timeline_rows};
    use std::collections::{HashMap, HashSet};

    const DAY: i64 = 86_400;

    /// Lay out Recent with `(id, timestamp)` nodes, day = timestamp / DAY.
    fn lay_out(
        roots: &[(&'static str, i64)],
        children: &[(&'static str, &[(&'static str, i64)])],
        expanded: &[&str],
        folded_days: &[i64],
    ) -> Vec<TimelineRow<&'static str, i64>> {
        let mut children: HashMap<_, _> = children
            .iter()
            .map(|(parent, list)| (*parent, list.to_vec()))
            .collect();
        let expanded: HashSet<_> = expanded.iter().copied().collect();
        timeline_rows(
            roots,
            |node| *node,
            &mut children,
            |t| t / DAY,
            |day| folded_days.contains(day),
            |key| expanded.contains(key),
        )
    }

    fn threads(rows: &[TimelineRow<&'static str, i64>]) -> Vec<(&'static str, usize)> {
        rows.iter()
            .filter_map(|row| match row {
                TimelineRow::Thread { key, depth, .. } => Some((*key, *depth)),
                TimelineRow::Day { .. } => None,
            })
            .collect()
    }

    #[test]
    fn recent_nests_workers_and_subagents_under_their_lead() {
        let rows = lay_out(
            &[("lead", 10 * DAY + 50), ("other", 10 * DAY + 10)],
            &[
                ("lead", &[("audit", 10 * DAY + 40), ("docs", 10 * DAY + 30)]),
                ("docs", &[("docs-sub", 10 * DAY + 20)]),
            ],
            &["lead", "docs"],
            &[],
        );
        assert_eq!(
            threads(&rows),
            [
                ("lead", 0),
                ("audit", 1),
                ("docs", 1),
                ("docs-sub", 2),
                ("other", 0),
            ]
        );
        assert_eq!(
            rows[0],
            TimelineRow::Day {
                day: 10,
                count: 2,
                folded: false
            },
            "a day counts its leads, not their workers"
        );
        assert!(matches!(
            rows[3],
            TimelineRow::Thread {
                key: "docs",
                is_last_child: true,
                ..
            }
        ));
    }

    #[test]
    fn a_folded_lead_hides_its_workers_in_recent() {
        let rows = lay_out(
            &[("lead", 10 * DAY)],
            &[("lead", &[("audit", 10 * DAY), ("docs", 10 * DAY)])],
            &[],
            &[],
        );
        assert_eq!(threads(&rows), [("lead", 0)]);
    }

    #[test]
    fn recent_groups_leads_by_day_and_folds_whole_days() {
        let rows = lay_out(
            &[("today", 11 * DAY), ("yesterday", 10 * DAY)],
            &[("yesterday", &[("worker", 10 * DAY)])],
            &["yesterday"],
            &[11],
        );
        assert_eq!(
            rows,
            [
                TimelineRow::Day {
                    day: 11,
                    count: 1,
                    folded: true
                },
                TimelineRow::Day {
                    day: 10,
                    count: 1,
                    folded: false
                },
                TimelineRow::Thread {
                    key: "yesterday",
                    timestamp: 10 * DAY,
                    depth: 0,
                    is_last_child: true
                },
                TimelineRow::Thread {
                    key: "worker",
                    timestamp: 10 * DAY,
                    depth: 1,
                    is_last_child: true
                },
            ]
        );
    }
}

#[cfg(test)]
mod unfold_tests {
    use super::{Tree, ancestor_chain, branch_expanded, unfold_ancestors};
    use std::collections::{HashMap, HashSet};
    use std::path::PathBuf;

    fn key(id: &str) -> super::WorkerKey {
        (
            PathBuf::from("/work/app"),
            (&super::Route::CODEX_SUBSCRIPTION).into(),
            id.to_owned(),
        )
    }

    #[test]
    fn standalone_approval_changes_invalidate_the_pane_catalog_version() {
        use super::PaneCatalogVersion;
        use ox_desk_core::{
            host_protocol::{Change, Cursor, Scope, Server},
            links::LinkEvent,
            runtime::Route,
            store::{Profile, Store},
        };
        let scope = Scope {
            project: "/work/app".into(),
            route: Route::CODEX_SUBSCRIPTION,
        };
        let mut store = Store::remote_client(
            Profile {
                project: scope.project.clone(),
                route: scope.route.clone(),
                provider: "openai".into(),
            },
            |_, _| Ok("fixture".into()),
        );
        let version = PaneCatalogVersion::capture(0, &store);
        let delta = |seq, asks| {
            LinkEvent::Host(Box::new(Server::Delta {
                cursor: Cursor {
                    epoch: "fixture".into(),
                    seq,
                },
                scope: scope.clone(),
                changes: vec![Change::Asks { asks }],
            }))
        };
        let ask = serde_json::from_value(serde_json::json!({
            "id": "a", "token": "fixture", "thread": "worker", "choice_details": [],
            "title": "Approve?", "detail": "", "choices": ["Allow", "Deny"], "questions": []
        }))
        .unwrap();
        store.apply(delta(1, vec![ask]));
        let pending = PaneCatalogVersion::capture(0, &store);
        assert!(pending.revision > version.revision);
        assert_eq!(store.asks()[0].thread.as_deref(), Some("worker"));
        store.apply(delta(2, vec![]));
        assert!(PaneCatalogVersion::capture(0, &store).revision > pending.revision);
        assert!(store.asks().is_empty());
    }

    #[test]
    fn unfolds_every_collapsed_ancestor_of_a_folded_worker() {
        // grandchild G sits under child C, which sits under parent P.
        let parents = HashMap::from([(key("G"), key("C")), (key("C"), key("P"))]);
        let mut overrides = HashMap::from([(key("C"), false), (key("P"), false)]);
        assert!(unfold_ancestors(&parents, &mut overrides, key("G")));
        assert_eq!(overrides.get(&key("C")), Some(&true));
        assert_eq!(overrides.get(&key("P")), Some(&true));
    }

    #[test]
    fn opening_a_worker_preserves_the_fold_of_a_namesake_lead_in_another_runtime() {
        let lead = key("lead");
        let mut namesake = lead.clone();
        namesake.1.runtime = super::Runtime::Claude;
        let worker = key("worker");
        let parents = HashMap::from([(worker.clone(), lead.clone())]);
        let mut overrides = HashMap::from([(lead.clone(), false), (namesake.clone(), false)]);
        assert!(unfold_ancestors(&parents, &mut overrides, worker));
        assert_eq!(overrides.get(&lead), Some(&true));
        assert_eq!(overrides.get(&namesake), Some(&false));
    }

    #[test]
    fn reports_nothing_to_do_when_ancestors_are_already_expanded() {
        let parents = HashMap::from([(key("G"), key("C"))]);
        let mut overrides = HashMap::from([(key("C"), true), (key("X"), false)]);
        assert!(!unfold_ancestors(&parents, &mut overrides, key("G")));
        assert_eq!(overrides.get(&key("X")), Some(&false));
    }

    #[test]
    fn a_parent_cycle_terminates() {
        let parents = HashMap::from([(key("A"), key("B")), (key("B"), key("A"))]);
        let mut overrides = HashMap::from([(key("B"), false)]);
        assert!(unfold_ancestors(&parents, &mut overrides, key("A")));
        assert_eq!(overrides.get(&key("B")), Some(&true));
    }

    #[test]
    fn branches_default_collapsed_and_auto_expand_for_waiting_selected_or_filter() {
        let lead = key("lead");
        let empty_overrides = HashMap::new();
        let no_selected = HashSet::new();
        let idle_tree = Tree {
            children: 2,
            descendants: 2,
            running: 1,
            waiting: 0,
            latest_activity: 100,
            first_running: Some(super::ParentLink {
                project: "/work/app".into(),
                route: Some(super::Route::CODEX_SUBSCRIPTION),
                id: "w1".into(),
                title: None,
            }),
        };
        // Quietly running or idle workers fold cleanly under the lead by default.
        assert!(!branch_expanded(
            &empty_overrides,
            &lead,
            &idle_tree,
            &no_selected,
            false
        ));
        // Filtering always expands so matching workers stay visible under their lead.
        assert!(branch_expanded(
            &empty_overrides,
            &lead,
            &idle_tree,
            &no_selected,
            true
        ));
        // Selecting a descendant expands its ancestor chain automatically.
        let parents = HashMap::from([(key("w1"), lead.clone())]);
        let selected_ancestors = ancestor_chain(&parents, key("w1"));
        assert!(branch_expanded(
            &empty_overrides,
            &lead,
            &idle_tree,
            &selected_ancestors,
            false
        ));
        // A waiting worker auto-expands so the user sees it immediately under its lead.
        let waiting_tree = Tree {
            waiting: 1,
            ..idle_tree.clone()
        };
        assert!(branch_expanded(
            &empty_overrides,
            &lead,
            &waiting_tree,
            &no_selected,
            false
        ));
        // Explicit user collapse overrides waiting/selected auto-expansion.
        let manually_folded = HashMap::from([(lead.clone(), false)]);
        assert!(!branch_expanded(
            &manually_folded,
            &lead,
            &waiting_tree,
            &selected_ancestors,
            false
        ));
        // Explicit user expansion opens even an idle branch.
        let manually_opened = HashMap::from([(lead.clone(), true)]);
        assert!(branch_expanded(
            &manually_opened,
            &lead,
            &idle_tree,
            &no_selected,
            false
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::{Discovery, Route, Runtime, Scope, ThreadRow};
    use std::path::Path;
    #[test]
    fn native_and_relay_homes_only_open_their_original_provider() {
        let row = |provider, model| {
            serde_json::from_value::<ThreadRow>(serde_json::json!({
                "id":"same","cwd":"/other","modelProvider":provider,"model":model
            }))
            .unwrap()
        };
        let saved = ["vendor/demo".to_owned()];
        let native = Scope {
            runtime: Runtime::Codex,
            api: false,
        };
        let relay = Scope {
            runtime: Runtime::Codex,
            api: true,
        };
        let resolve = |scope: Scope, t: &ThreadRow| scope.saved_route(t, &saved, Some("codeox"));
        assert_eq!(
            resolve(native, &row("openai", None)),
            Some(Route::CODEX_SUBSCRIPTION)
        );
        assert_eq!(
            resolve(relay, &row("codeox", Some("vendor/demo"))),
            Some(Route::codex_api(saved[0].clone()))
        );
        assert_eq!(
            resolve(native, &row("external-vendor", Some("vendor/demo"))),
            None
        );
        assert_eq!(resolve(native, &row("codeox", Some("vendor/demo"))), None);
        assert_eq!(resolve(relay, &row("openai", None)), None);
        assert_eq!(resolve(relay, &row("codeox", None)), None);
    }

    #[test]
    fn a_cold_parents_last_worker_update_survives_a_catalog_snapshot() {
        use crate::platform::CatalogEvent;
        use ox_desk_core::host_protocol::{Scope as Origin, SessionView};
        let project = Path::new("/project");
        let scope = Origin {
            project: project.into(),
            route: Route::CODEX_SUBSCRIPTION,
        };
        let view = SessionView {
            id: "parent".into(),
            title: "Build".into(),
            parent: None,
            updated_at: 1,
            status: "idle".into(),
            capabilities: vec![],
            detail: serde_json::json!({"owned":true, "worker_notice":{"job_id": 42, "status": "interrupted"}}),
        };
        let mut library = Discovery::default();
        assert!(library.live_event(CatalogEvent::Replace(scope.clone(), vec![view.clone()])));
        assert_eq!(
            library.worker_notice(project, &scope.route, "parent"),
            Some("Worker #42 interrupted")
        );
        assert!(!library.live_event(CatalogEvent::Update(scope.clone(), view)));
        assert!(library.live_event(CatalogEvent::Replace(scope.clone(), vec![])));
        assert_eq!(library.worker_notice(project, &scope.route, "parent"), None);
    }

    #[test]
    fn global_sessions_arrive_without_discovery_and_keep_their_exact_route() {
        use crate::platform::CatalogEvent;
        use ox_desk_core::host_protocol::{Scope as Origin, SessionView};
        let project = Path::new("/other");
        let route = Route::codex_api("vendor/demo".into());
        let origin = Origin {
            project: project.into(),
            route: route.clone(),
        };
        let detail = serde_json::json!({"owned":true,"row":{"cwd":project,"id":"phone","modelProvider":"codeox","preview":"From my phone"}});
        let mut session = SessionView {
            id: "phone".into(),
            title: "From my phone".into(),
            parent: None,
            status: "running".into(),
            updated_at: 1,
            capabilities: vec![],
            detail,
        };
        let mut library = Discovery::default();
        assert!(library.live_event(CatalogEvent::Update(origin.clone(), session.clone())));
        let saved = &library.hosted[0].saved;
        assert_eq!(
            library.route_status(project, saved.scope, &saved.row),
            Some((route.clone(), Some("Running")))
        );
        assert_eq!(library.waiting_count(project, &route), 0);
        assert!(!library.live_event(CatalogEvent::Update(origin.clone(), session.clone())));
        session.status = "needs_input".into();
        assert!(library.live_event(CatalogEvent::Update(origin.clone(), session.clone())));
        let saved = &library.hosted[0].saved;
        assert_eq!(
            library.route_status(project, saved.scope, &saved.row),
            Some((route.clone(), Some("Needs you")))
        );
        assert_eq!(library.waiting_count(project, &route), 1);
        // The Home scene shows what the host says now, and nothing once it is offline.
        let waiting = |library: &Discovery| (library.fleet().live, library.fleet().waiting);
        assert_eq!(waiting(&library), (0, 1));
        assert!(library.live_event(CatalogEvent::DraftWaiting(origin.clone(), true)));
        assert_eq!(waiting(&library), (0, 2));
        let lost = || CatalogEvent::Disconnected(std::io::ErrorKind::BrokenPipe);
        assert!(library.live_event(lost()));
        assert!(!library.live_event(lost()));
        assert_eq!(waiting(&library), (0, 0));
        assert!(library.live_event(CatalogEvent::DraftWaiting(origin.clone(), false)));
        assert_eq!(waiting(&library), (0, 1));
        session.status = "running".into();
        assert!(library.live_event(CatalogEvent::Update(origin.clone(), session)));
        assert_eq!(waiting(&library), (1, 0));
        let archived = std::collections::HashSet::from(["phone".to_owned()]);
        assert!(library.live_event(CatalogEvent::Archived(origin.clone(), archived)));
        assert_eq!(waiting(&library), (0, 0));

        library.replace(Runtime::Codex, Some(true), vec![]);
        assert_eq!(library.all().count(), 1);
        assert!(library.live_event(CatalogEvent::Replace(origin, vec![])));
        assert_eq!(library.all().count(), 0);
        assert_eq!(library.waiting_count(project, &route), 0);
    }

    #[test]
    fn refreshing_one_home_removes_archived_rows_without_touching_the_other_home() {
        let mut library = Discovery::default();
        let project = Path::new("/work");
        let native = Scope {
            runtime: Runtime::Codex,
            api: false,
        };
        let relay = Scope {
            runtime: Runtime::Codex,
            api: true,
        };
        let row = |scope| super::Saved {
            row: serde_json::from_value::<ThreadRow>(
                serde_json::json!({"id":"duplicate","cwd":project,"modelProvider":"openai"}),
            )
            .unwrap(),
            scope,
            origin: None,
            available_route: None,
        };
        library.replace(Runtime::Codex, Some(false), vec![row(native)]);
        library.replace(Runtime::Codex, Some(true), vec![row(relay)]);
        library.replace(Runtime::Codex, Some(false), vec![]);
        assert_eq!(library.rows.len(), 1);
        assert!(library.removed(project, native, "duplicate"));
        assert!(!library.removed(project, relay, "duplicate"));
        library.replace(Runtime::Codex, Some(false), vec![row(native)]);
        assert!(!library.removed(project, native, "duplicate"));
        assert_eq!(library.rows.len(), 2);
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum StatusFilter {
    Running,
    Waiting,
    Finished,
    Pinned,
    /// Threads taken off the list with "Remove from list".
    Removed,
}

/// Live counts behind the sidebar's arcade filter chips.
#[derive(Clone, Copy, Default)]
pub(super) struct FilterCounts {
    pub all: usize,
    pub live: usize,
    pub needs: usize,
    pub pinned: usize,
    pub removed: usize,
}

impl Host {
    /// Open a live session the person clicked in the LIVE SESSIONS panel.
    pub(super) fn open_live_session(
        &mut self,
        scope: ox_desk_core::host_protocol::Scope,
        thread: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let project = PathBuf::from(&scope.project);
        // The LIVE SESSIONS panel can name a thread the navigation index has
        // not seen. Close the drawer and jump straight to the exact thread
        // instead of only opening its folder.
        self.close_drawer(window, cx);
        if let Some((row, row_scope)) = self.find_row(&project, &thread, Some(&scope.route), cx) {
            self.activate_row(project, row_scope, row, window, cx);
        } else {
            self.show_thread(scope, Some(thread), None, window, cx);
        }
    }

    pub(super) fn filter_control(
        &self,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let value = self.filter.read(cx).value().to_string();
        let (status, _) = split_status_filter(&value.to_lowercase());
        let counts = self.discovery.filter_counts;
        let filter = self.filter.clone();
        let choices = [
            ("All", "", counts.all, None),
            (
                "Live",
                "is:running",
                counts.live,
                Some(StatusFilter::Running),
            ),
            (
                "Needs you",
                "is:waiting",
                counts.needs,
                Some(StatusFilter::Waiting),
            ),
            (
                "Pinned",
                "is:pinned",
                counts.pinned,
                Some(StatusFilter::Pinned),
            ),
        ];
        let removed = (
            "Removed",
            "is:removed",
            counts.removed,
            Some(StatusFilter::Removed),
        );
        let offered = choices.into_iter().chain(
            // Listed once something was removed, so it can be put back.
            (counts.removed > 0 || status == Some(StatusFilter::Removed)).then_some(removed),
        );
        let label = if status == Some(StatusFilter::Finished) {
            "Finished"
        } else if status == Some(StatusFilter::Removed) {
            "Removed"
        } else {
            choices
                .iter()
                .find(|(_, _, _, choice)| *choice == status)
                .map_or(
                    "Filter",
                    |(label, ..)| if status.is_some() { *label } else { "Filter" },
                )
        };
        crate::kit::toolbar_button(p, "thread-filter", label, true, |_, _, _| {}).dropdown_menu(
            move |mut menu, _, _| {
                for (label, token, count, choice) in offered.clone() {
                    let filter = filter.clone();
                    menu = menu.item(
                        crate::kit::menu_item(format!("{label} · {count}"))
                            .checked(choice == status)
                            .on_click(move |_, w, cx| {
                                let next = select_status_filter(&filter.read(cx).value(), token);
                                filter.update(cx, |field, cx| field.set_value(next, w, cx));
                            }),
                    );
                }
                let filter = filter.clone();
                menu.separator()
                    .item(crate::kit::menu_item("Clear search and filters").on_click(
                        move |_, w, cx| filter.update(cx, |field, cx| field.set_value("", w, cx)),
                    ))
            },
        )
    }
}

/// Whether a thread appears in the list. A removed one does while it waits for an answer.
fn listed(hidden: bool, waiting: bool) -> bool {
    !hidden || waiting
}

/// Whether a thread takes part in building the tree. `is:removed` keeps every one, as the
/// other filters do, so a removed worker still finds a lead that was not removed. The
/// filter itself then decides which of them match.
fn candidate(hidden: bool, waiting: bool, filter: Option<StatusFilter>) -> bool {
    filter == Some(StatusFilter::Removed) || listed(hidden, waiting)
}

/// Split a leading or trailing `is:` token from the catalog search text.
pub(super) fn split_status_filter(query: &str) -> (Option<StatusFilter>, String) {
    let mut filter = None;
    let rest: Vec<&str> = query
        .split_whitespace()
        .filter(|word| {
            let found = match *word {
                "is:running" => Some(StatusFilter::Running),
                "is:waiting" | "is:approval" => Some(StatusFilter::Waiting),
                "is:finished" | "is:done" => Some(StatusFilter::Finished),
                "is:pinned" => Some(StatusFilter::Pinned),
                "is:removed" => Some(StatusFilter::Removed),
                _ => None,
            };
            filter = filter.or(found);
            found.is_none()
        })
        .collect();
    (filter, rest.join(" "))
}

/// Multi-word sidebar search: every whitespace-separated token must appear,
/// case-insensitively, in at least one of `fields`. Fields are usually the
/// title, preview, project path and route.
pub(super) fn matches_all_words<'a>(
    query: &str,
    fields: impl IntoIterator<Item = &'a str>,
) -> bool {
    let fields: Vec<String> = fields.into_iter().map(str::to_lowercase).collect();
    query.split_whitespace().all(|word| {
        let word = word.to_lowercase();
        fields.iter().any(|field| field.contains(&word))
    })
}

#[cfg(test)]
mod status_filter_tests {
    use super::{StatusFilter, candidate, listed, matches_all_words, split_status_filter};

    #[test]
    fn a_removed_thread_has_a_filter_and_shows_while_it_waits() {
        assert_eq!(
            split_status_filter("is:removed notes"),
            (Some(StatusFilter::Removed), "notes".into())
        );
        assert!(listed(false, false) && listed(false, true));
        assert!(listed(true, true));
        assert!(!listed(true, false));
        assert!(!candidate(true, false, None));
    }

    #[test]
    fn a_removed_worker_stays_under_a_lead_that_was_not_removed() {
        // (key, parent, removed): a lead, its removed worker, and an unrelated thread.
        let threads = [
            ("lead", None, false),
            ("worker", Some("lead"), true),
            ("other", None, false),
        ];
        let filter = Some(StatusFilter::Removed);
        let forest: Vec<_> = threads
            .iter()
            .filter(|(_, _, removed)| candidate(*removed, false, filter))
            .map(|&(key, parent, removed)| (key, parent, parent.is_some(), removed))
            .collect();
        let rows = crate::session_forest::project(&forest);
        let shown: Vec<_> = rows
            .iter()
            .map(|row| {
                (
                    forest[row.index].0,
                    row.parent.map(|p| forest[p].0),
                    row.detached,
                )
            })
            .collect();
        assert_eq!(
            shown,
            [("lead", None, false), ("worker", Some("lead"), false)]
        );
    }

    #[test]
    fn status_tokens_leave_the_text_query() {
        assert_eq!(
            split_status_filter("is:running fix"),
            (Some(StatusFilter::Running), "fix".into())
        );
        assert_eq!(
            split_status_filter("tests is:waiting"),
            (Some(StatusFilter::Waiting), "tests".into())
        );
        assert_eq!(
            split_status_filter("is:finished"),
            (Some(StatusFilter::Finished), String::new())
        );
        assert_eq!(split_status_filter("plain"), (None, "plain".into()));
    }

    #[test]
    fn every_search_word_must_match_a_field() {
        let fields = ["Fix flaky test", "codex · running", "/work/ox"];
        assert!(matches_all_words("fix", fields));
        assert!(matches_all_words("FIX codex", fields));
        assert!(matches_all_words("flaky /work", fields));
        assert!(!matches_all_words("fix claude", fields));
        assert!(matches_all_words("   ", fields));
    }
}

#[cfg(test)]
mod parent_link_tests {
    use super::{ParentLink, Scope, resolve_parent_key};
    use ox_desk_core::origin::{Origin, Relation};
    use ox_desk_core::runtime::{Route, Runtime};
    use std::collections::HashMap;
    use std::path::PathBuf;

    fn origin(
        relation: Relation,
        project: &str,
        scope: Option<ox_desk_core::host_protocol::Scope>,
        session: Option<&str>,
    ) -> Origin {
        serde_json::from_value(serde_json::json!({
            "relation": relation,
            "parent": {"project": project, "scope": scope, "session": session, "runtime": "codex"},
            "launch": "helper:fixture",
            "by_operator": false,
            "runtime": "codex",
            "route": {"runtime": "codex", "billing": {"api": "fixture/demo"}},
            "mode": "session",
            "job_id": 4,
            "requested": "read",
            "ceiling": "read",
            "source": null
        }))
        .unwrap()
    }

    fn hosted_parent() -> ox_desk_core::host_protocol::Scope {
        ox_desk_core::host_protocol::Scope {
            project: PathBuf::from("/work/parent"),
            route: Route::CODEX_SUBSCRIPTION,
        }
    }

    #[test]
    fn worker_lineage_survives_richer_native_rows_in_either_catalog_order() {
        use super::{Indexed, Location};
        for host_first in [true, false] {
            let candidate = |host: bool| Indexed {
                order: (if host { 2 } else { 1 }, 0),
                loc: if host {
                    Location::Hosted(0)
                } else {
                    Location::Saved(0)
                },
                parent: host.then(|| "p".to_owned()),
                worker: host,
                route: None,
                row_route: if host {
                    None
                } else {
                    Some(Route::CODEX_SUBSCRIPTION)
                },
                status: if host { Some("Ended") } else { Some("Running") },
                quality: (true, !host, false, false, false, false, 0),
                origin: host.then(|| {
                    origin(
                        Relation::Worker,
                        "/work/parent",
                        Some(hosted_parent()),
                        Some("p"),
                    )
                }),
                result: None,
                matched: true,
                linked: if host {
                    super::linked_worker_roster(&serde_json::json!([{
                        "job": 7, "host": "n0rpan-id", "name": "n0rpan", "title": null,
                        "route": Route::CODEX_SUBSCRIPTION, "status": "running", "target": null,
                    }]))
                } else {
                    Vec::new()
                },
            };
            let mut row = candidate(host_first);
            row.merge(candidate(!host_first));
            assert!(matches!(row.loc, Location::Saved(0)));
            assert_eq!(row.status, Some("Running"));
            assert_eq!(row.row_route, Some(Route::CODEX_SUBSCRIPTION));
            assert_eq!(row.order.0, 2);
            assert_eq!(row.parent.as_deref(), Some("p"));
            assert_eq!(
                row.linked.iter().map(|w| w.job).collect::<Vec<_>>(),
                [7],
                "the host's compact linked-worker roster survives a richer native row"
            );
            let parent = ParentLink::from_origin(row.origin.as_ref().unwrap()).unwrap();
            assert_eq!(
                (parent.id.as_str(), parent.route),
                ("p", Some(Route::CODEX_SUBSCRIPTION))
            );
        }
    }

    #[test]
    fn worker_results_track_status_on_a_different_checkout_and_route() {
        use crate::platform::CatalogEvent;
        use ox_desk_core::host_protocol::SessionView;

        let parent = hosted_parent();
        let worker = ox_desk_core::host_protocol::Scope {
            project: "/work/worker".into(),
            route: Route::codex_api("fixture/demo".into()),
        };
        let mut view = SessionView {
            id: "worker".into(),
            title: "Review".into(),
            parent: Some("p".into()),
            status: "needs_input".into(),
            updated_at: 1,
            capabilities: vec![],
            detail: serde_json::json!({
                "owned": true,
                "row": {"id": "worker", "cwd": worker.project, "modelProvider": "codeox"},
                "origin": origin(Relation::Worker, "/work/parent", Some(parent.clone()), Some("p"))
            }),
        };
        let mut discovery = super::Discovery::default();
        let key = (parent, "p".to_owned());
        assert!(discovery.live_event(CatalogEvent::Update(worker.clone(), view.clone())));
        let results = discovery.worker_results(|_| None);
        let result = &results[&key][0];
        assert_eq!(result.target.project, worker.project);
        assert_eq!(result.target.route.as_ref(), Some(&worker.route));
        assert_eq!(result.target.id, "worker");
        assert_eq!(result.status, "Needs you");
        assert!(result.active);

        view.status = "failed".into();
        assert!(discovery.live_event(CatalogEvent::Update(worker, view)));
        let results = discovery.worker_results(|_| None);
        assert_eq!(results[&key][0].status, "Failed");
        assert!(!results[&key][0].active);
    }

    #[test]
    fn a_worker_takes_its_project_and_route_from_the_recorded_parent_scope() {
        let link = ParentLink::from_origin(&origin(
            Relation::Worker,
            "/elsewhere",
            Some(hosted_parent()),
            Some("p"),
        ))
        .unwrap();
        assert_eq!(link.project, PathBuf::from("/work/parent"));
        assert_eq!(link.route, Some(Route::CODEX_SUBSCRIPTION));
        assert_eq!(link.id, "p");
    }

    #[test]
    fn cold_workers_panel_uses_the_recorded_route_and_live_status_replaces_history() {
        use crate::platform::{CatalogEvent, DiscoveredSession};
        use ox_desk_core::host_protocol::{Scope as HostScope, SessionView};
        let stamp = crate::session_forest::worker_stamp(Runtime::Claude, Runtime::Codex);
        let parent = stamp.parent.scope.clone().unwrap();
        let worker = HostScope {
            project: "/review".into(),
            route: Route::codex_api("vendor/review".into()),
        };
        let mut stamp = stamp;
        stamp.route = worker.route.clone();
        let mut view = SessionView {
            id: "worker".into(),
            title: "Review".into(),
            parent: Some("lead".into()),
            status: "saved".into(),
            updated_at: 1,
            capabilities: vec!["open".into()],
            detail: serde_json::json!({"origin":stamp, "worker":true,
                "row":{"id":"worker", "cwd":worker.project, "modelProvider":"codeox", "model":"vendor/review"}}),
        };
        let mut discovery = super::Discovery::default();
        discovery.replace(
            Runtime::Codex,
            Some(true),
            vec![
                DiscoveredSession::from_view(&worker, view.clone())
                    .unwrap()
                    .into(),
            ],
        );
        discovery.index_history();
        let saved = &discovery.rows[0];
        assert_eq!(
            discovery.historical_route(&worker.project, saved.scope, &saved.row),
            Some(&worker.route)
        );
        assert_eq!(saved.origin.as_deref(), Some(&stamp));
        let key = (parent, "lead".to_owned());
        let results = discovery.worker_results(|_| None);
        assert_eq!(results[&key].len(), 1);
        assert_eq!(results[&key][0].target.route.as_ref(), Some(&worker.route));
        assert_eq!(results[&key][0].status, "Open");
        // A live update for the same session provides status and keeps one row in the panel.
        view.detail["owned"] = true.into();
        view.status = "running".into();
        discovery.live_event(CatalogEvent::Update(worker, view));
        let results = discovery.worker_results(|_| None);
        assert_eq!(results[&key].len(), 1);
        assert_eq!(results[&key][0].status, "Running");
    }

    #[test]
    fn sidebar_and_back_to_lead_follow_all_worker_harness_pairs_across_checkouts() {
        use crate::session_forest::record_candidate;
        for parent in crate::session_forest::worker_runtimes() {
            for child in crate::session_forest::worker_runtimes() {
                let mut stamp = crate::session_forest::worker_stamp(parent, child);
                let scope = stamp.parent.scope.clone().unwrap();
                let other = if parent == Runtime::Codex {
                    Runtime::Claude
                } else {
                    Runtime::Codex
                };
                let mut right = ParentLink::from_origin(&stamp).unwrap();
                right.title = Some("Correct lead".into());
                let wrong = ParentLink {
                    route: Some(other.route(None)),
                    ..right.clone()
                };
                let worker = ox_desk_core::host_protocol::Scope {
                    project: "/review".into(),
                    route: stamp.route.clone(),
                };
                let mut directory = super::Discovery::default();
                let update = |stamp: &Origin| {
                    crate::platform::CatalogEvent::Update(
                        worker.clone(),
                        ox_desk_core::host_protocol::SessionView {
                            id: "worker".into(),
                            title: "Review".into(),
                            parent: None,
                            status: "running".into(),
                            updated_at: 1,
                            capabilities: vec![],
                            detail: serde_json::json!({"owned":true,"origin":stamp,
                            "row":{"id":"worker","cwd":worker.project,"modelProvider":"fixture"}}),
                        },
                    )
                };
                directory.live_event(update(&stamp));
                let results = directory.worker_results(|_| panic!("exact scope is authoritative"));
                let target = &results[&(scope.clone(), "lead".into())][0].target;
                assert_eq!(
                    (&target.project, target.route.as_ref()),
                    (&worker.project, Some(&worker.route))
                );

                let mut projects = HashMap::new();
                for lead in [&wrong, &right] {
                    for runtime in [lead.route.as_ref().map(|r| r.runtime), None] {
                        record_candidate(
                            &mut projects,
                            (lead.project.clone(), lead.id.clone(), runtime),
                            lead,
                        );
                    }
                }
                let routes = HashMap::from([(
                    (scope.project.clone(), scope.route.clone(), "lead".into()),
                    &right,
                )]);
                assert_eq!(
                    resolve_parent_key(&right, Some(parent), &routes, &projects),
                    Some(&right)
                );
                assert_eq!(
                    resolve_parent_key(&right, Some(parent), &HashMap::new(), &projects),
                    None
                );
                assert_eq!(
                    ParentLink::navigable(&stamp, Some(&wrong)).unwrap().route,
                    Some(scope.route.clone())
                );
                stamp.parent.scope = None;
                let unscoped = ParentLink::from_origin(&stamp).unwrap();
                assert_eq!(
                    resolve_parent_key(&unscoped, Some(parent), &routes, &projects),
                    Some(&right)
                );
                assert_eq!(
                    ParentLink::navigable(&stamp, Some(&right)),
                    Some(right.clone())
                );
                assert_eq!(ParentLink::navigable(&stamp, Some(&wrong)), None);
                let terminal_scope = |stamp: &Origin| {
                    let parent = ParentLink::from_origin(stamp)?;
                    let resolved =
                        resolve_parent_key(&parent, stamp.parent.runtime, &routes, &projects)?;
                    Some(ox_desk_core::host_protocol::Scope {
                        project: resolved.project.clone(),
                        route: resolved.route.clone()?,
                    })
                };
                directory.live_event(update(&stamp));
                let panel = directory.worker_results(terminal_scope);
                assert_eq!(
                    panel[&(scope.clone(), "lead".into())][0].target,
                    target.clone()
                );
                assert_eq!(panel.len(), 1);
                stamp.parent.runtime = None;
                directory.live_event(update(&stamp));
                assert!(directory.worker_results(terminal_scope).is_empty());
                assert_eq!(
                    resolve_parent_key(&unscoped, None, &routes, &projects),
                    None
                );
                assert_eq!(ParentLink::navigable(&stamp, Some(&unscoped)), None);
            }
        }
    }

    #[test]
    fn a_recorded_parent_resolves_its_exact_route_in_another_project() {
        let parent = ParentLink::from_origin(&origin(
            Relation::Worker,
            "/work/parent",
            Some(hosted_parent()),
            Some("p"),
        ))
        .unwrap();
        let by_scope = HashMap::from([(
            (
                PathBuf::from("/work/parent"),
                Route::CODEX_SUBSCRIPTION,
                "p".to_owned(),
            ),
            "parent-in-other-checkout",
        )]);
        let by_project = HashMap::new();
        assert_eq!(
            resolve_parent_key(&parent, None, &by_scope, &by_project),
            Some("parent-in-other-checkout")
        );
    }

    #[test]
    fn a_missing_stamped_route_does_not_attach_to_another_session() {
        let parent = ParentLink::from_origin(&origin(
            Relation::Worker,
            "/work/parent",
            Some(hosted_parent()),
            Some("p"),
        ))
        .unwrap();
        let by_scope = HashMap::new();
        let by_project = HashMap::from([(
            (PathBuf::from("/work/parent"), "p".to_owned(), None),
            Some("parent-in-this-project"),
        )]);
        assert_eq!(
            resolve_parent_key(&parent, None, &by_scope, &by_project),
            None
        );
    }

    #[test]
    fn a_project_only_origin_can_resolve_a_unique_parent_but_rejects_duplicates() {
        use crate::session_forest::record_candidate;
        let parent =
            ParentLink::from_origin(&origin(Relation::Worker, "/work/parent", None, Some("p")))
                .unwrap();
        let mut projects = HashMap::new();
        let key = (
            parent.project.clone(),
            parent.id.clone(),
            Some(Runtime::Codex),
        );
        record_candidate(&mut projects, key.clone(), "parent");
        assert_eq!(
            resolve_parent_key(&parent, Some(Runtime::Codex), &HashMap::new(), &projects),
            Some("parent")
        );
        record_candidate(&mut projects, key, "another route");
        assert_eq!(
            resolve_parent_key(&parent, Some(Runtime::Codex), &HashMap::new(), &projects),
            None
        );
    }

    #[test]
    fn native_parent_prefers_same_scope_then_a_unique_runtime_id_on_this_host() {
        use super::resolve_native_parent;
        use crate::session_forest::record_candidate;

        let checkout = PathBuf::from("/work/worker");
        let scope = Scope {
            runtime: Runtime::Codex,
            api: false,
        };
        let mut by_scope = HashMap::new();
        let mut by_runtime = HashMap::new();
        record_candidate(
            &mut by_runtime,
            (Runtime::Codex, "p".into()),
            &"another-checkout",
        );
        record_candidate(
            &mut by_runtime,
            (Runtime::Claude, "p".into()),
            &"another-runtime",
        );
        assert_eq!(
            resolve_native_parent(&checkout, scope, "p", &by_scope, &by_runtime),
            Some(&"another-checkout")
        );
        record_candidate(&mut by_runtime, (Runtime::Codex, "p".into()), &"duplicate");
        assert_eq!(
            resolve_native_parent(&checkout, scope, "p", &by_scope, &by_runtime),
            None
        );
        by_scope.insert((checkout.clone(), scope, "p".into()), &"same-checkout");
        assert_eq!(
            resolve_native_parent(&checkout, scope, "p", &by_scope, &by_runtime),
            Some(&"same-checkout")
        );
    }

    #[test]
    fn a_terminal_parent_keeps_its_project_and_handoffs_are_not_worker_parents() {
        let terminal = ParentLink::from_origin(&origin(
            Relation::Worker,
            "/work/parent",
            None,
            Some("native-7"),
        ))
        .unwrap();
        assert_eq!(terminal.project, PathBuf::from("/work/parent"));
        assert_eq!(terminal.route, None);
        assert_eq!(terminal.id, "native-7");
        assert!(
            ParentLink::from_origin(&origin(
                Relation::Handoff,
                "/source",
                Some(hosted_parent()),
                Some("p")
            ))
            .is_none()
        );
    }

    #[test]
    fn a_linked_workers_lead_is_never_resolved_in_the_receiving_hosts_catalog() {
        let mut worker = origin(
            Relation::Worker,
            "/work/parent",
            Some(hosted_parent()),
            Some("p"),
        );
        worker.linked = Some(Box::new(ox_desk_core::origin::LinkedParent {
            host: "source-host".into(),
            device: "source-registration".into(),
            request_id: "worker-request".into(),
            parent: worker.parent.clone(),
            verified_level: ox_desk_core::modes::Level::Read,
            link_ceiling: ox_desk_core::modes::Level::Read,
        }));
        assert!(ParentLink::from_origin(&worker).is_none());
    }
}
