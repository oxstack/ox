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
    /// Project folder + session id on the same paired host (native subagent or terminal lead).
    ProjectSession { project: PathBuf, id: String },
    /// Lead lives on another linked host; never resolves in the local catalog.
    LinkedHost { host: String },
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

pub(crate) fn classify_session(session: &SessionView) -> (Role, Option<Origin>) {
    let origin = session_origin(session);
    let worker_flag = session.detail.get("worker").and_then(|v| v.as_bool()) == Some(true);
    let role = classify(origin.as_ref(), worker_flag, session.parent.as_deref());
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
                id: session,
            },
        });
    }
    let parent_id = parent_id?;
    Some(ParentLookup::ProjectSession {
        project: own_scope.project.clone(),
        id: parent_id.to_owned(),
    })
}

/// Resolve where "Back to lead" should jump for an open conversation.
pub(crate) fn parent_destination(
    current_scope: &Scope,
    origin: Option<&Origin>,
    parent_thread_id: Option<&str>,
    same_scope_title: impl Fn(&str) -> Option<String>,
    host_scope_title: impl Fn(&Scope, &str) -> Option<String>,
) -> Option<ParentDestination> {
    if let Some(origin) = origin {
        if origin.relation == Relation::Handoff || origin.handoff.is_some() {
            return None;
        }
        if let Some(linked) = &origin.linked {
            return Some(ParentDestination::LinkedHost {
                host: linked.host.clone(),
            });
        }
        let parent_id = origin.parent.session.as_deref()?;
        if let Some(parent_scope) = &origin.parent.scope {
            if parent_scope == current_scope {
                let title = same_scope_title(parent_id)
                    .or_else(|| host_scope_title(parent_scope, parent_id));
                return Some(ParentDestination::SameScope {
                    id: parent_id.to_owned(),
                    title,
                });
            }
            let title = host_scope_title(parent_scope, parent_id);
            return Some(ParentDestination::HostScope {
                scope: parent_scope.clone(),
                id: parent_id.to_owned(),
                title,
            });
        }
        // Terminal parent without a recorded host scope: link only if it exists in this scope.
        if origin.parent.project == current_scope.project
            && let Some(title) = same_scope_title(parent_id)
        {
            return Some(ParentDestination::SameScope {
                id: parent_id.to_owned(),
                title: Some(title),
            });
        }
        return None;
    }
    let parent_id = parent_thread_id?;
    Some(ParentDestination::SameScope {
        id: parent_id.to_owned(),
        title: same_scope_title(parent_id),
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

/// Whether `session` (in `child_scope`) is a host-local worker or subagent of
/// `(parent_scope, parent_id)`.
pub(crate) fn is_host_child_of(
    child_scope: &Scope,
    session: &SessionView,
    parent_scope: &Scope,
    parent_id: &str,
) -> bool {
    if parent_id.is_empty() || (child_scope == parent_scope && session.id == parent_id) {
        return false;
    }
    if let Some(origin) = session_origin(session) {
        if origin.relation == Relation::Handoff
            || origin.handoff.is_some()
            || origin.linked.is_some()
        {
            return false;
        }
        if origin.parent.session.as_deref() != Some(parent_id) {
            return false;
        }
        return match &origin.parent.scope {
            Some(scope) => scope == parent_scope,
            None => origin.parent.project == parent_scope.project,
        };
    }
    child_scope == parent_scope && session.parent.as_deref() == Some(parent_id)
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

impl TreeRollup {
    /// Short uppercase monospaced label for the inline branch toggle bar.
    pub(crate) fn branch_label(self, expanded: bool) -> String {
        let chevron = if expanded { "▾" } else { "▸" };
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
    /// Rows that matched the current filter/search directly (excludes non-matching parent anchors).
    pub(crate) matched: usize,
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
        ParentLookup::HostScope { scope, .. } => {
            Some(format!("Lead in {}", folder_leaf(&scope.project)))
        }
        ParentLookup::ProjectSession { project, .. } => {
            Some(format!("Lead in {}", folder_leaf(project)))
        }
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
    let mut by_scope: HashMap<(Scope, String), usize> = HashMap::with_capacity(count);
    let mut by_project: HashMap<(PathBuf, String), usize> = HashMap::with_capacity(count);
    for (idx, input) in inputs.iter().enumerate() {
        by_scope.entry(input.key.clone()).or_insert(idx);
        by_project
            .entry((input.key.0.project.clone(), input.key.1.clone()))
            .or_insert(idx);
    }

    // Resolve each node's parent index (ignoring self-links and linked-host parents).
    let mut parent_of: Vec<Option<usize>> = vec![None; count];
    for (idx, input) in inputs.iter().enumerate() {
        let resolved = match &input.parent {
            Some(ParentLookup::HostScope { scope, id }) => by_scope
                .get(&(scope.clone(), id.clone()))
                .or_else(|| by_project.get(&(scope.project.clone(), id.clone())))
                .copied(),
            Some(ParentLookup::ProjectSession { project, id }) => by_scope
                .get(&(input.key.0.clone(), id.clone()))
                .or_else(|| by_project.get(&(project.clone(), id.clone())))
                .copied(),
            Some(ParentLookup::LinkedHost { .. }) | None => None,
        };
        if let Some(parent_idx) = resolved
            && parent_idx != idx
        {
            parent_of[idx] = Some(parent_idx);
        }
    }

    // Break any malformed cycle by detaching the back-edge node as a root.
    for start in 0..count {
        let mut seen = HashSet::new();
        let mut cursor = start;
        seen.insert(cursor);
        while let Some(parent_idx) = parent_of[cursor] {
            if !seen.insert(parent_idx) {
                parent_of[cursor] = None;
                break;
            }
            cursor = parent_idx;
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

    // Compute subtree rollups bottom-up.
    let mut rollups = vec![TreeRollup::default(); count];
    fn compute_rollup<T>(
        idx: usize,
        inputs: &[TreeInput<T>],
        children: &[Vec<usize>],
        rollups: &mut [TreeRollup],
    ) -> TreeRollup {
        let mut total = TreeRollup {
            children: 0,
            descendants: 0,
            running: 0,
            waiting: 0,
            latest_activity: inputs[idx].updated_at,
        };
        for &child in &children[idx] {
            let below = compute_rollup(child, inputs, children, rollups);
            total.children += 1;
            total.descendants += 1 + below.descendants;
            total.running += below.running + usize::from(inputs[child].running);
            total.waiting += below.waiting + usize::from(inputs[child].waiting);
            total.latest_activity = total.latest_activity.max(below.latest_activity);
        }
        rollups[idx] = total;
        total
    }
    for &root in &roots {
        compute_rollup(root, &inputs, &children, &mut rollups);
    }

    // Order roots by the selected sort (using rolled-up latest_activity for Recent).
    roots.sort_by(|&a, &b| match sort {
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
            }
        );
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].key.1, "remote-w");
        assert_eq!(rows[0].depth, 0);
        assert_eq!(rows[0].parent_label.as_deref(), Some("Lead on mac-studio"));
        assert_eq!(rows[1].key.1, "lead");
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
                assert!(matches!(action, Action::OpenCatalogRow(row) if row.id == "lead"));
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
            |sc, id| (sc == &lead_scope && id == "lead-1").then(|| "Fix hierarchy".into()),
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
            |_, _| None,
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
            parent_destination(&worker_scope, Some(&handoff), None, |_| None, |_, _| None),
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
        let remote = parent_destination(&worker_scope, Some(&linked), None, |_| None, |_, _| None);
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
            "lead-1"
        ));
        assert!(!is_host_child_of(
            &worker_scope,
            &view,
            &lead_scope,
            "other"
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
            "lead-1"
        ));
        assert!(!is_host_child_of(
            &worker_scope,
            &subagent_view,
            &lead_scope,
            "lead-1"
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
