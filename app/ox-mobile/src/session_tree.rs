//! Lead-first session hierarchy for OX Mobile.
//!
//! Workers (host-owned OX workers and their forks) and native runtime subagents
//! are grouped physically under their lead conversation while remaining directly
//! openable. This module is pure Rust so it compiles and is unit-tested on the
//! Linux host as well as on iOS and Android.

use crate::catalog_rows::Sort;
use ox_desk_core::{
    host_protocol::{Scope, SessionView},
    origin::{Origin, Relation},
    runtime::Runtime,
    store::{Store, ThreadRow},
};
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
};

/// Visual and navigational role of a session.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Role {
    /// Human-facing lead / orchestrator conversation (including handoffs).
    #[default]
    Lead,
    /// Host-owned OX worker (or fork of a worker).
    Worker { job_id: Option<u64> },
    /// Native runtime subagent (`parent_thread_id` without an OX worker stamp).
    Subagent,
}

impl Role {
    pub(crate) const fn is_subordinate(self) -> bool {
        !matches!(self, Self::Lead)
    }

    pub(crate) fn eyebrow(self) -> Option<String> {
        match self {
            Self::Lead => None,
            Self::Worker { job_id: Some(job) } => Some(format!("WORKER #{job}")),
            Self::Worker { job_id: None } => Some("WORKER".into()),
            Self::Subagent => Some("SUBAGENT".into()),
        }
    }
}

/// How a worker/subagent refers to its lead before local index resolution.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ParentLookup {
    /// Recorded host scope + session id on the same paired host.
    HostScope { scope: Scope, id: String },
    /// A native parent shares the child's runtime, and can live in a different checkout.
    NativeSession { runtime: Runtime, id: String },
    /// Project folder + session id recorded in an OX launch origin.
    ProjectSession {
        project: PathBuf,
        runtime: Option<Runtime>,
        id: String,
    },
    /// Lead lives on another linked host; never resolves in the local catalog.
    LinkedHost { host: String },
}

impl ParentLookup {
    pub(crate) fn id(&self) -> Option<&str> {
        match self {
            Self::NativeSession { id, .. }
            | Self::HostScope { id, .. }
            | Self::ProjectSession { id, .. } => Some(id),
            Self::LinkedHost { .. } => None,
        }
    }

    fn permits(&self, candidate: &Scope) -> bool {
        match self {
            Self::NativeSession { runtime, .. } => candidate.route.runtime == *runtime,
            Self::ProjectSession {
                project, runtime, ..
            } => {
                candidate.project == *project
                    && runtime.is_none_or(|runtime| candidate.route.runtime == runtime)
            }
            Self::HostScope { scope, .. } => candidate == scope,
            Self::LinkedHost { .. } => false,
        }
    }

    /// All candidates carry the requested ID on the currently paired host.
    /// Native IDs prefer the child's scope. Project-only launch origins must
    /// identify one eligible scope, even across live/history copies.
    pub(crate) fn resolve<'a, T>(
        &self,
        child: &Scope,
        candidates: impl IntoIterator<Item = (&'a Scope, T)>,
    ) -> Option<T> {
        let mut first = None;
        let mut ambiguous = false;
        for (scope, item) in candidates {
            if !self.permits(scope) {
                continue;
            }
            if matches!(self, Self::HostScope { .. })
                || (scope == child && matches!(self, Self::NativeSession { .. }))
            {
                return Some(item);
            }
            match &first {
                None => first = Some((scope, item)),
                Some((previous, _)) if *previous != scope => ambiguous = true,
                _ => (),
            }
        }
        if ambiguous {
            None
        } else {
            first.map(|(_, item)| item)
        }
    }
}

/// Where "Back to lead" navigates from an open worker/subagent conversation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ParentDestination {
    /// Parent is in the currently subscribed scope.
    SameScope { id: String, title: Option<String> },
    /// Parent is in another scope on the same paired host.
    HostScope {
        scope: Scope,
        id: String,
        title: Option<String>,
    },
    /// Parent lives on another linked host.
    LinkedHost { host: String },
}

impl ParentDestination {
    pub(crate) fn button_label(&self) -> Option<String> {
        match self {
            Self::SameScope { title, .. } | Self::HostScope { title, .. } => Some(match title {
                Some(name) if !name.trim().is_empty() => format!("← Back to lead · {name}"),
                _ => "← Back to lead".into(),
            }),
            Self::LinkedHost { .. } => None,
        }
    }

    pub(crate) fn linked_caption(&self) -> Option<String> {
        match self {
            Self::LinkedHost { host } if !host.trim().is_empty() => Some(format!("Lead on {host}")),
            Self::LinkedHost { .. } => Some("Lead on another host".into()),
            _ => None,
        }
    }
}

/// Extract the immutable launch origin from a signed `SessionView`, if present.
pub(crate) fn session_origin(session: &SessionView) -> Option<Origin> {
    serde_json::from_value(session.detail.get("origin")?.clone()).ok()
}

/// Classify a session as a lead, OX worker, or native subagent.
/// Handoffs belong to the human operator and stay leads.
pub(crate) fn classify(
    origin: Option<&Origin>,
    worker_flag: bool,
    parent_id: Option<&str>,
) -> Role {
    if let Some(origin) = origin {
        if origin.relation == Relation::Handoff || origin.handoff.is_some() {
            return Role::Lead;
        }
        return Role::Worker {
            job_id: Some(origin.job_id),
        };
    }
    if worker_flag {
        return Role::Worker { job_id: None };
    }
    if parent_id.is_some() {
        return Role::Subagent;
    }
    Role::Lead
}

/// The promoted host field and its older signed row representation describe the same parent.
pub(crate) fn session_parent_id(session: &SessionView) -> Option<&str> {
    session
        .parent
        .as_deref()
        .filter(|id| !id.is_empty())
        .or_else(|| {
            session.detail["row"]["parentThreadId"]
                .as_str()
                .filter(|id| !id.is_empty())
        })
}

fn session_worker_flag(session: &SessionView) -> bool {
    session.detail["worker"].as_bool() == Some(true)
        || session.detail["row"]["worker"].as_bool() == Some(true)
}

pub(crate) fn classify_session(session: &SessionView) -> (Role, Option<Origin>) {
    let origin = session_origin(session);
    let role = classify(
        origin.as_ref(),
        session_worker_flag(session),
        session_parent_id(session),
    );
    (role, origin)
}

pub(crate) fn classify_thread(row: &ThreadRow, origin: Option<&Origin>) -> Role {
    classify(origin, row.worker, row.parent_thread_id.as_deref())
}

pub(crate) fn parent_lookup(
    own_scope: &Scope,
    origin: Option<&Origin>,
    parent_id: Option<&str>,
) -> Option<ParentLookup> {
    if let Some(origin) = origin {
        if origin.relation == Relation::Handoff || origin.handoff.is_some() {
            return None;
        }
        if let Some(linked) = &origin.linked {
            return Some(ParentLookup::LinkedHost {
                host: linked.host.clone(),
            });
        }
        let session = origin.parent.session.clone()?;
        return Some(match &origin.parent.scope {
            Some(scope) => ParentLookup::HostScope {
                scope: scope.clone(),
                id: session,
            },
            None => ParentLookup::ProjectSession {
                project: origin.parent.project.clone(),
                runtime: origin.parent.runtime,
                id: session,
            },
        });
    }
    let parent_id = parent_id?;
    Some(ParentLookup::NativeSession {
        runtime: own_scope.route.runtime,
        id: parent_id.to_owned(),
    })
}

/// Resolve where "Back to lead" should jump for an open conversation.
pub(crate) fn parent_destination_for(
    current_scope: &Scope,
    lookup: &ParentLookup,
    same_scope_title: impl Fn(&str) -> Option<String>,
    host_parent: impl Fn(&ParentLookup, Option<&str>) -> Option<(Scope, Option<String>)>,
) -> Option<ParentDestination> {
    if let ParentLookup::LinkedHost { host } = lookup {
        return Some(ParentDestination::LinkedHost { host: host.clone() });
    }
    let id = lookup.id()?.to_owned();
    let local = lookup
        .permits(current_scope)
        .then(|| same_scope_title(&id))
        .flatten();
    if !matches!(lookup, ParentLookup::ProjectSession { .. }) && local.is_some() {
        return Some(ParentDestination::SameScope { id, title: local });
    }
    let (scope, title) = host_parent(lookup, local.as_deref()).or_else(|| match lookup {
        // Exact signed coordinates can still open an older, unlisted lead.
        ParentLookup::HostScope { scope, .. } => Some((scope.clone(), None)),
        _ => None,
    })?;
    Some(if scope == *current_scope {
        ParentDestination::SameScope { id, title }
    } else {
        ParentDestination::HostScope { scope, id, title }
    })
}

