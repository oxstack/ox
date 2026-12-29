//! Live navigation metadata for a single host, including unopened sessions.
mod cache;
pub(crate) mod tree;
use crate::platform::{CatalogEvent, CatalogWatch, DiscoveredSession, HostLink};
use gpui::{prelude::FluentBuilder, *};
use ox_desk_core::{
    host_protocol::{Scope, SessionView},
    store::{ThreadRow, replica},
};
use std::time::{Duration, Instant};
use std::{
    collections::{HashMap, HashSet},
    io,
};

#[derive(Default)]
struct Project {
    titles: HashMap<String, CatalogRow>,
    archived: HashSet<String>,
    waiting: HashSet<String>,
    draft_waiting: bool,
}

#[derive(Default)]
struct CatalogRow {
    title: String,
    native: Option<ThreadRow>,
    /// The host reported an active turn (`SessionView::status == "running"`).
    running: bool,
    origin: Option<Box<ox_desk_core::origin::Origin>>,
}
impl CatalogRow {
    fn live(view: SessionView) -> (String, Self) {
        let running = view.status == "running";
        let native = replica::row(&view);
        let origin = serde_json::from_value(view.detail["origin"].clone()).ok();
        (
            view.id,
            Self {
                title: view.title,
                native,
                running,
                origin,
            },
        )
    }
}
type Library = HashMap<Scope, HashMap<String, CatalogRow>>;

#[derive(Default)]
pub(super) struct Inventory {
    pub link: HostLink,
    pub(super) legacy_projects: bool,
    pub(super) recent: crate::workspace_state::LastWorkspace,
    pub(super) directory: Option<ox_desk_core::host_protocol::ProjectDirectory>,
    /// The projects the host defines; None for a host without them.
    pub(crate) defined: Option<crate::defined::Defined>,
    defined_request: u64,
    /// A repair of the host's projects file from the Projects page, and its notes.
    pub(crate) repair: crate::defined::Repair,
    projects: HashMap<Scope, Project>,
    saved: Library,
    previous: Vec<(Scope, Option<String>, String)>,
    previous_lineage: HashMap<(Scope, String), Lineage>,
    received_catalog: bool,
    complete_library: bool,
    cache_scheduled: bool,
    last_write: Option<Instant>,
    scan_requested: bool,
    scanning: bool,
    scan_started: Option<Instant>,
    scan_error: Option<String>,
    online: bool,
    info: Option<ox_desk_core::host_protocol::HostInfo>,
    error: Option<io::ErrorKind>,
    saved_sidebar: crate::sidebar_state::SidebarState,
    last_seen: Option<chrono::DateTime<chrono::Local>>,
    _watch: Option<CatalogWatch>,
}

impl Inventory {
    pub fn start(link: HostLink, cx: &mut Context<Self>) -> Self {
        let mut catalog = Self {
            link: link.clone(),
            ..Default::default()
        };
        let restored = cx.background_spawn(async move {
            let recent =
                crate::workspace_state::read_preference(&link.state_file("workspace.json"))
                    .unwrap_or_default();
            let saved_sidebar =
                crate::sidebar_state::SidebarState::load(&link.state_file("sidebar.json"));
            let snapshot = cache::Snapshot::read(&link);
            (recent, saved_sidebar, snapshot)
        });
        match catalog.link.watch_catalog(true) {
            Ok((watch, events)) => {
                catalog._watch = Some(watch);
                cx.spawn(async move |this, cx| {
                    let (recent, saved_sidebar, snapshot) = restored.await;
                    if this
                        .update(cx, |s, cx| {
                            s.recent = recent;
                            s.saved_sidebar = saved_sidebar;
                            if let Some(snapshot) = snapshot {
                                snapshot.restore(s);
                            }
                            cx.notify();
                        })
                        .is_err()
                    {
                        return;
                    }
                    while let Ok(first) = events.recv_async().await {
                        if this
                            .update(cx, |s, cx| {
                                let was_online = s.online;
                                for event in std::iter::once(first).chain(events.try_iter()) {
                                    if let CatalogEvent::Notice(notice) = &event {
                                        notice.show(&s.link, cx);
                                    } else {
                                        if let CatalogEvent::Host(info) = &event {
                                            if let Some(host) = s.link.remote() {
                                                if let Some(name) = info.name.as_deref() {
                                                    crate::preferences::host_renamed(
                                                        host, name, cx,
                                                    );
                                                }
                                            } else {
                                                crate::updates::observe_local_host_version(
                                                    &info.version,
                                                    cx,
                                                );
                                            }
                                        }
                                        if let CatalogEvent::Waiting(scope, ids) = &event {
                                            super::notifications::resolved(&s.link, scope, ids, cx);
                                        }
                                        s.receive(event);
                                    }
                                }
                                if s.online {
                                    s.schedule_cache(cx);
                                } else if was_online {
                                    s.save_cache(cx);
                                }
                                if s.scan_requested && s.scan_started.is_none() {
                                    s.load_saved(cx);
                                }
                                cx.notify();
                            })
                            .is_err()
                        {
                            break;
                        }
                    }
                })
                .detach();
            }
            Err(e) => {
                catalog.error = Some(e.kind());
                cx.spawn(async move |this, cx| {
                    let (recent, saved_sidebar, snapshot) = restored.await;
                    let _ = this.update(cx, |s, cx| {
                        s.recent = recent;
                        s.saved_sidebar = saved_sidebar;
                        if let Some(snapshot) = snapshot {
                            snapshot.restore(s);
                        }
                        cx.notify();
                    });
                })
                .detach();
            }
        }
        catalog
    }
    fn receive(&mut self, event: CatalogEvent) {
        if let CatalogEvent::Disconnected(reason) = event {
            if self.online {
                self.last_seen = Some(chrono::Local::now());
            }
            self.error = Some(reason);
            self.online = false;
            return;
        }
        self.last_seen = Some(chrono::Local::now());
        if !self.online {
            self.scan_started = None;
        }
        self.online = true;
        self.error = None;
        match event {
            CatalogEvent::Notice(_) => (),
            CatalogEvent::Projects(dir) => {
                self.legacy_projects = dir.is_none();
                self.directory = dir;
            }
            CatalogEvent::Defined(defined) => {
                // A reply to an edit or a refresh may be newer than this listing.
                self.defined_request = self.defined_request.wrapping_add(1);
                crate::defined::take_listing(&mut self.defined, defined);
            }
            CatalogEvent::NoHostStatus => self.info = None,
            CatalogEvent::Host(h) => self.info = Some(h),
            CatalogEvent::Reset => {
                self.received_catalog = true;
                self.projects.clear();
            }
            CatalogEvent::Archived(scope, ids) => {
                self.projects.entry(scope).or_default().archived = ids
            }
            CatalogEvent::DraftWaiting(scope, waiting) => {
                self.projects.entry(scope).or_default().draft_waiting = waiting
            }
            CatalogEvent::Waiting(scope, ids) => {
                self.projects.entry(scope).or_default().waiting = ids
            }
            CatalogEvent::Replace(scope, rows) => {
                self.projects.entry(scope).or_default().titles =
                    rows.into_iter().map(CatalogRow::live).collect();
            }
            CatalogEvent::Update(scope, row) => {
                let (id, row) = CatalogRow::live(row);
                self.projects
                    .entry(scope)
                    .or_default()
                    .titles
                    .insert(id, row);
            }
            CatalogEvent::Disconnected(_) => unreachable!(),
        }
    }