/// Decide how to open a thread after the scoped subscription is ready.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ThreadOpen {
    Listed,
    Archived,
    Discover,
}

pub(crate) fn thread_open(store: &Store, id: &str) -> ThreadOpen {
    if store.archived_threads().contains(id) {
        ThreadOpen::Archived
    } else if store.catalog_row(id).is_some() {
        ThreadOpen::Listed
    } else {
        ThreadOpen::Discover
    }
}

/// Resolve the exact thread using the paired host's session history.
pub(crate) fn discovered_thread(
    scope: &Scope,
    id: &str,
    history: Vec<(Scope, SessionView)>,
) -> Option<ThreadRow> {
    history.into_iter().find_map(|(found, view)| {
        if found != *scope || view.id != id || !view.capabilities.iter().any(|cap| cap == "open") {
            return None;
        }
        ox_desk_core::store::replica::row(&view)
            .filter(|row| row.id == id && row.cwd == scope.project)
    })
}

/// A handoff remains human-facing. Otherwise prefer the strongest signed
/// lineage and let the live record break ties, as on Home and project views.
pub(crate) fn child_record<'a>(
    scope: &Scope,
    live: Option<&'a SessionView>,
    saved: &'a SessionView,
) -> &'a SessionView {
    let Some(live) = live else {
        return saved;
    };
    if std::ptr::eq(live, saved) {
        return live;
    }
    let rank = |session: &SessionView| {
        let (role, origin) = classify_session(session);
        let parent = parent_lookup(scope, origin.as_ref(), session_parent_id(session));
        crate::defined_projects::lineage_priority(
            role,
            parent.as_ref(),
            role == Role::Lead && origin.is_some(),
        )
    };
    if rank(saved) > rank(live) {
        saved
    } else {
        live
    }
}

/// Discovery can deliver live and disk copies of the same scoped session.
pub(crate) fn saved_sessions(
    history: &[(Scope, SessionView)],
) -> HashMap<(&Scope, &str), &SessionView> {
    let mut rows: HashMap<_, &SessionView> = HashMap::with_capacity(history.len());
    for (scope, row) in history {
        rows.entry((scope, row.id.as_str()))
            .and_modify(|previous| *previous = child_record(scope, Some(previous), row))
            .or_insert(row);
    }
    rows
}

/// Whether `session` (in `child_scope`) is a host-local worker or subagent of
/// `(parent_scope, parent_id)`.
pub(crate) fn is_host_child_of(
    child_scope: &Scope,
    session: &SessionView,
    parent_scope: &Scope,
    parent_id: &str,
    parent_candidates: &HashSet<&Scope>,
) -> bool {
    if parent_id.is_empty() || (child_scope == parent_scope && session.id == parent_id) {
        return false;
    }
    let origin = session_origin(session);
    let native_parent = session_parent_id(session);
    // Only build a lookup for workers that could actually belong to this lead.
    if origin
        .as_ref()
        .and_then(|origin| origin.parent.session.as_deref())
        .or(native_parent)
        != Some(parent_id)
    {
        return false;
    }
    parent_lookup(child_scope, origin.as_ref(), native_parent).and_then(|lookup| {
        lookup.resolve(
            child_scope,
            parent_candidates.iter().map(|&scope| (scope, scope)),
        )
    }) == Some(parent_scope)
}

/// Descendant rollup attached to a parent row.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct TreeRollup {
    pub(crate) children: usize,
    pub(crate) descendants: usize,
    pub(crate) running: usize,
    pub(crate) waiting: usize,
    pub(crate) latest_activity: i64,
}

/// Android's bundled fonts lack the small triangular disclosure glyphs.
pub(crate) fn chevron(expanded: bool) -> &'static str {
    match (cfg!(target_os = "android"), expanded) {
        (true, true) => "v",
        (true, false) => ">",
        (false, true) => "▾",
        (false, false) => "▸",
    }
}

impl TreeRollup {
    /// Short uppercase monospaced label for the inline branch toggle bar.
    pub(crate) fn branch_label(self, expanded: bool) -> String {
        let chevron = chevron(expanded);
        let count = self.descendants.max(self.children);
        let noun = if count == 1 { "WORKER" } else { "WORKERS" };
        if self.waiting > 0 {
            format!("{chevron} {count} {noun} · {} NEEDS YOU", self.waiting)
        } else if self.running > 0 {
            format!("{chevron} {count} {noun} · {} LIVE", self.running)
        } else {
            format!("{chevron} {count} {noun}")
        }
    }
}

/// Explicit per-lead fold overrides. Branches default collapsed unless a
/// descendant needs approval or a filter/search is active.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct FoldState {
    overrides: HashMap<(Scope, String), bool>,
}

impl FoldState {
    pub(crate) fn clear(&mut self) {
        self.overrides.clear();
    }

    pub(crate) fn toggle(&mut self, key: (Scope, String), currently_expanded: bool) {
        self.overrides.insert(key, !currently_expanded);
    }

    pub(crate) fn is_expanded(
        &self,
        key: &(Scope, String),
        rollup: &TreeRollup,
        filtering: bool,
    ) -> bool {
        if filtering {
            return true;
        }
        if let Some(&explicit) = self.overrides.get(key) {
            return explicit;
        }
        rollup.waiting > 0
    }
}

/// One node fed into [`build_tree`].
pub(crate) struct TreeInput<T> {
    pub(crate) key: (Scope, String),
    pub(crate) item: T,
    pub(crate) title: String,
    pub(crate) role: Role,
    pub(crate) parent: Option<ParentLookup>,
    pub(crate) updated_at: i64,
    pub(crate) running: bool,
    pub(crate) waiting: bool,
    pub(crate) matched: bool,
}

/// One flattened row emitted by [`build_tree`], ready for virtualized rendering.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct TreeRow<T> {
    pub(crate) key: (Scope, String),
    pub(crate) item: T,
    pub(crate) role: Role,
    pub(crate) depth: usize,
    pub(crate) is_last_sibling: bool,
    pub(crate) rollup: TreeRollup,
    pub(crate) expanded: bool,
    /// True when this row matched the active filter/search directly (false for an idle parent anchor).
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) matched: bool,
    /// Readable parent reference for an orphaned or linked-host worker shown at depth 0.
    pub(crate) parent_label: Option<String>,
}

/// Summary counts of visible leads, subordinate sessions, and direct filter matches.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct TreeCounts {
    pub(crate) leads: usize,
    pub(crate) workers: usize,
    /// First visible row in the section for workers with an unavailable lead.
    pub(crate) first_unattached: Option<usize>,
    /// Includes descendants folded under an unattached worker.
    pub(crate) unattached: usize,
    pub(crate) unattached_waiting: usize,
    /// Rows that matched the current filter/search directly (excludes non-matching parent anchors).
    pub(crate) matched: usize,
}

pub(crate) fn other_workers_label(total: usize, waiting: usize) -> String {
    if waiting == 0 {
        format!("Other workers · {total}")
    } else {
        format!("Other workers · {total} · Needs you: {waiting}")
    }
}

/// Cache signature for a single-scope session tree so approval arrivals (`Changed::ASK`)
/// and live-turn transitions invalidate the tree even when `catalog_revision` is unchanged.
pub(crate) type StoreTreeSignature = (u64, Vec<String>, Vec<String>);

pub(crate) fn store_tree_signature(
    catalog_revision: u64,
    waiting_threads: impl IntoIterator<Item = String>,
    live_threads: impl IntoIterator<Item = String>,
) -> StoreTreeSignature {
    let mut waiting: Vec<String> = waiting_threads.into_iter().collect();
    waiting.sort();
    waiting.dedup();
    let mut live: Vec<String> = live_threads.into_iter().collect();
    live.sort();
    live.dedup();
    (catalog_revision, waiting, live)
}

fn folder_leaf(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| path.display().to_string())
}

fn orphan_parent_label(lookup: Option<&ParentLookup>) -> Option<String> {
    match lookup? {
        ParentLookup::LinkedHost { host } if !host.trim().is_empty() => {
            Some(format!("Lead on {host}"))
        }
        ParentLookup::LinkedHost { .. } => Some("Lead on another host".into()),
        ParentLookup::NativeSession { .. } => Some("Lead unavailable".into()),
        ParentLookup::HostScope { scope, .. } => {
            Some(format!("Lead in {}", folder_leaf(&scope.project)))
        }
        ParentLookup::ProjectSession { project, .. } => {
            Some(format!("Lead in {}", folder_leaf(project)))
        }
    }
}

/// Index each session ID without allocating a separate list for the common
/// case of a single scope. Collisions use offsets into the same backing array.
struct SessionIndex<'a> {
    by_id: HashMap<&'a str, usize>,
    scopes: Vec<(&'a Scope, Option<usize>)>,
}

impl<'a> SessionIndex<'a> {
    fn new(keys: impl Iterator<Item = (&'a Scope, &'a str)>) -> Self {
        let mut by_id = HashMap::with_capacity(keys.size_hint().0);
        let scopes = keys
            .enumerate()
            .map(|(i, (scope, id))| (scope, by_id.insert(id, i)))
            .collect();
        Self { by_id, scopes }
    }

    fn resolve(&self, scope: &Scope, lookup: &ParentLookup) -> Option<usize> {
        let head = self.by_id.get(lookup.id()?).copied();
        let nodes = std::iter::successors(head, |&i| self.scopes[i].1);
        lookup.resolve(scope, nodes.map(|i| (self.scopes[i].0, i)))
    }
}

/// Add just the available saved ancestors of a live/scoped session list.
/// Search still sees only direct live matches. The existing tree keeps their
/// saved ancestors as context, even when the lead itself is outside the page.
pub(crate) fn attach_saved_ancestors<T>(
    inputs: &mut Vec<TreeInput<T>>,
    history: &[(Scope, SessionView)],
    available: impl Fn(&Scope, &SessionView) -> bool,
    make_anchor: impl FnMut(&Scope, &SessionView) -> Option<TreeInput<T>>,
) {
    add_anchors(inputs, saved_sessions(history), available, make_anchor);
}

pub(crate) fn add_anchors<T>(
    inputs: &mut Vec<TreeInput<T>>,
    saved: HashMap<(&Scope, &str), &SessionView>,
    available: impl Fn(&Scope, &SessionView) -> bool,
    mut make_anchor: impl FnMut(&Scope, &SessionView) -> Option<TreeInput<T>>,
) {
    if saved.is_empty()
        || !inputs
            .iter()
            .any(|node| node.parent.as_ref().and_then(ParentLookup::id).is_some())
    {
        return;
    }
    let listed: HashSet<_> = inputs
        .iter()
        .map(|node| (&node.key.0, node.key.1.as_str()))
        .collect();
    let saved: Vec<_> = saved
        .into_iter()
        .filter(|(key, row)| !listed.contains(key) && available(key.0, row))
        .map(|((scope, _), row)| (scope, row))
        .collect();
    let live_len = inputs.len();
    let keys = inputs.iter().map(|node| (&node.key.0, node.key.1.as_str()));
    let index =
        SessionIndex::new(keys.chain(saved.iter().map(|&(scope, row)| (scope, row.id.as_str()))));
    let mut added = Vec::new();
    let mut visited = HashMap::new();
    let mut unresolved = Vec::new();
    let mut cursor = 0;
    while cursor < live_len + added.len() {
        let node = if cursor < live_len {
            &inputs[cursor]
        } else {
            &added[cursor - live_len]
        };
        let position = cursor;
        cursor += 1;
        let Some(lookup) = &node.parent else {
            continue;
        };
        let Some(id) = lookup.id() else {
            continue;
        };
        match index.resolve(&node.key.0, lookup) {
            Some(i) if i >= live_len => {
                let openable = *visited.entry(i).or_insert_with(|| {
                    let (scope, row) = saved[i - live_len];
                    let Some(mut ancestor) = make_anchor(scope, row) else {
                        return false;
                    };
                    ancestor.matched = false;
                    added.push(ancestor);
                    true
                });
                if !openable {
                    unresolved.push(position);
                }
            }
            None if index.by_id.contains_key(id)
                && matches!(
                    lookup,
                    ParentLookup::NativeSession { .. } | ParentLookup::ProjectSession { .. }
                ) =>
            {
                // Ambiguity in the complete catalog must survive trimming unrelated history.
                unresolved.push(position);
            }
            _ => (),
        }
    }
    inputs.append(&mut added);
    for i in unresolved {
        inputs[i].parent = None;
    }
}