    /// Read the defined projects again, as other clients may have changed them.
    pub(crate) fn refresh_defined(&mut self, cx: &mut Context<Self>) {
        if !self.online || self.defined.is_none() {
            return;
        }
        self.defined_request = self.defined_request.wrapping_add(1);
        let request = self.defined_request;
        let link = self.link.clone();
        let task = cx.background_spawn(async move { link.defined_projects() });
        cx.spawn(async move |this, cx| {
            if let Ok(defined) = task.await {
                let _ = this.update(cx, |s, cx| {
                    if s.defined_request == request
                        && crate::defined::take_listing(&mut s.defined, defined)
                    {
                        cx.notify();
                    }
                });
            }
        })
        .detach();
    }
    /// Take the projects a host returned after an edit, unless a newer listing is held.
    pub(crate) fn set_defined(&mut self, edited: &crate::defined::Edited, cx: &mut Context<Self>) {
        self.defined_request = self.defined_request.wrapping_add(1);
        if let Some(defined) = &mut self.defined
            && defined.take(edited)
        {
            cx.notify();
        }
    }

    pub(super) fn load_saved(&mut self, cx: &mut Context<Self>) {
        self.scan_requested = true;
        if !self.online
            || self.scanning
            || self
                .scan_started
                .is_some_and(|at| at.elapsed() < Duration::from_secs(60))
        {
            return;
        }
        self.scanning = true;
        self.scan_started = Some(Instant::now());
        let link = self.link.clone();
        let task = cx.background_spawn(async move { link.discover_rows(true) });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |s, cx| {
                s.scanning = false;
                match result {
                    Ok((rows, errors)) => {
                        s.apply_discovered(rows, errors.is_empty());
                        s.scan_error = errors.first().cloned();
                        s.schedule_cache(cx);
                    }
                    Err(e) => s.scan_error = Some(e.to_string()),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }
    fn apply_discovered(&mut self, rows: Vec<DiscoveredSession>, complete: bool) {
        let mut saved = Library::new();
        for session in rows {
            saved.entry(session.scope).or_default().insert(
                session.row.id.clone(),
                CatalogRow {
                    title: session.row.title().to_owned(),
                    native: Some(session.row),
                    origin: session.origin,
                    running: false,
                },
            );
        }
        self.apply_saved(saved, complete);
    }

    fn apply_saved(&mut self, rows: Library, complete: bool) {
        if complete {
            self.complete_library = true;
            self.saved = rows;
        } else {
            for (scope, items) in rows {
                self.saved.entry(scope).or_default().extend(items);
            }
        }
    }
    pub(super) fn native_row(&self, scope: &Scope, id: &str) -> Option<&ThreadRow> {
        self.projects
            .get(scope)
            .and_then(|p| p.titles.get(id))
            .and_then(|r| r.native.as_ref())
            .or_else(|| self.saved.get(scope)?.get(id)?.native.as_ref())
    }
    fn lineage(&self, scope: &Scope, id: &str) -> Lineage {
        let origin = self
            .projects
            .get(scope)
            .and_then(|p| p.titles.get(id))
            .and_then(|row| row.origin.as_ref())
            .or_else(|| self.saved.get(scope)?.get(id)?.origin.as_ref());
        if let Some(origin) = origin {
            use ox_desk_core::origin::Relation;
            if origin.relation == Relation::Handoff || origin.handoff.is_some() {
                return Lineage::default();
            }
            let (host, parent) = origin
                .linked
                .as_ref()
                .map_or((None, &origin.parent), |linked| {
                    (Some(linked.host.clone()), &linked.parent)
                });
            return Lineage {
                worker: true,
                subagent: false,
                parent: parent.session.as_ref().map(|id| Parent {
                    host,
                    scope: parent.scope.clone(),
                    project: parent.project.clone(),
                    runtime: parent.runtime,
                    native_fallback: false,
                    id: id.clone(),
                }),
            };
        }
        // An older host can omit launch details on a native history row. Its bare parent
        // id must not replace a previously verified worker's checkout and route.
        let cached = self.previous_lineage.get(&(scope.clone(), id.to_owned()));
        if let Some(stamped) = cached.filter(|lineage| {
            lineage
                .parent
                .as_ref()
                .is_some_and(|parent| !parent.native_fallback)
        }) {
            return stamped.clone();
        }
        if let Some(row) = self.native_row(scope, id) {
            return Lineage {
                worker: row.worker,
                subagent: !row.worker && row.parent_thread_id.is_some(),
                parent: row.parent_thread_id.as_ref().map(|id| Parent {
                    host: None,
                    scope: Some(scope.clone()),
                    project: scope.project.clone(),
                    runtime: Some(scope.route.runtime),
                    native_fallback: true,
                    id: id.clone(),
                }),
            };
        }
        cached.cloned().unwrap_or_default()
    }

    pub fn display_name(&self) -> &str {
        self.info
            .as_ref()
            .and_then(|h| h.name.as_deref())
            .unwrap_or_else(|| {
                self.link
                    .remote()
                    .map_or("This computer", |h| h.name.as_str())
            })
    }
    pub fn status(&self) -> String {
        if self.online {
            let status: String = self
                .info
                .as_ref()
                .and_then(|h| h.resources.as_ref())
                .map_or_else(
                    || "Connected".into(),
                    |r| {
                        format!(
                            "{} {} · {:.1} GiB available · load {:.1} · {} active workers",
                            r.os,
                            r.arch,
                            r.available_memory as f64 / 1_073_741_824.,
                            r.load_one_minute,
                            r.running_workers
                        )
                    },
                );
            let status = if self.scanning {
                format!("{status} · Loading saved sessions…")
            } else if self.scan_error.is_some() {
                format!("{status} · Some saved sessions unavailable")
            } else {
                status
            };
            return match self.info.as_ref().and_then(|host| host.mode_policy) {
                Some(policy)
                    if policy != ox_desk_core::host_policy::HostPolicy::FollowInterface =>
                {
                    format!("{status} · {}", policy.label())
                }
                _ => status,
            };
        }
        match self.error {
            Some(io::ErrorKind::Unsupported) => "Needs update".into(),
            Some(io::ErrorKind::PermissionDenied) => "Pairing needs attention".into(),
            Some(_) => self.last_seen.as_ref().map_or_else(
                || "Offline".into(),
                |t| {
                    let state = if self.received_catalog
                        && chrono::Local::now().signed_duration_since(*t).num_seconds() < 5
                    {
                        "Reconnecting"
                    } else {
                        "Offline"
                    };
                    format!("{state} · last seen {}", t.format("%a %H:%M"))
                },
            ),
            None => "Connecting…".into(),
        }
    }
    pub fn rows(&self, waiting_only: bool) -> Vec<(Scope, Option<String>, String)> {
        let mut rows = Vec::new();
        for (scope, project) in &self.projects {
            let add = |id: &String| {
                (
                    scope.clone(),
                    Some(id.clone()),
                    project
                        .titles
                        .get(id)
                        .map(|r| &r.title)
                        .filter(|t| !t.is_empty())
                        .unwrap_or(id)
                        .clone(),
                )
            };
            if waiting_only {
                rows.extend(project.waiting.iter().map(add));
                if project.draft_waiting {
                    rows.push((scope.clone(), None, "New session approval".into()));
                }
            } else {
                rows.extend(
                    project
                        .titles
                        .keys()
                        .filter(|id| !project.archived.contains(*id))
                        .map(add),
                );
            }
        }
        if !waiting_only {
            for (scope, saved) in &self.saved {
                let live = self.projects.get(scope);
                for (id, entry) in saved {
                    let title = &entry.title;
                    if live.is_some_and(|p| p.titles.contains_key(id) || p.archived.contains(id)) {
                        continue;
                    }
                    rows.push((
                        scope.clone(),
                        Some(id.clone()),
                        if title.is_empty() { id } else { title }.clone(),
                    ));
                }
            }
        }
        if !waiting_only && !self.online && !self.complete_library {
            self.add_last_seen(&mut rows);
        }
        rows.sort_by(|a, b| (&a.0.project, &a.2, &a.1).cmp(&(&b.0.project, &b.2, &b.1)));
        rows
    }

    /// Every non-archived session the host reports as running, for the palette's
    /// `is:running` token.
    pub fn running_rows(&self) -> Vec<(Scope, Option<String>, String)> {
        let mut rows = Vec::new();
        for (scope, project) in &self.projects {
            for (id, row) in &project.titles {
                if row.running && !project.archived.contains(id) {
                    rows.push((
                        scope.clone(),
                        Some(id.clone()),
                        if row.title.is_empty() {
                            id.clone()
                        } else {
                            row.title.clone()
                        },
                    ));
                }
            }
        }
        rows.sort_by(|a, b| (&a.0.project, &a.2, &a.1).cmp(&(&b.0.project, &b.2, &b.1)));
        rows
    }
    fn can_open(&self, scope: Option<&Scope>, thread: Option<&str>) -> bool {
        if !self.online {
            return false;
        }
        let Some(scope) = scope else {
            return thread.is_none();
        };
        let live = self.projects.get(scope);
        match thread {
            Some(id) => {
                live.is_some_and(|p| p.waiting.contains(id))
                    || (!live.is_some_and(|p| p.archived.contains(id))
                        && (live.is_some_and(|p| p.titles.contains_key(id))
                            || self
                                .saved
                                .get(scope)
                                .is_some_and(|rows| rows.contains_key(id))))
            }
            None => live.is_some_and(|p| p.draft_waiting),
        }
    }
    pub fn waiting(&self) -> usize {
        self.projects
            .values()
            .map(|p| p.waiting.len() + usize::from(p.draft_waiting))
            .sum()
    }
    pub fn running(&self) -> usize {
        self.projects
            .values()
            .map(|project| {
                let live = |(id, row): &(&String, &CatalogRow)| {
                    row.running && !project.archived.contains(*id)
                };
                project.titles.iter().filter(live).count()
            })
            .sum()
    }
    pub fn online(&self) -> bool {
        self.online
    }
}

#[derive(Clone)]
pub(crate) struct HandoffDestination {
    pub registration: EntityId,
    pub repository: String,
    pub link: HostLink,
    pub id: String,
    pub name: String,
    pub project: std::path::PathBuf,
    pub routes: Vec<ox_desk_core::store::Route>,
}

pub(crate) struct EnsureInventory {
    pub query: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct Destination {
    pub host: Option<String>,
    registration: EntityId,
    pub scope: Option<Scope>,
    pub thread: Option<String>,
}
#[derive(Clone, Default, serde::Deserialize, serde::Serialize)]
struct Lineage {
    worker: bool,
    subagent: bool,
    parent: Option<Parent>,
}

impl Lineage {
    fn role(&self) -> Option<&'static str> {
        if self.worker {
            Some("Worker")
        } else if self.subagent {
            Some("Subagent")
        } else {
            None
        }
    }
}

#[derive(Clone, serde::Deserialize, serde::Serialize)]
struct Parent {
    host: Option<String>,
    scope: Option<Scope>,
    project: std::path::PathBuf,
    runtime: Option<ox_desk_core::runtime::Runtime>,
    #[serde(default)]
    native_fallback: bool,
    id: String,
}

pub(crate) struct PaletteRow {
    pub title: String,
    pub context: String,
    pub target: Destination,
    pub online: bool,
    /// The row is waiting for an approval, so the palette files it under
    /// NEEDS YOU even when a running token is also in the query.
    pub needs_you: bool,
    pub eligible: bool,
    pub parent: Option<Destination>,
    pub role: Option<&'static str>,
    pub depth: usize,
    detached: bool,
}
/// Resolve the full unfiltered inventory before Fleet and quick-open project their matches.
fn resolve_palette_parents(
    rows: &mut [PaletteRow],
    pending_parents: Vec<(usize, Parent)>,
    aliases: &HashMap<String, EntityId>,
) {
    let mut exact = HashMap::new();
    let mut by_project = HashMap::new();
    let mut by_runtime = HashMap::new();
    for (index, row) in rows.iter().enumerate() {
        if let (Some(scope), Some(id)) = (&row.target.scope, &row.target.thread) {
            let reg = row.target.registration;
            exact.insert((reg, scope.clone(), id.clone()), index);
            crate::session_forest::record_candidate(
                &mut by_runtime,
                (reg, scope.route.runtime, id.clone()),
                index,
            );
            for runtime in [Some(scope.route.runtime), None] {
                crate::session_forest::record_candidate(
                    &mut by_project,
                    (reg, scope.project.clone(), id.clone(), runtime),
                    index,
                );
            }
        }
    }
    for (index, parent) in pending_parents {
        let reg = if let Some(host) = parent.host {
            let Some(&reg) = aliases.get(&host) else {
                continue;
            };
            reg
        } else {
            rows[index].target.registration
        };
        let resolved = parent
            .scope
            .as_ref()
            .and_then(|scope| exact.get(&(reg, scope.clone(), parent.id.clone())))
            .or_else(|| {
                if parent.native_fallback {
                    by_runtime.get(&(reg, parent.runtime?, parent.id))?.as_ref()
                } else if parent.scope.is_none() {
                    by_project
                        .get(&(reg, parent.project, parent.id, parent.runtime))?
                        .as_ref()
                } else {
                    None
                }
            });
        rows[index].parent = resolved
            .filter(|&&parent| parent != index)
            .map(|&parent| rows[parent].target.clone());
    }
}

/// A slash command carries its own arguments, including worker and handoff destinations.
pub(crate) struct Query<'a> {
    hosts: Vec<&'a str>,
    labels: Vec<&'a str>,
    pub waiting: bool,
    pub running: bool,
    pub text: String,
}
impl<'a> Query<'a> {
    pub fn parse(raw: &'a str) -> Self {
        let mut query = Self {
            hosts: vec![],
            labels: vec![],
            waiting: false,
            running: false,
            text: String::new(),
        };
        let mut words = Vec::new();
        for word in raw.split_whitespace() {
            if let Some(name) = word.strip_prefix('@') {
                query.hosts.push(name);
            } else if let Some(label) = word.strip_prefix("label:") {
                query.labels.push(label);
            } else if word == "is:waiting" {
                query.waiting = true;
            } else if word == "is:running" {
                query.running = true;
            } else {
                words.push(word);
            }
        }
        query.text = words.join(" ");
        query
    }
    pub fn scoped(&self) -> bool {
        self.waiting || self.running || !self.hosts.is_empty() || !self.labels.is_empty()
    }
    fn accepts(&self, inventory: &Inventory, id: &Option<String>) -> bool {
        let name = inventory.display_name().to_lowercase();
        let saved = inventory.link.remote().map(|h| h.name.to_lowercase());
        self.hosts.iter().all(|q| {
            name.contains(q)
                || saved.as_deref().is_some_and(|s| s.contains(q))
                || id
                    .as_deref()
                    .or_else(|| inventory.info.as_ref()?.id.as_deref())
                    .is_some_and(|id| id.starts_with(q))
                || (id.is_none() && ("local".starts_with(q) || "this computer".contains(q)))
        }) && self.labels.iter().all(|q| {
            inventory
                .info
                .as_ref()
                .is_some_and(|h| h.labels.iter().any(|l| l.eq_ignore_ascii_case(q)))
        })
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Page {
    Projects,
    Sessions,
    Inbox,
}

pub(super) struct PageCache {
    page: Page,
    query: String,
    revision: u64,
    rows: std::sync::Arc<Vec<PaletteRow>>,
}

impl super::Workspace {
    /// What the threads of every host are doing. A host that is offline adds nothing: its last
    /// answer may no longer be true.
    pub(crate) fn scene_fleet(&self, cx: &App) -> ox_desk_core::home_scene::Fleet {
        let mut fleet = ox_desk_core::home_scene::Fleet::default();
        for entry in self.inventory.values() {
            let entry = entry.read(cx);
            if entry.online() {
                fleet.live += entry.running();
                fleet.waiting += entry.waiting();
            }
        }
        fleet
    }

    pub(super) fn ensure_library(&mut self, query: Option<&Query>, cx: &mut Context<Self>) {
        if query.is_none_or(Query::scoped)
            && self.local.is_some()
            && !self.inventory.contains_key(&None)
        {
            self.scoped_search = true;
            self.sync_inventory(cx);
        }
        for (id, host) in &self.inventory {
            if let Some(q) = query
                && (q.waiting
                    || (!q.scoped() && id == &self.active)
                    || (host.read(cx).online && !q.accepts(host.read(cx), id)))
            {
                continue;
            }
            host.update(cx, |h, cx| h.load_saved(cx));
        }
    }
    pub(crate) fn loading_results(&self, query: &Query, cx: &App) -> bool {
        self.inventory.iter().any(|(id, entry)| {
            let host = entry.read(cx);
            query.accepts(host, id)
                && ((!host.online && host.error.is_none()) || (host.scanning && !query.waiting))
        })
    }
    pub(super) fn sync_inventory(&mut self, cx: &mut Context<Self>) {
        super::notifications::remove_unpaired(cx);
        self.navigation_revision = self.navigation_revision.wrapping_add(1);
        cx.background_spawn(async { cache::remove_unpaired() })
            .detach();
        let saved = &cx.global::<crate::preferences::HostDirectory>().0;
        let mut links: Vec<_> = saved.iter().cloned().map(HostLink::Remote).collect();
        if (!links.is_empty() || self.scoped_search) && self.local.is_some() {
            links.push(HostLink::Local);
        }
        self.inventory.retain(|_, entry| {
            let current = &entry.read(cx).link;
            links.iter().any(|l| match (current.remote(), l.remote()) {
                (Some(a), Some(b)) => a.same_pairing(b) && a.origin == b.origin,
                (None, None) => true,
                _ => false,
            })
        });
        for link in links {
            let id = link.remote().map(|h| h.id.clone());
            self.inventory.entry(id).or_insert_with(|| {
                let entry = cx.new(|cx| Inventory::start(link, cx));
                cx.observe(&entry, |s, _, cx| s.fleet_changed(cx)).detach();
                entry
            });
        }
        self.tree
            .retain(&self.inventory.values().map(Entity::entity_id).collect());
    }
    pub(crate) fn palette_rows(
        &self,
        query: &Query,
        current: Option<(Option<&str>, &crate::sidebar_state::SidebarState)>,
        cx: &App,
    ) -> Vec<PaletteRow> {
        let mut rows = self.palette_rows_unsorted(query, current, cx);
        rows.sort_by(|a, b| {
            a.target
                .scope
                .is_some()
                .cmp(&b.target.scope.is_some())
                .then_with(|| {
                    (&a.title, &a.context, &a.target.host, &a.target.thread).cmp(&(
                        &b.title,
                        &b.context,
                        &b.target.host,
                        &b.target.thread,
                    ))
                })
        });
        rows
    }
    fn palette_rows_unsorted(
        &self,
        query: &Query,
        current: Option<(Option<&str>, &crate::sidebar_state::SidebarState)>,
        cx: &App,
    ) -> Vec<PaletteRow> {
        let mut rows = Vec::new();
        let mut counts = HashMap::new();
        let mut pending_parents = Vec::new();
        let mut aliases = HashMap::new();
        for entry in self.inventory.values() {
            *counts
                .entry(entry.read(cx).display_name().to_lowercase())
                .or_insert(0usize) += 1;
        }
        for (id, entry) in &self.inventory {
            let catalog = entry.read(cx);
            let accepts = query.accepts(catalog, id)
                && (query.scoped() || current.is_none_or(|(active, _)| id.as_deref() != active));
            if let Some(id) = catalog.info.as_ref().and_then(|info| info.id.as_ref()) {
                aliases.insert(id.clone(), entry.entity_id());
            }
            if let Some(id) = id {
                aliases.insert(id.clone(), entry.entity_id());
            }
            let name = catalog.display_name();
            let identity = catalog.link.remote().map_or("This computer".into(), |h| {
                ox_host_web::short_address(&h.origin)
            });
            let online = catalog.online();
            let name = if counts.get(&name.to_lowercase()).copied().unwrap_or(0) > 1 {
                format!("{name} ({identity})")
            } else {
                name.to_owned()
            };
            if accepts && !query.waiting && !query.running {
                rows.push(PaletteRow {
                    title: name.to_owned(),
                    context: format!("Host · {identity} · {}", catalog.status()),
                    target: Destination {
                        host: id.clone(),
                        registration: entry.entity_id(),
                        scope: None,
                        thread: None,
                    },
                    online,
                    needs_you: false,
                    eligible: true,
                    parent: None,
                    role: None,
                    depth: 0,
                    detached: false,
                });
            }
            let view = match id {
                None => self.local.as_ref(),
                Some(id) => self.hosts.get(id),
            };
            let sidebar = if let Some((_, sidebar)) =
                current.filter(|(active, _)| id.as_deref() == *active)
            {
                sidebar
            } else {
                view.map_or(&catalog.saved_sidebar, |v| v.read(cx).sidebar_state())
            };
            let waiting: HashSet<_> = (accepts && query.waiting)
                .then(|| catalog.rows(true))
                .into_iter()
                .flatten()
                .map(|(scope, id, _)| (scope, id))
                .collect();
            let running: HashSet<_> = (accepts && query.running)
                .then(|| catalog.running_rows())
                .into_iter()
                .flatten()
                .map(|(scope, id, _)| (scope, id))
                .collect();
            let mut listed = catalog.rows(false);
            if accepts && query.waiting {
                let existing: HashSet<_> = listed
                    .iter()
                    .map(|(scope, id, _)| (scope.clone(), id.clone()))
                    .collect();
                listed.extend(
                    catalog
                        .rows(true)
                        .into_iter()
                        .filter(|(scope, id, _)| !existing.contains(&(scope.clone(), id.clone()))),
                );
            }
            for (scope, thread, mut title) in listed {
                let key = (scope.clone(), thread.clone());
                let needs_you = waiting.contains(&key);
                let eligible = accepts
                    && ((!query.waiting && !query.running) || needs_you || running.contains(&key));
                if let Some(meta) = thread.as_ref().and_then(|sid| {
                    sidebar.thread(&crate::sidebar_state::ThreadMetaKey::new(
                        scope.project.clone(),
                        scope.route.runtime,
                        sid.clone(),
                    ))
                }) {
                    if meta.hidden && !needs_you {
                        continue;
                    }
                    if let Some(custom) = &meta.custom_title {
                        title.clone_from(custom);
                    }
                }
                let context = format!(
                    "{name} · {} · {}{}",
                    scope.project.display(),
                    scope.route.label(),
                    if online { "" } else { " · Offline" }
                );
                let lineage = thread
                    .as_deref()
                    .map(|id| catalog.lineage(&scope, id))
                    .unwrap_or_default();
                let role = lineage.role();
                if let Some(parent) = lineage.parent {
                    pending_parents.push((rows.len(), parent));
                }
                rows.push(PaletteRow {
                    title,
                    context,
                    target: Destination {
                        host: id.clone(),
                        registration: entry.entity_id(),
                        scope: Some(scope),
                        thread,
                    },
                    online,
                    needs_you,
                    eligible,
                    parent: None,
                    role,
                    depth: 0,
                    detached: false,
                });
            }
        }
        resolve_palette_parents(&mut rows, pending_parents, &aliases);
        rows
    }
    pub(crate) fn handoff_destinations(
        &self,
        link: &HostLink,
        path: &std::path::Path,
        cx: &App,
    ) -> Vec<HandoffDestination> {
        let current = link.remote().map(|h| h.id.clone());
        let Some(repo) = self
            .inventory
            .get(&current)
            .and_then(|e| e.read(cx).directory.as_ref())
            .and_then(|dir| dir.checkouts.iter().find(|p| p.path == path))
            .and_then(|p| p.repository.as_ref())
        else {
            return Vec::new();
        };
        let mut matches = Vec::new();
        for (id, e) in &self.inventory {
            let host = e.read(cx);
            if id == &current || !host.online() {
                continue;
            }
            let Some(dir) = &host.directory else { continue };
            let Some(uuid) = host.info.as_ref().and_then(|i| i.id.as_ref()) else {
                continue;
            };
            for p in dir
                .checkouts
                .iter()
                .filter(|p| p.repository.as_ref() == Some(repo))
            {
                matches.push(HandoffDestination {
                    registration: e.entity_id(),
                    repository: repo.clone(),
                    link: host.link.clone(),
                    id: uuid.clone(),
                    name: host.display_name().to_owned(),
                    project: p.path.clone(),
                    routes: dir.routes.clone(),
                });
            }
        }
        matches.sort_by(|a, b| (&a.name, &a.id, &a.project).cmp(&(&b.name, &b.id, &b.project)));
        let mut keyed: Vec<_> = matches
            .into_iter()
            .map(|m| (m.link.remote().map(|h| h.id.clone()), m))
            .collect();
        keyed = crate::app::overview::ordered(cx, keyed, |(host, _)| host);
        keyed.into_iter().map(|(_, m)| m).collect()
    }
    /// The inventory entry of the host `link` points at, as a handoff result names it.
    pub(crate) fn registration(&self, link: &HostLink) -> Option<EntityId> {
        self.inventory
            .get(&link.remote().map(|h| h.id.clone()))
            .map(|e| e.entity_id())
    }
    pub(crate) fn handoff_still_visible(
        &self,
        source: &Option<String>,
        target: &Option<String>,
        registration: EntityId,
    ) -> bool {
        self.settings.is_none()
            && self.page.is_none()
            && (&self.active == source || &self.active == target)
            && self
                .inventory
                .get(target)
                .is_some_and(|e| e.entity_id() == registration)
    }
    pub(crate) fn reachable(&self, target: &Destination, cx: &App) -> bool {
        self.inventory.get(&target.host).is_some_and(|i| {
            i.entity_id() == target.registration
                && i.read(cx)
                    .can_open(target.scope.as_ref(), target.thread.as_deref())
        })
    }
    pub(crate) fn linked_worker_lead(
        &self,
        lead: &ox_desk_core::origin::LinkedParent,
        cx: &App,
    ) -> Option<(String, Option<Destination>)> {
        let (host, _) = self.linked_host(&lead.host, cx)?;
        let label = format!("Lead on {}", self.host_name(host, cx));
        let destination = lead
            .parent
            .scope
            .as_ref()
            .zip(lead.parent.session.as_ref())
            .and_then(|(scope, thread)| self.linked_session(&lead.host, scope, thread, cx));
        Some((label, destination))
    }
    fn linked_host(&self, id: &str, cx: &App) -> Option<(&Option<String>, &Entity<Inventory>)> {
        self.inventory.iter().find(|(host, entry)| {
            host.as_deref() == Some(id)
                || entry
                    .read(cx)
                    .info
                    .as_ref()
                    .and_then(|info| info.id.as_deref())
                    == Some(id)
        })
    }
    pub(crate) fn linked_session(
        &self,
        id: &str,
        scope: &Scope,
        thread: &str,
        cx: &App,
    ) -> Option<Destination> {
        let (host, entry) = self.linked_host(id, cx)?;
        let destination = Destination {
            host: host.clone(),
            registration: entry.entity_id(),
            scope: Some(scope.clone()),
            thread: Some(thread.to_owned()),
        };
        self.reachable(&destination, cx).then_some(destination)
    }
    pub(crate) fn open_destination(
        &mut self,
        target: &Destination,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.reachable(target, cx) {
            return;
        }
        if let Some(scope) = &target.scope {
            self.open_result(
                target.host.clone(),
                scope.clone(),
                target.thread.clone(),
                w,
                cx,
            );
        } else if let Some(entry) = self.inventory.get(&target.host)
            && entry.read(cx).online()
        {
            if let Some(host) = entry.read(cx).link.remote().cloned() {
                self.select(host, w, cx);
            } else {
                self.set_active(None);
                self.show_workbench(cx);
                cx.notify();
            }
            if let Some(view) = self.visible_host() {
                view.update(cx, |h, cx| h.focus_selection(cx));
            }
        }
    }
    fn open_result(
        &mut self,
        id: Option<String>,
        scope: Scope,
        thread: Option<String>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_confirmed_result(id, scope, thread, false, w, cx)
    }
    pub(crate) fn open_confirmed_result(
        &mut self,
        id: Option<String>,
        scope: Scope,
        thread: Option<String>,
        confirmed: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(entry) = self.inventory.get(&id) else {
            return;
        };
        if !entry.read(cx).online()
            || (!confirmed && !entry.read(cx).can_open(Some(&scope), thread.as_deref()))
        {
            return;
        }
        let row = thread
            .as_deref()
            .and_then(|id| entry.read(cx).native_row(&scope, id))
            .cloned();
        self.open_resolved_result(id, scope, thread, row, w, cx);
    }
    pub(super) fn open_resolved_result(
        &mut self,
        id: Option<String>,
        scope: Scope,
        thread: Option<String>,
        row: Option<ThreadRow>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(entry) = self.inventory.get(&id) else {
            return;
        };
        if let Some(host) = entry.read(cx).link.remote().cloned()
            && !self.hosts.contains_key(&host.id)
        {
            self.show_project(host, scope.project.clone(), scope.route.clone(), w, cx);
        }
        let host = match &id {
            Some(id) => self.hosts.get(id),
            None => self.local.as_ref(),
        };
        if let Some(view) = host {
            view.update(cx, |host, cx| host.show_thread(scope, thread, row, w, cx));
            self.set_active(id);
            self.show_workbench(cx);
            cx.notify();
        }
    }
    pub(super) fn page_rows(&self, page: Page, cx: &App) -> std::sync::Arc<Vec<PaletteRow>> {
        let value = self.filter.read(cx).value().trim().to_lowercase();
        let revision = self.navigation_revision();
        if let Some(cache) = self.fleet_page_cache.borrow().as_ref()
            && cache.page == page
            && cache.revision == revision
            && cache.query == value
        {
            return std::sync::Arc::clone(&cache.rows);
        }
        let mut query = Query::parse(&value);
        query.waiting |= page == Page::Inbox;
        let mut rows = self.palette_rows_unsorted(&query, None, cx);
        rows.sort_by(|a, b| {
            (
                &a.target.host,
                a.target.scope.as_ref().map(|s| &s.project),
                &a.title,
            )
                .cmp(&(
                    &b.target.host,
                    b.target.scope.as_ref().map(|s| &s.project),
                    &b.title,
                ))
        });
        // Grouped by host in the operator's order, when they chose one.
        let rows = crate::app::overview::ordered(cx, rows, |row| &row.target.host);
        let forest: Vec<_> = rows
            .iter()
            .map(|row| {
                let text = format!("{} {}", row.title, row.context).to_lowercase();
                let matched = row.eligible
                    && query
                        .text
                        .split_whitespace()
                        .all(|term| text.contains(term));
                (
                    &row.target,
                    row.parent.as_ref(),
                    row.role.is_some(),
                    matched,
                )
            })
            .collect();
        let projection = crate::session_forest::project(&forest);
        let matched: Vec<_> = forest.iter().map(|row| row.3).collect();
        let mut rows: Vec<_> = rows.into_iter().map(Some).collect();
        let projected = std::sync::Arc::new(
            projection
                .into_iter()
                .map(|node| {
                    let mut row = rows[node.index].take().expect("forest rows are unique");
                    row.depth = node.depth;
                    row.detached = node.detached;
                    row.eligible = matched[node.index];
                    if let Some(role) = row.role {
                        let label = if node.detached && node.index == node.root {
                            format!("{role} without a visible lead")
                        } else {
                            role.to_owned()
                        };
                        row.context = format!("{label} · {}", row.context);
                    }
                    row
                })
                .collect::<Vec<_>>(),
        );
        *self.fleet_page_cache.borrow_mut() = Some(PageCache {
            page,
            query: value,
            revision,
            rows: std::sync::Arc::clone(&projected),
        });
        projected
    }
    /// The list the keyboard works on: the open page, or the search over every host.
    pub(super) fn listed_page(&self) -> Page {
        self.page
            .filter(|_| !self.searching)
            .unwrap_or(Page::Sessions)
    }

    /// The session Enter opens: the row the page highlights.
    pub(super) fn page_target(&self, page: Page, cx: &App) -> Option<Destination> {
        let rows = self.page_rows(page, cx);
        current_row(&rows, self.page_row).map(|at| rows[at].target.clone())
    }

    /// Move the page's keyboard row to the next one that can open.
    pub(super) fn step_page_row(&mut self, down: bool, cx: &mut Context<Self>) {
        let rows = self.page_rows(self.listed_page(), cx);
        let Some(at) = current_row(&rows, self.page_row) else {
            return;
        };
        let next = step_row(rows.iter().map(|r| r.online), at, down);
        self.page_row = Some(next);
        let heading = rows
            .iter()
            .position(|row| row.detached)
            .is_some_and(|start| next >= start);
        self.page_scroll
            .scroll_to_item(next + usize::from(heading), ScrollStrategy::Nearest);
        cx.notify();
    }

    pub(super) fn fleet_view(&self, page: Page, cx: &mut Context<Self>) -> impl IntoElement {
        use crate::{
            appearance::{Palette, Step},
            kit,
        };
        let p = Palette::get(cx);
        let rows = self.page_rows(page, cx);
        let title = if page == Page::Inbox {
            "Inbox"
        } else {
            "All sessions"
        };
        let mut panel = kit::page_column()
            .id("fleet-sessions")
            .flex_1()
            .min_h_0()
            .child(
                div()
                    .text_size(p.text(Step::Title))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(title),
            )
            .child(gpui_component::input::Input::new(&self.filter));
        if rows.is_empty() {
            let raw = self.filter.read(cx).value().to_lowercase();
            let msg = if self.loading_results(&Query::parse(&raw), cx) {
                "Loading sessions…"
            } else if page == Page::Inbox {
                "No matching sessions need a response."
            } else {
                "No matching sessions."
            };
            panel = panel.child(kit::small(p, msg));
        } else {
            // Keep the search input stationary. Only visible entries allocate controls or
            // register hit targets, including for a large fleet on a tiled display.
            let detached = rows.iter().position(|row| row.detached);
            let current = current_row(&rows, self.page_row);
            let row_height = f32::from(p.text(Step::Ui)) + f32::from(p.text(Step::Meta)) + 24.;
            panel = panel.child(
                uniform_list(
                    "fleet-session-results",
                    rows.len() + usize::from(detached.is_some()),
                    cx.processor(move |_, range: std::ops::Range<usize>, _, cx| {
                        range
                            .map(|index| {
                                if detached == Some(index) {
                                    return kit::row()
                                        .h(px(row_height))
                                        .px_3()
                                        .child(kit::small(p, "Workers without a visible lead"))
                                        .into_any_element();
                                }
                                let at = index
                                    - usize::from(detached.is_some_and(|start| index > start));
                                let row = &rows[at];
                                let target = row.target.clone();
                                kit::nav_row(
                                    ("fleet-result", index),
                                    format!("{} · {}", row.title, row.context),
                                    row_height,
                                    row.online,
                                    cx.listener(move |s, _, w, cx| {
                                        s.open_destination(&target, w, cx)
                                    }),
                                )
                                .when(Some(at) == current, |row| row.bg(rgb(p.hover)))
                                .child(
                                    kit::col()
                                        .pl(px(12. * row.depth.min(8) as f32))
                                        .min_w_0()
                                        .w_full()
                                        .overflow_hidden()
                                        .child(
                                            div()
                                                .truncate()
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_size(p.text(Step::Ui))
                                                .text_color(rgb(p.fg))
                                                .child(row.title.clone()),
                                        )
                                        .child(kit::small(p, row.context.clone()).truncate()),
                                )
                                .into_any_element()
                            })
                            .collect::<Vec<_>>()
                    }),
                )
                .track_scroll(&self.page_scroll)
                .flex_1()
                .min_h_0(),
            );
        }
        panel
    }
}

/// The row a page highlights and Enter opens: the one the arrow keys chose while it
/// can open, else the first match that can. A lead listed only to show where a
/// matching worker belongs is not a match, but the arrow keys still reach it.
fn current_row(rows: &[PaletteRow], chosen: Option<usize>) -> Option<usize> {
    chosen
        .filter(|at| rows.get(*at).is_some_and(|row| row.online))
        .or_else(|| rows.iter().position(|row| row.online && row.eligible))
}

/// The nearest row from `at` in one direction that can open, or `at` when there is none.
fn step_row(opens: impl Iterator<Item = bool>, at: usize, down: bool) -> usize {
    let mut open = opens
        .enumerate()
        .filter(|(_, opens)| *opens)
        .map(|(i, _)| i);
    if down {
        open.find(|i| *i > at)
    } else {
        open.take_while(|i| *i < at).last()
    }
    .unwrap_or(at)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ox_desk_core::store::Route;

    #[::core::prelude::v1::test]
    fn arrow_keys_skip_sessions_that_cannot_open() {
        let online = [true, false, true, false];
        let step = |at, down| step_row(online.into_iter(), at, down);
        assert_eq!(step(0, true), 2);
        assert_eq!(step(2, true), 2);
        assert_eq!(step(2, false), 0);
        assert_eq!(step(0, false), 0);
    }

    #[::core::prelude::v1::test]
    fn the_highlighted_row_is_the_one_enter_opens() {
        let scope = Scope {
            project: "/work".into(),
            route: ox_desk_core::runtime::Runtime::Codex.route(None),
        };
        let row = |id: &str, online, eligible| PaletteRow {
            online,
            eligible,
            ..palette_row(scope.clone(), id)
        };
        // A lead that does not match the filter above its matching worker, and an
        // offline session first.
        let rows = [
            row("offline", false, true),
            row("lead", true, false),
            row("worker", true, true),
        ];
        assert_eq!(current_row(&rows, None), Some(2));
        let up = step_row(rows.iter().map(|r| r.online), 2, false);
        assert_eq!(current_row(&rows, Some(up)), Some(1));
        // The chosen session went offline, or the list got shorter.
        assert_eq!(current_row(&rows, Some(0)), Some(2));
        assert_eq!(current_row(&rows, Some(9)), Some(2));
        assert_eq!(current_row(&rows[..1], None), None);
    }

    fn palette_row(scope: Scope, id: &str) -> PaletteRow {
        PaletteRow {
            title: id.into(),
            context: String::new(),
            online: true,
            needs_you: false,
            eligible: true,
            parent: None,
            role: None,
            depth: 0,
            detached: false,
            target: Destination {
                host: None,
                registration: 1_u64.into(),
                scope: Some(scope),
                thread: Some(id.into()),
            },
        }
    }

    #[::core::prelude::v1::test]
    fn fleet_and_quick_open_resolve_all_worker_harness_pairs_with_colliding_lead_ids() {
        use ox_desk_core::runtime::Runtime;

        for parent in crate::session_forest::worker_runtimes() {
            for child in crate::session_forest::worker_runtimes() {
                let stamp = crate::session_forest::worker_stamp(parent, child);
                let scope = stamp.parent.scope.clone().unwrap();
                let other = if parent == Runtime::Codex {
                    Runtime::Claude
                } else {
                    Runtime::Codex
                };
                let wrong = Scope {
                    project: scope.project.clone(),
                    route: other.route(None),
                };
                let worker = Scope {
                    project: "/review".into(),
                    route: stamp.route.clone(),
                };
                for (has_scope, parent_runtime, include_right, expected) in [
                    (true, Some(parent), true, Some(1)),
                    (true, Some(parent), false, None),
                    (false, Some(parent), true, Some(1)),
                    (false, Some(parent), false, None),
                    (false, None, true, None),
                    (false, None, false, Some(0)),
                ] {
                    let mut origin = stamp.clone();
                    origin.parent.scope = has_scope.then(|| scope.clone());
                    origin.parent.runtime = parent_runtime;
                    let view = SessionView {
                        id: "worker".into(),
                        title: "Review".into(),
                        parent: Some("lead".into()),
                        status: "saved".into(),
                        updated_at: 1,
                        capabilities: vec!["open".into()],
                        detail: serde_json::json!({"origin":origin, "worker":true,
                            "row":{"id":"worker","cwd":worker.project,"modelProvider":"fixture"}}),
                    };
                    let mut published = Inventory::default();
                    published.receive(CatalogEvent::Update(worker.clone(), view.clone()));
                    let mut historical = Inventory::default();
                    historical.apply_discovered(
                        vec![DiscoveredSession::from_view(&worker, view).unwrap()],
                        true,
                    );
                    for inv in [&published, &historical] {
                        let lineage = inv.lineage(&worker, "worker");
                        assert_eq!(lineage.role(), Some("Worker"));
                        let mut rows = vec![palette_row(wrong.clone(), "lead")];
                        if include_right {
                            rows.push(palette_row(scope.clone(), "lead"));
                        }
                        let index = rows.len();
                        rows.push(palette_row(worker.clone(), "worker"));
                        resolve_palette_parents(
                            &mut rows,
                            vec![(index, lineage.parent.unwrap())],
                            &HashMap::new(),
                        );
                        assert_eq!(
                            rows[index].parent.as_ref(),
                            expected.map(|i| &rows[i].target),
                            "{parent:?} → {child:?}: scoped={has_scope}, runtime={parent_runtime:?}, included={include_right}"
                        );
                    }
                }
            }
        }
    }

    #[::core::prelude::v1::test]
    fn cold_codex_worker_uses_its_recorded_claude_alias_before_native_history() {
        use ox_desk_core::runtime::Runtime;
        let mut stamp = crate::session_forest::worker_stamp(Runtime::Claude, Runtime::Codex);
        let lead = stamp.parent.scope.as_mut().unwrap();
        lead.route = Runtime::Claude.route(Some("vendor/review".into()));
        let lead = lead.clone();
        let worker = Scope {
            project: "/review".into(),
            route: Route::CODEX_SUBSCRIPTION,
        };
        let collision = Scope {
            route: Runtime::Claude.route(Some("vendor/other".into())),
            ..lead.clone()
        };
        let view = |scope: &Scope, id: &str| SessionView {
            id: id.into(),
            title: id.into(),
            parent: None,
            status: "saved".into(),
            updated_at: 1,
            capabilities: vec!["open".into()],
            detail: serde_json::json!({"row":{"id":id,"cwd":scope.project,"modelProvider":"fixture"}}),
        };
        let mut worker_view = view(&worker, "w");
        worker_view.parent = Some("lead".into());
        worker_view.detail["origin"] = serde_json::json!(stamp);
        let mut inv = Inventory::default();
        let rows = [
            (&worker, worker_view.clone()),
            (&collision, view(&collision, "lead")),
            (&lead, view(&lead, "lead")),
        ];
        inv.apply_discovered(
            rows.into_iter()
                .map(|(s, v)| DiscoveredSession::from_view(s, v).unwrap())
                .collect(),
            true,
        );
        assert!(inv.projects.is_empty());
        assert_eq!(inv.rows(false).len(), 3);
        let verify = |inv: &Inventory| {
            let lineage = inv.lineage(&worker, "w");
            assert_eq!(lineage.role(), Some("Worker"));
            let parent = lineage.parent.as_ref().unwrap();
            assert_eq!(parent.scope.as_ref(), Some(&lead));
            assert!(!parent.native_fallback);
            lineage
        };
        let cached = verify(&inv);
        let mut palette: Vec<_> = inv
            .rows(false)
            .into_iter()
            .map(|(scope, id, _)| palette_row(scope, &id.unwrap()))
            .collect();
        let at = palette
            .iter()
            .position(|r| r.target.scope.as_ref() == Some(&worker))
            .unwrap();
        resolve_palette_parents(
            &mut palette,
            vec![(at, cached.parent.clone().unwrap())],
            &HashMap::new(),
        );
        assert_eq!(
            palette[at].parent.as_ref().and_then(|p| p.scope.as_ref()),
            Some(&lead)
        );
        // An unstamped live snapshot must not hide the saved origin.
        worker_view.detail.as_object_mut().unwrap().remove("origin");
        inv.receive(CatalogEvent::Update(worker.clone(), worker_view.clone()));
        verify(&inv);
        // After a restart, an older host may return only the child's native parent id.
        let mut older = Inventory::default();
        older
            .previous_lineage
            .insert((worker.clone(), "w".into()), cached);
        older.apply_discovered(
            vec![DiscoveredSession::from_view(&worker, worker_view).unwrap()],
            true,
        );
        verify(&older);
    }

    #[::core::prelude::v1::test]
    fn short_reconnect_keeps_last_known_metadata_without_admitting_cached_sessions() {
        use ox_desk_core::host_protocol::{ProjectCheckout, ProjectDirectory};
        let mut host = Inventory::default();
        let scope = Scope {
            project: "/same".into(),
            route: ox_desk_core::store::Route::CODEX_SUBSCRIPTION,
        };
        let row = (
            scope.clone(),
            Some("cached".to_owned()),
            "Saved title".to_owned(),
        );
        host.previous = vec![row.clone()];
        host.receive(CatalogEvent::Host(
            serde_json::from_value(
                serde_json::json!({"id":"studio","name":"Studio","version":"dev","epoch":"one"}),
            )
            .unwrap(),
        ));
        host.receive(CatalogEvent::Projects(Some(ProjectDirectory {
            checkouts: vec![ProjectCheckout {
                path: scope.project.clone(),
                repository: None,
            }],
            routes: vec![scope.route.clone()],
            projects: vec![],
            projects_error: None,
            projects_revision: None,
            new_thread_route: None,
        })));
        host.receive(CatalogEvent::Disconnected(io::ErrorKind::UnexpectedEof));
        host.receive(CatalogEvent::Reset);
        assert!(!host.can_open(Some(&scope), Some("cached")));
        host.receive(CatalogEvent::Disconnected(io::ErrorKind::UnexpectedEof));
        assert_eq!(host.display_name(), "Studio");
        assert_eq!(
            host.directory.as_ref().unwrap().checkouts[0].path,
            scope.project
        );
        assert_eq!(host.rows(false), [row]);
        host.receive(CatalogEvent::NoHostStatus);
        host.receive(CatalogEvent::Projects(None));
        assert!(host.info.is_none() && host.directory.is_none());
        host.apply_saved(HashMap::new(), true);
        host.receive(CatalogEvent::Disconnected(io::ErrorKind::UnexpectedEof));
        assert!(host.rows(false).is_empty());
    }

    #[::core::prelude::v1::test]
    fn filters_accept_host_name_id_local_alias_and_labels_together() {
        let mut host = Inventory::default();
        host.receive(CatalogEvent::Host(serde_json::from_value(serde_json::json!({
            "name":"Build Station","id":"beef0000", "labels":["Heavy"], "epoch":"running","version":"dev"
        })).unwrap()));
        for query in ["@build", "@beef", "@local", "@this", "@build label:heavy"] {
            assert!(Query::parse(query).accepts(&host, &None), "{query}");
        }
        let filter = Query::parse("launch @build is:waiting label:heavy repair");
        assert!(filter.waiting && filter.accepts(&host, &None));
        assert_eq!(filter.text, "launch repair");
        assert!(!Query::parse("@laptop").accepts(&host, &None));
        assert!(!Query::parse("@build label:gpu").accepts(&host, &None));
        assert!(!Query::parse("@local").accepts(&host, &Some("beef0000".into())));
    }
    #[::core::prelude::v1::test]
    fn saved_catalog_survives_partial_scans_and_routes_remain_distinct() {
        let mut host = Inventory::default();
        let scope = Scope {
            project: "/work/ox".into(),
            route: Route::codex_api("a/model".into()),
        };
        let other = Scope {
            route: Route::codex_api("b/model".into()),
            ..scope.clone()
        };
        let saved = |title: &str| {
            HashMap::from([(
                "same".into(),
                CatalogRow {
                    title: title.into(),
                    ..CatalogRow::default()
                },
            )])
        };
        host.apply_saved(HashMap::from([(scope.clone(), saved("first"))]), true);
        host.apply_saved(HashMap::from([(other.clone(), saved("second"))]), false);
        host.receive(CatalogEvent::Reset);
        assert_eq!(host.rows(false).len(), 2);
        host.receive(CatalogEvent::Archived(
            other.clone(),
            HashSet::from(["same".into()]),
        ));
        assert_eq!(
            host.rows(false),
            vec![(scope.clone(), Some("same".into()), "first".into())]
        );
        assert!(!host.can_open(Some(&other), Some("same")));
        assert!(host.can_open(Some(&scope), Some("same")));
        host.receive(CatalogEvent::Disconnected(io::ErrorKind::ConnectionReset));
        assert!(!host.can_open(Some(&scope), Some("same")));
        host.apply_saved(HashMap::new(), true);
        assert!(host.rows(false).is_empty());
    }
    #[::core::prelude::v1::test]
    fn identical_session_ids_and_paths_stay_on_their_host_across_reconnect() {
        let scope = Scope {
            project: "/work/ox".into(),
            route: Route::CODEX_SUBSCRIPTION,
        };
        let mut hosts = [
            Inventory::default(),
            Inventory::default(),
            Inventory::default(),
        ];
        for (index, host) in hosts.iter_mut().enumerate() {
            host.receive(CatalogEvent::Reset);
            host.receive(CatalogEvent::Replace(
                scope.clone(),
                vec![SessionView {
                    id: "same".into(),
                    title: format!("Thread on {index}"),
                    status: "waiting".into(),
                    parent: None,
                    updated_at: 0,
                    capabilities: vec![],
                    detail: Default::default(),
                }],
            ));
            host.receive(CatalogEvent::Waiting(
                scope.clone(),
                HashSet::from(["same".into()]),
            ));
        }
        hosts[1].receive(CatalogEvent::Disconnected(io::ErrorKind::ConnectionReset));
        hosts[0].receive(CatalogEvent::Waiting(scope.clone(), Default::default()));
        assert!(hosts[0].rows(true).is_empty());
        assert!(!hosts[1].online());
        assert!(hosts[1].last_seen.is_some());
        assert_eq!(hosts[1].rows(true)[0].2, "Thread on 1");
        assert!(hosts[2].online());
        assert_eq!(hosts[2].rows(true)[0].2, "Thread on 2");
        hosts[1].receive(CatalogEvent::Reset);
        assert_eq!(hosts[1].waiting(), 0);
        assert_eq!(hosts[2].waiting(), 1);
        hosts[0].receive(CatalogEvent::DraftWaiting(scope.clone(), true));
        assert_eq!(
            hosts[0].rows(true),
            vec![(scope.clone(), None, "New session approval".into())]
        );
        hosts[0].receive(CatalogEvent::DraftWaiting(scope, false));
        assert!(hosts[0].rows(true).is_empty());
    }

    #[::core::prelude::v1::test]
    fn running_rows_follow_the_hosts_signed_session_status() {
        let scope = Scope {
            project: "/work/ox".into(),
            route: Route::CODEX_SUBSCRIPTION,
        };
        let view = |id: &str, title: &str, status: &str| SessionView {
            id: id.into(),
            title: title.into(),
            status: status.into(),
            parent: None,
            updated_at: 0,
            capabilities: vec![],
            detail: Default::default(),
        };
        let mut host = Inventory::default();
        host.receive(CatalogEvent::Replace(
            scope.clone(),
            vec![
                view("running", "Running turn", "running"),
                view("waiting", "Waiting turn", "needs_input"),
                view("idle", "Idle turn", "idle"),
            ],
        ));
        assert_eq!(
            host.running_rows()
                .into_iter()
                .map(|(_, id, title)| (id, title))
                .collect::<Vec<_>>(),
            vec![(Some("running".into()), "Running turn".into())]
        );
        // The palette's `is:running` token is a scoped search of running rows.
        let query = Query::parse("is:running");
        assert!(query.running && query.scoped());
        assert_eq!(query.text, "");
    }
}