/// Build a lead-first flattened tree from `inputs`.
///
/// - Workers and subagents nest directly under their lead when that lead is
///   present in `inputs`.
/// - When `filtering` is true, any ancestor of a matched node is kept as a
///   parent anchor so the human still sees which lead owns the running or
///   waiting worker.
/// - Root leads sort by `sort` (using rolled-up `latest_activity` for
///   `Sort::Recent`), while children under each lead sort by urgency
///   (`waiting`, then `running`, then newest activity).
pub(crate) fn build_tree<T>(
    inputs: Vec<TreeInput<T>>,
    sort: Sort,
    filtering: bool,
    fold: &FoldState,
) -> (Vec<TreeRow<T>>, TreeCounts) {
    if inputs.is_empty() {
        return (Vec::new(), TreeCounts::default());
    }
    let count = inputs.len();
    let index = SessionIndex::new(inputs.iter().map(|node| (&node.key.0, node.key.1.as_str())));
    let mut parent_of: Vec<_> = inputs
        .iter()
        .enumerate()
        .map(|(idx, node)| {
            index
                .resolve(&node.key.0, node.parent.as_ref()?)
                .filter(|i| *i != idx)
        })
        .collect();

    // Each node is visited once. Re-entering this walk identifies a cycle;
    // entering a previous walk reaches a chain already made acyclic.
    let mut visit = vec![None; count];
    for start in 0..count {
        let mut current = start;
        while visit[current].is_none() {
            visit[current] = Some(start);
            let Some(parent) = parent_of[current] else {
                break;
            };
            if visit[parent] == Some(start) {
                parent_of[current] = None;
                break;
            }
            current = parent;
        }
    }

    // Decide which nodes survive filtering: matched nodes plus their ancestors.
    let mut kept = vec![false; count];
    if filtering {
        for (idx, input) in inputs.iter().enumerate() {
            if input.matched {
                let mut cursor = Some(idx);
                while let Some(node) = cursor {
                    if kept[node] {
                        break;
                    }
                    kept[node] = true;
                    cursor = parent_of[node];
                }
            }
        }
    } else {
        kept.fill(true);
    }

    let mut children: Vec<Vec<usize>> = vec![Vec::new(); count];
    let mut roots: Vec<usize> = Vec::new();
    let mut counts = TreeCounts::default();
    for idx in 0..count {
        if !kept[idx] {
            continue;
        }
        if inputs[idx].matched {
            counts.matched += 1;
        }
        if inputs[idx].role.is_subordinate() {
            counts.workers += 1;
        } else {
            counts.leads += 1;
        }
        if let Some(parent_idx) = parent_of[idx].filter(|&p| kept[p]) {
            children[parent_idx].push(idx);
        } else {
            roots.push(idx);
        }
    }

    // Visit children before their parent without using the phone's call stack.
    let mut order = roots.clone();
    let mut cursor = 0;
    while cursor < order.len() {
        order.extend(&children[order[cursor]]);
        cursor += 1;
    }
    let mut rollups: Vec<_> = inputs
        .iter()
        .map(|node| TreeRollup {
            latest_activity: node.updated_at,
            ..TreeRollup::default()
        })
        .collect();
    for child in order.into_iter().rev() {
        if let Some(parent) = parent_of[child] {
            let below = rollups[child];
            let total = &mut rollups[parent];
            total.children += 1;
            total.descendants += 1 + below.descendants;
            total.running += below.running + usize::from(inputs[child].running);
            total.waiting += below.waiting + usize::from(inputs[child].waiting);
            total.latest_activity = total.latest_activity.max(below.latest_activity);
        }
    }

    // Order roots by the selected sort (using rolled-up latest_activity for Recent).
    roots.sort_by(|&a, &b| {
        inputs[a]
            .role
            .is_subordinate()
            .cmp(&inputs[b].role.is_subordinate())
            .then_with(|| match sort {
                Sort::Recent => rollups[b]
                    .latest_activity
                    .cmp(&rollups[a].latest_activity)
                    .then_with(|| inputs[a].title.cmp(&inputs[b].title))
                    .then_with(|| inputs[a].key.1.cmp(&inputs[b].key.1)),
                Sort::Title => inputs[a]
                    .title
                    .to_lowercase()
                    .cmp(&inputs[b].title.to_lowercase())
                    .then_with(|| inputs[a].title.cmp(&inputs[b].title))
                    .then_with(|| inputs[a].key.1.cmp(&inputs[b].key.1)),
            })
    });

    // Order direct children by urgency (waiting -> running -> newest activity -> title).
    for list in &mut children {
        list.sort_by(|&a, &b| {
            inputs[b]
                .waiting
                .cmp(&inputs[a].waiting)
                .then_with(|| inputs[b].running.cmp(&inputs[a].running))
                .then_with(|| rollups[b].latest_activity.cmp(&rollups[a].latest_activity))
                .then_with(|| inputs[a].title.cmp(&inputs[b].title))
                .then_with(|| inputs[a].key.1.cmp(&inputs[b].key.1))
        });
    }

    // Flatten into virtualized rows, taking ownership of each `TreeInput.item`.
    let mut slots: Vec<Option<TreeInput<T>>> = inputs.into_iter().map(Some).collect();
    let mut rows = Vec::new();
    for root in roots {
        if let Some(node) = slots[root].as_ref()
            && node.role.is_subordinate()
        {
            counts.first_unattached.get_or_insert(rows.len());
            counts.unattached += 1 + rollups[root].descendants;
            counts.unattached_waiting += usize::from(node.waiting) + rollups[root].waiting;
        }
        let mut stack = vec![(root, 0usize, true)];
        while let Some((idx, depth, is_last_sibling)) = stack.pop() {
            let Some(input) = slots[idx].take() else {
                continue;
            };
            let rollup = rollups[idx];
            let expanded = rollup.children > 0 && fold.is_expanded(&input.key, &rollup, filtering);
            let parent_label = (depth == 0 && input.role.is_subordinate())
                .then(|| orphan_parent_label(input.parent.as_ref()))
                .flatten();
            rows.push(TreeRow {
                key: input.key,
                item: input.item,
                role: input.role,
                depth,
                is_last_sibling,
                rollup,
                expanded,
                matched: input.matched,
                parent_label,
            });
            if expanded {
                let kids = &children[idx];
                let total = kids.len();
                for (pos, &child) in kids.iter().enumerate().rev() {
                    stack.push((child, depth + 1, pos + 1 == total));
                }
            }
        }
    }

    (rows, counts)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ox_desk_core::{
        origin::{Ceiling, LinkedParent, ParentRef, WorkerMode},
        runtime::{Route, Runtime},
    };

    fn scope(project: &str, route: Route) -> Scope {
        Scope {
            project: PathBuf::from(project),
            route,
        }
    }

    fn parent_destination(
        current: &Scope,
        origin: Option<&Origin>,
        id: Option<&str>,
        local: impl Fn(&str) -> Option<String>,
        host: impl Fn(&ParentLookup) -> Option<(Scope, Option<String>)>,
    ) -> Option<ParentDestination> {
        parent_destination_for(
            current,
            &parent_lookup(current, origin, id)?,
            local,
            |lookup, _| host(lookup),
        )
    }

    fn worker_origin(
        parent_scope: Option<Scope>,
        parent_project: &str,
        parent_id: &str,
        job_id: u64,
        relation: Relation,
        linked: Option<&str>,
    ) -> Origin {
        Origin {
            linked: linked.map(|host| {
                Box::new(LinkedParent {
                    host: host.into(),
                    device: "dev-1".into(),
                    request_id: "req-1".into(),
                    parent: ParentRef {
                        project: PathBuf::from(parent_project),
                        scope: parent_scope.clone(),
                        session: Some(parent_id.into()),
                        runtime: Some(Runtime::Claude),
                    },
                    verified_level: Ceiling::Write,
                    link_ceiling: Ceiling::Write,
                })
            }),
            relation,
            parent: ParentRef {
                project: PathBuf::from(parent_project),
                scope: parent_scope,
                session: Some(parent_id.into()),
                runtime: Some(Runtime::Claude),
            },
            launch: "launch-1".into(),
            by_operator: false,
            runtime: Runtime::Codex,
            route: Route::CODEX_SUBSCRIPTION,
            mode: WorkerMode::Session,
            job_id,
            requested: Ceiling::Write,
            ceiling: Ceiling::Write,
            source: None,
            started: None,
            decided: None,
            yolo: None,
            handoff: None,
            requested_model: None,
            pinned_model: None,
        }
    }

    fn lead_input(sc: &Scope, id: &str, title: &str, updated_at: i64) -> TreeInput<&'static str> {
        TreeInput {
            key: (sc.clone(), id.into()),
            item: "lead",
            title: title.into(),
            role: Role::Lead,
            parent: None,
            updated_at,
            running: false,
            waiting: false,
            matched: true,
        }
    }

    #[test]
    fn classifies_leads_handoffs_workers_and_subagents() {
        let sc = scope("/work/ox", Runtime::Claude.route(None));
        let worker = worker_origin(
            Some(sc.clone()),
            "/work/ox",
            "lead-1",
            3,
            Relation::Worker,
            None,
        );
        let handoff = worker_origin(
            Some(sc.clone()),
            "/work/ox",
            "lead-1",
            4,
            Relation::Handoff,
            None,
        );
        assert_eq!(classify(None, false, None), Role::Lead);
        assert_eq!(classify(Some(&handoff), false, None), Role::Lead);
        assert_eq!(
            classify(Some(&worker), true, None),
            Role::Worker { job_id: Some(3) }
        );
        assert_eq!(classify(None, true, None), Role::Worker { job_id: None });
        assert_eq!(classify(None, false, Some("lead-1")), Role::Subagent);
        assert_eq!(
            Role::Worker { job_id: Some(3) }.eyebrow().as_deref(),
            Some("WORKER #3")
        );
        assert_eq!(Role::Subagent.eyebrow().as_deref(), Some("SUBAGENT"));
        assert_eq!(Role::Lead.eyebrow(), None);
    }

    #[test]
    fn nests_cross_route_and_cross_checkout_workers_under_their_lead_and_folds_by_default() {
        let lead_scope = scope("/work/ox", Runtime::Claude.route(None));
        let worker_scope = scope("/work/ox-wt", Route::CODEX_SUBSCRIPTION);
        let origin = worker_origin(
            Some(lead_scope.clone()),
            "/work/ox",
            "lead",
            1,
            Relation::Worker,
            None,
        );
        let inputs = vec![
            lead_input(&lead_scope, "lead", "Orchestrator", 10),
            lead_input(&lead_scope, "other", "Other lead", 50),
            TreeInput {
                key: (worker_scope.clone(), "w1".into()),
                item: "worker",
                title: "Build mobile tree".into(),
                role: classify(Some(&origin), true, None),
                parent: parent_lookup(&worker_scope, Some(&origin), None),
                updated_at: 100,
                running: true,
                waiting: false,
                matched: true,
            },
        ];

        // Default fold: quietly running worker stays folded under lead, and its
        // newer timestamp bubbles its lead above "Other lead" (50 < 100).
        let mut fold = FoldState::default();
        let (rows, counts) = build_tree(inputs, Sort::Recent, false, &fold);
        assert_eq!(
            counts,
            TreeCounts {
                leads: 2,
                workers: 1,
                matched: 3,
                ..Default::default()
            }
        );
        let ids: Vec<&str> = rows.iter().map(|r| r.key.1.as_str()).collect();
        assert_eq!(ids, ["lead", "other"]);
        assert_eq!(rows[0].rollup.descendants, 1);
        assert_eq!(rows[0].rollup.running, 1);
        assert!(!rows[0].expanded);
        assert_eq!(rows[0].rollup.branch_label(false), "▸ 1 WORKER · 1 LIVE");

        // Expanding the lead reveals the worker nested directly beneath it.
        fold.toggle((lead_scope.clone(), "lead".into()), false);
        let inputs = vec![
            lead_input(&lead_scope, "lead", "Orchestrator", 10),
            lead_input(&lead_scope, "other", "Other lead", 50),
            TreeInput {
                key: (worker_scope.clone(), "w1".into()),
                item: "worker",
                title: "Build mobile tree".into(),
                role: classify(Some(&origin), true, None),
                parent: parent_lookup(&worker_scope, Some(&origin), None),
                updated_at: 100,
                running: true,
                waiting: false,
                matched: true,
            },
        ];
        let (rows, _) = build_tree(inputs, Sort::Recent, false, &fold);
        let ids: Vec<(&str, usize, bool)> = rows
            .iter()
            .map(|r| (r.key.1.as_str(), r.depth, r.is_last_sibling))
            .collect();
        assert_eq!(
            ids,
            [("lead", 0, true), ("w1", 1, true), ("other", 0, true)]
        );
        assert!(rows[0].expanded);
        assert_eq!(rows[1].role, Role::Worker { job_id: Some(1) });
    }

    #[test]
    fn waiting_worker_auto_expands_under_lead_and_filter_keeps_idle_lead_anchor() {
        let sc = scope("/work/ox", Route::CODEX_SUBSCRIPTION);
        let inputs = vec![
            TreeInput {
                key: (sc.clone(), "lead".into()),
                item: "lead",
                title: "Main lead".into(),
                role: Role::Lead,
                parent: None,
                updated_at: 10,
                running: false,
                waiting: false,
                matched: false, // Lead itself does not match NeedsApproval filter
            },
            TreeInput {
                key: (sc.clone(), "sub-1".into()),
                item: "subagent",
                title: "Inspect CI".into(),
                role: Role::Subagent,
                parent: parent_lookup(&sc, None, Some("lead")),
                updated_at: 20,
                running: false,
                waiting: true,
                matched: true,
            },
        ];

        // Even while filtering, the idle lead stays as a parent anchor above its waiting subagent.
        let fold = FoldState::default();
        let (rows, _) = build_tree(inputs, Sort::Recent, true, &fold);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].key.1, "lead");
        assert_eq!(rows[0].depth, 0);
        assert!(rows[0].expanded);
        assert_eq!(rows[1].key.1, "sub-1");
        assert_eq!(rows[1].depth, 1);
        assert_eq!(rows[1].role, Role::Subagent);
    }

    #[test]
    fn linked_host_worker_never_resolves_locally_and_keeps_parent_label() {
        let sc = scope("/work/ox", Runtime::Claude.route(None));
        let origin = worker_origin(
            Some(sc.clone()),
            "/work/ox",
            "lead",
            7,
            Relation::Worker,
            Some("mac-studio"),
        );
        let inputs = vec![
            lead_input(&sc, "lead", "Local session with colliding id", 10),
            TreeInput {
                key: (sc.clone(), "remote-w".into()),
                item: "worker",
                title: "Remote job".into(),
                role: classify(Some(&origin), true, None),
                parent: parent_lookup(&sc, Some(&origin), None),
                updated_at: 20,
                running: true,
                waiting: false,
                matched: true,
            },
        ];
        let (rows, counts) = build_tree(inputs, Sort::Recent, false, &FoldState::default());
        assert_eq!(
            counts,
            TreeCounts {
                leads: 1,
                workers: 1,
                matched: 2,
                first_unattached: Some(1),
                unattached: 1,
                unattached_waiting: 0,
            }
        );
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].key.1, "lead");
        assert_eq!(rows[1].key.1, "remote-w");
        assert_eq!(rows[1].depth, 0);
        assert_eq!(rows[1].parent_label.as_deref(), Some("Lead on mac-studio"));
    }

    #[test]
    fn partial_catalog_rows_keep_signed_lineage_and_handoffs_from_history() {
        let lead_scope = scope("/ox", Route::CODEX_SUBSCRIPTION);
        let view = |detail| SessionView {
            id: "guardian".into(),
            title: "Guardian review".into(),
            parent: None,
            status: "saved".into(),
            updated_at: 1,
            capabilities: vec!["open".into()],
            detail,
        };
        let live = view(serde_json::json!({}));
        let saved = view(serde_json::json!({"row": {"parentThreadId":"lead"}}));
        let flagged = view(serde_json::json!({"row": {"worker":true}}));
        let candidates = HashSet::from([&lead_scope]);
        // The human can use the same title. The signed parent identifies the subagent.
        assert_eq!(classify_session(&live).0, Role::Lead);
        for current in [None, Some(&live), Some(&flagged)] {
            let source = child_record(&lead_scope, current, &saved);
            assert_eq!(classify_session(source).0, Role::Subagent);
            assert!(is_host_child_of(
                &lead_scope,
                source,
                &lead_scope,
                "lead",
                &candidates
            ));
        }
        assert_eq!(
            classify_session(child_record(&lead_scope, Some(&flagged), &live)).0,
            Role::Worker { job_id: None }
        );
        let stamp = worker_origin(
            Some(lead_scope.clone()),
            "/ox",
            "lead",
            3,
            Relation::Handoff,
            None,
        );
        let handoff = view(serde_json::json!({"origin":stamp,"row":{"worker":true}}));
        for (current, older) in [(&handoff, &saved), (&saved, &handoff)] {
            let source = child_record(&lead_scope, Some(current), older);
            assert_eq!(classify_session(source).0, Role::Lead);
            assert!(!is_host_child_of(
                &lead_scope,
                source,
                &lead_scope,
                "lead",
                &candidates
            ));
        }
        for records in [
            vec![
                (lead_scope.clone(), handoff.clone()),
                (lead_scope.clone(), saved.clone()),
            ],
            vec![
                (lead_scope.clone(), saved.clone()),
                (lead_scope.clone(), handoff.clone()),
            ],
        ] {
            let unique = saved_sessions(&records);
            assert_eq!(unique.len(), 1);
            assert_eq!(
                classify_session(unique[&(&lead_scope, "guardian")]).0,
                Role::Lead
            );
        }
    }

    #[test]
    fn unresolved_workers_follow_conversations_and_search_preserves_their_branch() {
        let sc = scope("/ox", Route::CODEX_SUBSCRIPTION);
        let other = scope("/ox", Runtime::Claude.route(None));
        let remote = scope("/checkout", Route::CODEX_SUBSCRIPTION);
        let missing = scope("/ox", Runtime::Antigravity.route(None));
        let worker = |id, parent| TreeInput {
            role: Role::Subagent,
            parent,
            ..lead_input(&remote, id, id, 100)
        };
        for sort in [Sort::Recent, Sort::Title] {
            for filtering in [false, true] {
                let inputs = vec![
                    lead_input(&sc, "same", "Z lead", 1),
                    lead_input(&other, "same", "Y lead", 2),
                    worker("a-unknown", None),
                    worker(
                        "b-ambiguous",
                        Some(ParentLookup::ProjectSession {
                            project: sc.project.clone(),
                            runtime: None,
                            id: "same".into(),
                        }),
                    ),
                    worker(
                        "c-missing-scope",
                        Some(ParentLookup::HostScope {
                            scope: missing.clone(),
                            id: "same".into(),
                        }),
                    ),
                    worker(
                        "d-grandchild",
                        parent_lookup(&remote, None, Some("c-missing-scope")),
                    ),
                ];
                let (rows, counts) = build_tree(inputs, sort, filtering, &FoldState::default());
                assert_eq!(counts.first_unattached, Some(2));
                assert_eq!(counts.unattached, 4);
                assert!(
                    rows[..2]
                        .iter()
                        .all(|node| node.role == Role::Lead && node.rollup.children == 0)
                );
                let parent = rows
                    .iter()
                    .find(|node| node.key.1 == "c-missing-scope")
                    .unwrap();
                assert_eq!(parent.rollup.descendants, 1);
                assert_eq!(
                    rows.iter()
                        .find(|node| node.key.1 == "d-grandchild")
                        .map(|node| node.depth),
                    filtering.then_some(1)
                );
            }
        }

        let mut stamp = worker_origin(None, "/ox", "same", 3, Relation::Worker, None);
        stamp.parent.runtime = None;
        let child = SessionView {
            id: "child".into(),
            title: "Build".into(),
            parent: None,
            status: "saved".into(),
            updated_at: 1,
            capabilities: vec!["open".into()],
            detail: serde_json::json!({"origin":stamp}),
        };
        let candidates = HashSet::from([&sc, &other]);
        assert!(!is_host_child_of(&remote, &child, &sc, "same", &candidates));
        assert!(!is_host_child_of(&other, &child, &sc, "same", &candidates));
        assert!(!is_host_child_of(&sc, &child, &sc, "same", &candidates));
        assert!(is_host_child_of(
            &remote,
            &child,
            &sc,
            "same",
            &HashSet::from([&sc])
        ));
    }

    #[test]
    fn all_worker_runtime_pairs_resolve_the_same_lead_in_live_and_saved_mobile_views() {
        use ox_desk_core::{
            host_protocol::{Cursor, ScopeState, Server},
            links::LinkEvent,
            store::Profile,
        };
        let runtimes: Vec<_> = Runtime::ALL
            .into_iter()
            .filter(|runtime| runtime.supports_workers())
            .collect();
        let route = |runtime: Runtime| {
            let alias = (runtime == Runtime::OpenCode).then(|| "fixture/model".to_owned());
            runtime.route(alias)
        };
        let wire = |frame: Server| {
            serde_json::from_slice::<Server>(&serde_json::to_vec(&frame).unwrap()).unwrap()
        };
        for &lead_runtime in &runtimes {
            for &worker_runtime in &runtimes {
                let lead = scope("/project", route(lead_runtime));
                let worker = scope("/worktree", route(worker_runtime));
                let wrong_runtime = runtimes
                    .iter()
                    .copied()
                    .find(|runtime| *runtime != lead_runtime)
                    .unwrap();
                let wrong_route = scope("/project", route(wrong_runtime));
                for (format, parent_scope, parent_runtime) in [
                    ("hosted", Some(lead.clone()), Some(lead_runtime)),
                    ("terminal", None, Some(lead_runtime)),
                    ("legacy terminal", None, None),
                ] {
                    let case = format!("{lead_runtime:?} → {worker_runtime:?} ({format})");
                    let mut origin =
                        worker_origin(parent_scope, "/project", "lead", 42, Relation::Worker, None);
                    origin.parent.runtime = parent_runtime;
                    origin.runtime = worker_runtime;
                    origin.route = worker.route.clone();
                    let mut view = SessionView {
                        id: "worker".into(),
                        title: "Build".into(),
                        parent: Some("native-parent".into()),
                        status: "running".into(),
                        updated_at: 1,
                        capabilities: vec!["open".into()],
                        detail: serde_json::json!({
                            "row":{"id":"worker", "cwd":worker.project, "modelProvider":""},
                            "worker": true, "origin":origin,
                        }),
                    };
                    if parent_runtime.is_none() {
                        view.detail["origin"]["parent"]
                            .as_object_mut()
                            .unwrap()
                            .remove("runtime");
                    }
                    let mut store = Store::remote_client(
                        Profile {
                            project: worker.project.clone(),
                            route: worker.route.clone(),
                            provider: String::new(),
                        },
                        |_, _| Ok("id".into()),
                    );
                    store.apply(LinkEvent::Host(Box::new(wire(Server::Snapshot {
                        cursor: Cursor {
                            epoch: "watch".into(),
                            seq: 1,
                        },
                        scopes: vec![ScopeState {
                            scope: worker.clone(),
                            connection: "ready".into(),
                            capabilities: vec![],
                            sessions: vec![view.clone()],
                            asks: vec![],
                            transcripts: Default::default(),
                            detail: serde_json::json!({}),
                            synced: Default::default(),
                        }],
                    }))));
                    assert_eq!(store.origin("worker"), Some(&origin), "{case}");
                    let live_role = classify_thread(
                        store.catalog_row("worker").unwrap(),
                        store.origin("worker"),
                    );
                    let live_lookup =
                        parent_lookup(&worker, store.origin("worker"), session_parent_id(&view))
                            .unwrap();

                    let Server::Discovered { rows, .. } = wire(Server::Discovered {
                        id: "history".into(),
                        scope: worker.clone(),
                        rows: vec![view.clone()],
                    }) else {
                        unreachable!()
                    };
                    let mut sparse = view.clone();
                    sparse.detail.as_object_mut().unwrap().remove("origin");
                    let restored = child_record(&worker, Some(&sparse), &rows[0]);
                    let (saved_role, saved_origin) = classify_session(restored);
                    let saved_lookup =
                        parent_lookup(&worker, saved_origin.as_ref(), session_parent_id(restored))
                            .unwrap();
                    let mut leads = vec![&worker, &lead]; // A different project reuses the lead ID on the worker's route.
                    if parent_runtime.is_some() {
                        leads.push(&wrong_route); // Another runtime reuses the ID inside the lead's project.
                    }
                    let candidates = leads.iter().copied().collect();
                    for (source, record, role, lookup) in [
                        ("live", &view, live_role, live_lookup),
                        ("saved", restored, saved_role, saved_lookup),
                    ] {
                        let case = format!("{case} {source}");
                        assert_eq!(role, Role::Worker { job_id: Some(42) }, "{case}");
                        let mut inputs: Vec<_> = leads
                            .iter()
                            .map(|scope| lead_input(scope, "lead", "Lead", 1))
                            .collect();
                        inputs.push(TreeInput {
                            role,
                            parent: Some(lookup.clone()),
                            waiting: true,
                            ..lead_input(&worker, "worker", "Build", 1)
                        });
                        let (tree, counts) =
                            build_tree(inputs, Sort::Recent, false, &FoldState::default());
                        let idx = tree.iter().position(|node| node.key.1 == "worker").unwrap();
                        assert_eq!(tree[idx].depth, 1, "{case}");
                        assert_eq!(tree[idx - 1].key, (lead.clone(), "lead".into()), "{case}");
                        assert_eq!(counts.first_unattached, None, "{case}");
                        for candidate in &leads {
                            assert_eq!(
                                is_host_child_of(&worker, record, candidate, "lead", &candidates),
                                *candidate == &lead,
                                "{case}"
                            );
                        }
                        let dest = parent_destination_for(
                            &worker,
                            &lookup,
                            |_| Some("ID collision in worker checkout".into()),
                            |lookup, _| {
                                lookup.resolve(
                                    &worker,
                                    leads.iter().map(|&scope| {
                                        (scope, (scope.clone(), Some("Lead".into())))
                                    }),
                                )
                            },
                        );
                        assert_eq!(
                            dest,
                            Some(ParentDestination::HostScope {
                                scope: lead.clone(),
                                id: "lead".into(),
                                title: Some("Lead".into())
                            }),
                            "{case}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn project_only_stamp_never_guesses_between_billing_routes_or_uses_another_runtime() {
        let sub = scope("/project", Runtime::Codex.route(None));
        let api = scope("/project", Runtime::Codex.route(Some("work".into())));
        let other = scope("/project", Runtime::Claude.route(None));
        let lookup = ParentLookup::ProjectSession {
            project: sub.project.clone(),
            runtime: Some(Runtime::Codex),
            id: "lead".into(),
        };
        assert_eq!(lookup.resolve(&other, [(&other, ())]), None);
        assert_eq!(lookup.resolve(&sub, [(&api, ()), (&sub, ())]), None);
        let dest = parent_destination_for(
            &sub,
            &lookup,
            |_| Some("Subscription".into()),
            |lookup, local| {
                assert_eq!(local, Some("Subscription"));
                lookup.resolve(
                    &sub,
                    [
                        (&sub, (sub.clone(), local.map(str::to_owned))),
                        (&api, (api.clone(), Some("API".into()))),
                    ],
                )
            },
        );
        assert_eq!(dest, None);
    }

    #[test]
    fn native_worker_tree_back_link_and_roster_resolve_the_same_checkout() {
        let child_scope = scope("/work/fix", Route::CODEX_SUBSCRIPTION);
        let lead = scope("/work/main", Runtime::Codex.route(Some("openai".into())));
        let collision = scope("/work/other", Route::CODEX_SUBSCRIPTION);
        let foreign = scope("/work/fix", Runtime::Claude.route(None));
        let view = SessionView {
            id: "guardian".into(),
            title: "Review".into(),
            parent: Some("lead".into()),
            status: "saved".into(),
            updated_at: 1,
            capabilities: vec!["open".into()],
            detail: serde_json::json!({}),
        };
        let lookup = parent_lookup(&child_scope, None, session_parent_id(&view)).unwrap();
        for (scopes, expected) in [
            (vec![&foreign], None),
            (vec![&foreign, &lead], Some(&lead)),
            (vec![&lead, &foreign, &collision], None),
            (
                vec![&foreign, &collision, &child_scope, &lead],
                Some(&child_scope),
            ),
        ] {
            let candidates: HashSet<_> = scopes.iter().copied().collect();
            let mut inputs = scopes
                .iter()
                .map(|scope| lead_input(scope, "lead", "Lead", 1))
                .collect::<Vec<_>>();
            inputs.push(TreeInput {
                role: Role::Subagent,
                parent: Some(lookup.clone()),
                waiting: true,
                ..lead_input(&child_scope, "guardian", "Guardian review", 10)
            });
            let (rows, counts) = build_tree(inputs, Sort::Recent, true, &FoldState::default());
            let idx = rows.iter().position(|r| r.key.1 == "guardian").unwrap();
            let nested = (rows[idx].depth == 1).then(|| &rows[idx - 1].key.0);
            assert_eq!(nested, expected);
            assert_eq!(counts.first_unattached, expected.is_none().then_some(idx));
            let dest = parent_destination_for(
                &child_scope,
                &lookup,
                |_| None,
                |lookup, _| {
                    lookup.resolve(
                        &child_scope,
                        scopes
                            .iter()
                            .map(|scope| (*scope, ((*scope).clone(), None))),
                    )
                },
            );
            let destination = dest.as_ref().map(|dest| match dest {
                ParentDestination::SameScope { .. } => &child_scope,
                ParentDestination::HostScope { scope, .. } => scope,
                ParentDestination::LinkedHost { .. } => unreachable!(),
            });
            assert_eq!(destination, expected);
            for scope in scopes {
                assert_eq!(
                    is_host_child_of(&child_scope, &view, scope, "lead", &candidates),
                    Some(scope) == expected
                );
            }
        }
    }

    #[test]
    fn live_filter_includes_only_needed_saved_ancestors_and_preserves_ambiguity() {
        let child = scope("/fix", Route::CODEX_SUBSCRIPTION);
        let lead = scope("/project", Route::CODEX_SUBSCRIPTION);
        let other = scope("/other", Route::CODEX_SUBSCRIPTION);
        let saved = |id: &str, parent: Option<&str>| SessionView {
            id: id.into(),
            title: id.into(),
            parent: parent.map(str::to_owned),
            status: "saved".into(),
            updated_at: 1,
            capabilities: vec!["open".into()],
            detail: serde_json::json!({}),
        };
        let input = |sc: &Scope, row: &SessionView| TreeInput {
            role: classify_session(row).0,
            parent: parent_lookup(sc, None, session_parent_id(row)),
            ..lead_input(sc, &row.id, &row.title, 1)
        };
        let history = vec![
            (lead.clone(), saved("human", None)),
            (lead.clone(), saved("worker", Some("human"))),
            (lead.clone(), saved("unrelated", None)),
            (other.clone(), saved("ambiguous", None)),
        ];
        let mut inputs = vec![
            input(&child, &saved("guardian", Some("worker"))),
            input(&child, &saved("orphan", Some("ambiguous"))),
            input(&lead, &saved("ambiguous", None)),
        ];
        attach_saved_ancestors(
            &mut inputs,
            &history,
            |_, _| true,
            |scope, row| Some(input(scope, row)),
        );
        let (rows, counts) = build_tree(inputs, Sort::Recent, true, &FoldState::default());
        let get = |id: &str| rows.iter().find(|node| node.key.1 == id);
        assert_eq!(counts.matched, 3);
        assert_eq!(counts.unattached, 1);
        assert_eq!(get("guardian").unwrap().depth, 2);
        assert_eq!(get("worker").unwrap().depth, 1);
        assert!(!get("worker").unwrap().matched);
        assert!(!get("human").unwrap().matched);
        assert!(get("unrelated").is_none());
        assert_eq!(get("orphan").unwrap().depth, 0);
        assert_eq!(rows.last().unwrap().key.1, "orphan");
    }

    #[test]
    fn deep_historical_tree_rolls_up_and_filters_on_the_phone_stack() {
        let scope = scope("/work/ox", Route::CODEX_SUBSCRIPTION);
        let depth = 5000;
        let inputs = (0..depth)
            .map(|i| {
                let mut node = lead_input(&scope, &i.to_string(), "Session", i as i64);
                node.matched = i == depth - 1;
                if i > 0 {
                    node.role = Role::Subagent;
                    node.parent = parent_lookup(&scope, None, Some(&(i - 1).to_string()));
                }
                node
            })
            .collect();
        let (rows, counts) = build_tree(inputs, Sort::Recent, true, &FoldState::default());
        assert_eq!(rows.len(), depth);
        assert_eq!(counts.matched, 1);
        assert_eq!(counts.first_unattached, None);
        assert_eq!(rows[0].rollup.descendants, depth - 1);
        assert_eq!(rows.last().unwrap().depth, depth - 1);
    }

    #[test]
    fn cycle_in_parent_links_terminates_cleanly() {
        let sc = scope("/work/ox", Route::CODEX_SUBSCRIPTION);
        let inputs = vec![
            TreeInput {
                key: (sc.clone(), "a".into()),
                item: "a",
                title: "A".into(),
                role: Role::Subagent,
                parent: parent_lookup(&sc, None, Some("b")),
                updated_at: 20,
                running: false,
                waiting: true,
                matched: true,
            },
            TreeInput {
                key: (sc.clone(), "b".into()),
                item: "b",
                title: "B".into(),
                role: Role::Subagent,
                parent: parent_lookup(&sc, None, Some("a")),
                updated_at: 10,
                running: false,
                waiting: false,
                matched: true,
            },
        ];
        let (rows, _) = build_tree(inputs, Sort::Recent, false, &FoldState::default());
        assert!(!rows.is_empty());
        assert_eq!(rows.len(), 2);
    }

    #[test]
    fn a_recent_thread_outside_the_loaded_page_opens_from_its_exact_discovered_scope() {
        use ox_desk_core::{actions::Action, store::Profile};
        let lead = scope("/work/lead", Route::CODEX_SUBSCRIPTION);
        let other = scope("/work/other", Route::CODEX_SUBSCRIPTION);
        let other_route = scope("/work/lead", Runtime::Claude.route(None));
        let saved = |project: &Scope| SessionView {
            id: "lead".into(),
            title: "older lead".into(),
            parent: None,
            status: "saved".into(),
            updated_at: 1,
            capabilities: vec!["open".into()],
            detail: serde_json::json!({"row": {"id":"lead", "cwd":project.project, "modelProvider":"openai"}}),
        };
        let mut unavailable = saved(&lead);
        unavailable.capabilities.clear();
        let wrong = vec![
            (other.clone(), saved(&other)),
            (other_route, saved(&lead)),
            (lead.clone(), saved(&other)),
            (lead.clone(), unavailable),
        ];
        assert!(discovered_thread(&lead, "lead", wrong.clone()).is_none());
        let mut history = wrong;
        history.push((lead.clone(), saved(&lead)));
        let row = discovered_thread(&lead, "lead", history).unwrap();
        let mut store = Store::remote_client(
            Profile {
                project: lead.project,
                route: lead.route,
                provider: "openai".into(),
            },
            |action, _| {
                assert!(match &action {
                    Action::OpenCatalogRow(row) => row.id == "lead",
                    Action::ReadItems(thread, None) => thread == "lead",
                    _ => false,
                });
                Ok("request".into())
            },
        );
        assert_eq!(thread_open(&store, "lead"), ThreadOpen::Discover);
        assert!(store.dispatch(Action::SelectThread("lead".into())).is_err());
        store
            .dispatch(Action::OpenCatalogRow(Box::new(row)))
            .unwrap();
        assert_eq!(store.selected(), Some("lead"));
    }

    #[test]
    fn scoped_snapshot_distinguishes_listed_and_archived_targets() {
        use ox_desk_core::{
            host_protocol::{Cursor, ScopeState, Server},
            links::LinkEvent,
            store::Profile,
        };
        let scope = scope("/work/project", Route::CODEX_SUBSCRIPTION);
        let mut store = Store::remote_client(
            Profile {
                project: scope.project.clone(),
                route: scope.route.clone(),
                provider: String::new(),
            },
            |_, _| Ok("request".into()),
        );
        store.apply(LinkEvent::Host(Box::new(Server::Snapshot {
            cursor: Cursor {
                epoch: "scope".into(),
                seq: 1,
            },
            scopes: vec![ScopeState {
                scope,
                connection: "ready".into(),
                capabilities: vec![],
                sessions: vec![SessionView {
                    id: "recent".into(),
                    title: "Recent thread".into(),
                    parent: None,
                    status: "idle".into(),
                    updated_at: 1,
                    capabilities: vec!["open".into()],
                    detail: serde_json::json!({"row": {"id": "recent", "cwd": "/work/project", "modelProvider": ""}}),
                }],
                asks: vec![],
                transcripts: Default::default(),
                detail: serde_json::json!({"archived": ["archived"]}),
                synced: Default::default(),
            }],
        })));
        assert_eq!(thread_open(&store, "recent"), ThreadOpen::Listed);
        assert_eq!(thread_open(&store, "archived"), ThreadOpen::Archived);
        assert_eq!(thread_open(&store, "older"), ThreadOpen::Discover);
    }

    #[test]
    fn parent_destination_handles_same_scope_cross_scope_subagent_and_linked_host() {
        let lead_scope = scope("/work/ox", Runtime::Claude.route(None));
        let worker_scope = scope("/work/ox-wt", Route::CODEX_SUBSCRIPTION);

        // Cross-scope host worker
        let cross = worker_origin(
            Some(lead_scope.clone()),
            "/work/ox",
            "lead-1",
            2,
            Relation::Worker,
            None,
        );
        let dest = parent_destination(
            &worker_scope,
            Some(&cross),
            None,
            |_| None,
            |lookup| {
                (lookup.id() == Some("lead-1"))
                    .then(|| (lead_scope.clone(), Some("Fix hierarchy".into())))
            },
        );
        assert_eq!(
            dest,
            Some(ParentDestination::HostScope {
                scope: lead_scope.clone(),
                id: "lead-1".into(),
                title: Some("Fix hierarchy".into()),
            })
        );
        assert_eq!(
            dest.unwrap().button_label().as_deref(),
            Some("← Back to lead · Fix hierarchy")
        );

        // Native subagent in same scope
        let sub = parent_destination(
            &lead_scope,
            None,
            Some("lead-1"),
            |id| (id == "lead-1").then(|| "Codex lead".into()),
            |_| None,
        );
        assert_eq!(
            sub,
            Some(ParentDestination::SameScope {
                id: "lead-1".into(),
                title: Some("Codex lead".into()),
            })
        );

        // Handoff returns None (it is its own lead)
        let handoff = worker_origin(
            Some(lead_scope.clone()),
            "/work/ox",
            "lead-1",
            2,
            Relation::Handoff,
            None,
        );
        assert_eq!(
            parent_destination(&worker_scope, Some(&handoff), None, |_| None, |_| None),
            None
        );

        // Linked host worker returns LinkedHost caption with no local button
        let linked = worker_origin(
            Some(lead_scope.clone()),
            "/work/ox",
            "lead-1",
            2,
            Relation::Worker,
            Some("studio"),
        );
        let remote = parent_destination(&worker_scope, Some(&linked), None, |_| None, |_| None);
        assert_eq!(
            remote,
            Some(ParentDestination::LinkedHost {
                host: "studio".into()
            })
        );
        assert_eq!(remote.as_ref().unwrap().button_label(), None);
        assert_eq!(
            remote.unwrap().linked_caption().as_deref(),
            Some("Lead on studio")
        );
    }

    #[test]
    fn session_and_thread_helpers_identify_host_children_and_reset_folds() {
        let lead_scope = scope("/work/ox", Runtime::Claude.route(None));
        let worker_scope = scope("/work/ox-wt", Route::CODEX_SUBSCRIPTION);
        let origin = worker_origin(
            Some(lead_scope.clone()),
            "/work/ox",
            "lead-1",
            5,
            Relation::Worker,
            None,
        );
        let view = SessionView {
            id: "w-5".into(),
            title: "Run tests".into(),
            parent: None,
            status: "running".into(),
            updated_at: 42,
            capabilities: vec!["open".into()],
            detail: serde_json::json!({
                "worker": true,
                "origin": origin,
            }),
        };
        let (role, parsed_origin) = classify_session(&view);
        assert_eq!(role, Role::Worker { job_id: Some(5) });
        assert!(parsed_origin.is_some());
        assert!(is_host_child_of(
            &worker_scope,
            &view,
            &lead_scope,
            "lead-1",
            &HashSet::from([&lead_scope]),
        ));
        assert!(!is_host_child_of(
            &worker_scope,
            &view,
            &lead_scope,
            "other",
            &HashSet::from([&lead_scope]),
        ));

        let subagent_view = SessionView {
            id: "sub-1".into(),
            title: "Explore".into(),
            parent: Some("lead-1".into()),
            status: "idle".into(),
            updated_at: 40,
            capabilities: vec!["open".into()],
            detail: serde_json::json!({}),
        };
        assert!(is_host_child_of(
            &lead_scope,
            &subagent_view,
            &lead_scope,
            "lead-1",
            &HashSet::from([&lead_scope]),
        ));
        assert!(!is_host_child_of(
            &worker_scope,
            &subagent_view,
            &lead_scope,
            "lead-1",
            &HashSet::from([&lead_scope]),
        ));

        let row = ThreadRow {
            worker: false,
            parent_thread_id: Some("lead-1".into()),
            agent_nickname: None,
            id: "sub-1".into(),
            cwd: PathBuf::from("/work/ox"),
            model_provider: "openai".into(),
            model: None,
            name: Some("Explore".into()),
            preview: String::new(),
            generated_title: None,
            updated_at: 40,
            status: None,
            unread: false,
            activity_order: 0,
        };
        assert_eq!(classify_thread(&row, None), Role::Subagent);

        let mut fold = FoldState::default();
        fold.toggle((lead_scope.clone(), "lead-1".into()), false);
        assert!(fold.is_expanded(
            &(lead_scope.clone(), "lead-1".into()),
            &TreeRollup::default(),
            false
        ));
        fold.clear();
        assert!(!fold.is_expanded(
            &(lead_scope, "lead-1".into()),
            &TreeRollup::default(),
            false
        ));
    }

    #[test]
    fn explicitly_collapsed_lead_still_reveals_waiting_worker_in_needs_approval_without_double_counting()
     {
        let sc = scope("/work/ox", Route::CODEX_SUBSCRIPTION);
        let origin = worker_origin(
            Some(sc.clone()),
            "/work/ox",
            "lead",
            1,
            Relation::Worker,
            None,
        );
        let make_inputs = |needs_approval_filter: bool| {
            vec![
                TreeInput {
                    key: (sc.clone(), "lead".into()),
                    item: ("lead", false),
                    title: "Orchestrator".into(),
                    role: Role::Lead,
                    parent: None,
                    updated_at: 10,
                    running: false,
                    waiting: false,
                    matched: !needs_approval_filter,
                },
                TreeInput {
                    key: (sc.clone(), "worker-1".into()),
                    item: ("worker-1", true),
                    title: "Apply patch".into(),
                    role: classify(Some(&origin), true, None),
                    parent: parent_lookup(&sc, Some(&origin), None),
                    updated_at: 20,
                    running: false,
                    waiting: true,
                    matched: true,
                },
            ]
        };

        // User explicitly collapsed the lead while viewing All.
        let mut fold = FoldState::default();
        fold.toggle((sc.clone(), "lead".into()), true);
        let (all_rows, _) = build_tree(make_inputs(false), Sort::Recent, false, &fold);
        assert_eq!(all_rows.len(), 1);
        assert_eq!(all_rows[0].key.1, "lead");
        assert!(!all_rows[0].expanded);
        assert_eq!(all_rows[0].rollup.waiting, 1);

        // Home's "Needs approval" shortcut switches Activity to Filter::NeedsApproval
        // (filtering = true). The explicit collapse is overridden so the waiting worker
        // is directly reachable under the idle lead anchor, and only the 1 waiting worker
        // counts as a matched pending conversation.
        let (pending_rows, counts) = build_tree(make_inputs(true), Sort::Recent, true, &fold);
        assert_eq!(counts.matched, 1);
        assert_eq!(pending_rows.len(), 2);
        assert_eq!(pending_rows[0].key.1, "lead");
        assert!(pending_rows[0].expanded);
        assert!(!pending_rows[0].matched);
        assert!(!pending_rows[0].item.1);
        assert_eq!(pending_rows[1].key.1, "worker-1");
        assert_eq!(pending_rows[1].depth, 1);
        assert!(pending_rows[1].matched);
        assert!(pending_rows[1].item.1);
    }

    #[test]
    fn nested_subordinate_exposes_rollup_and_reveals_grandchildren_when_expanded() {
        let sc = scope("/work/ox", Route::CODEX_SUBSCRIPTION);
        let make_inputs = || {
            vec![
                lead_input(&sc, "lead", "Lead", 10),
                TreeInput {
                    key: (sc.clone(), "worker".into()),
                    item: "worker",
                    title: "Worker".into(),
                    role: Role::Worker { job_id: Some(1) },
                    parent: parent_lookup(&sc, None, Some("lead")),
                    updated_at: 20,
                    running: false,
                    waiting: false,
                    matched: true,
                },
                TreeInput {
                    key: (sc.clone(), "grandchild".into()),
                    item: "grandchild",
                    title: "Subagent".into(),
                    role: Role::Subagent,
                    parent: parent_lookup(&sc, None, Some("worker")),
                    updated_at: 30,
                    running: true,
                    waiting: false,
                    matched: true,
                },
            ]
        };

        let mut fold = FoldState::default();
        fold.toggle((sc.clone(), "lead".into()), false);
        let (rows, _) = build_tree(make_inputs(), Sort::Recent, false, &fold);
        let ids: Vec<&str> = rows.iter().map(|r| r.key.1.as_str()).collect();
        assert_eq!(ids, ["lead", "worker"]);
        assert_eq!(rows[1].rollup.children, 1);
        assert_eq!(rows[1].rollup.running, 1);
        assert!(!rows[1].expanded);

        // Expanding the intermediate subordinate reveals its grandchild.
        fold.toggle((sc.clone(), "worker".into()), false);
        let (rows, _) = build_tree(make_inputs(), Sort::Recent, false, &fold);
        let ids: Vec<(&str, usize)> = rows.iter().map(|r| (r.key.1.as_str(), r.depth)).collect();
        assert_eq!(ids, [("lead", 0), ("worker", 1), ("grandchild", 2)]);
        assert!(rows[1].expanded);
    }

    #[test]
    fn store_tree_signature_changes_when_approvals_or_live_turns_change() {
        let idle = store_tree_signature(7, Vec::<String>::new(), Vec::<String>::new());
        let ask_arrived = store_tree_signature(7, vec!["w1".into(), "w1".into()], Vec::new());
        let turn_started = store_tree_signature(7, Vec::new(), vec!["w2".into()]);
        assert_ne!(idle, ask_arrived);
        assert_ne!(idle, turn_started);
        assert_eq!(ask_arrived.1, vec!["w1".to_owned()]);
    }
}
