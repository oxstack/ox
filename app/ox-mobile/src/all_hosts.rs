//! The All hosts scope on Home: which rows it lists, in which order, and the
//! device-local preferences behind it.
//!
//! `ox_desk_core::overview::select` decides the bands. This module feeds it:
//! it turns each paired host's sessions (live, or from the copy saved at the
//! last visit) into top-level families with their workers rolled up, gives
//! the families an order that does not follow `updated_at`, and flattens the
//! selection into rows. Every key carries the host's pairing, because two
//! hosts can list the same scope and session id. Nothing here draws or talks
//! to a host, so all of it is tested on the build machine.
use crate::{
    defined_projects::{self as defined, Recent, Status},
    live_sessions::LiveSessions,
    session_tree::{self, FoldState, TreeInput, TreeRollup},
};
use ox_desk_core::{
    host_protocol::{Scope, SessionView},
    live_catalog::{ActivityCounts, LiveCatalogEvent},
    overview::{self, Limits, State},
};
use serde_json::{Map, Value};
use std::collections::{BTreeSet, HashMap};

/// Which of Home's two scopes is selected.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum ScopeChoice {
    /// The selected host's Home, as it always was.
    #[default]
    Host,
    /// The overview across every included paired host.
    All,
}

/// The All hosts scope and its options, stored on this phone only.
///
/// A newer release can store a value this one does not offer (another idle
/// window, another scope). It is read as the nearest thing this release
/// knows, and written back unchanged unless the person changes that field
/// here, so a mixed install does not lose it.
#[derive(Clone, Debug, Default)]
pub(crate) struct Preferences {
    scope: ScopeChoice,
    scene: bool,
    limits: Limits,
    /// Pairings left out of the overview. Storing the exclusions means a
    /// newly paired host is included.
    excluded: BTreeSet<String>,
    /// Fields this version does not know, kept when it saves.
    extra: Map<String, Value>,
    /// The known fields exactly as they were stored.
    raw: Map<String, Value>,
    /// Which known fields were changed on this phone since they were read.
    edited: BTreeSet<&'static str>,
}

impl PartialEq for Preferences {
    fn eq(&self, other: &Self) -> bool {
        self.scope == other.scope
            && self.scene == other.scene
            && self.limits == other.limits
            && self.excluded == other.excluded
            && self.extra == other.extra
    }
}

const SCENE: &str = "home_scene";
const SCOPE: &str = "scope";
const IDLE_WINDOW: &str = "idle_window_secs";
const IDLE_ROWS: &str = "idle_rows";
const EXCLUDED: &str = "excluded";

impl Preferences {
    /// Read the stored value. Anything missing, malformed or unknown falls
    /// back to its default on its own.
    pub(crate) fn parse(text: &str) -> Self {
        let Ok(Value::Object(mut map)) = serde_json::from_str::<Value>(text) else {
            return Self::default();
        };
        let mut raw = Map::new();
        for key in [SCOPE, IDLE_WINDOW, IDLE_ROWS, EXCLUDED, SCENE] {
            if let Some(value) = map.remove(key) {
                raw.insert(key.into(), value);
            }
        }
        let scope = match raw.get(SCOPE) {
            Some(Value::String(scope)) if scope == "all" => ScopeChoice::All,
            _ => ScopeChoice::Host,
        };
        let window = raw.get(IDLE_WINDOW).and_then(Value::as_i64);
        let rows = raw.get(IDLE_ROWS).and_then(Value::as_i64);
        let excluded = match raw.get(EXCLUDED) {
            Some(Value::Array(items)) => items
                .iter()
                .filter_map(|item| match item {
                    Value::String(pairing) if !pairing.is_empty() => Some(pairing.clone()),
                    _ => None,
                })
                .collect(),
            _ => BTreeSet::new(),
        };
        Self {
            scope,
            scene: raw.get(SCENE).and_then(Value::as_bool).unwrap_or_default(),
            limits: Limits::from_persisted(window, rows),
            excluded,
            extra: map,
            raw,
            edited: BTreeSet::new(),
        }
    }

    pub(crate) fn encode(&self) -> String {
        let mut map = self.extra.clone();
        let mut put = |key: &'static str, value: Value| {
            let stored = (!self.edited.contains(key))
                .then(|| self.raw.get(key).cloned())
                .flatten();
            map.insert(key.into(), stored.unwrap_or(value));
        };
        put(
            SCOPE,
            Value::String(
                match self.scope {
                    ScopeChoice::Host => "host",
                    ScopeChoice::All => "all",
                }
                .into(),
            ),
        );
        put(SCENE, self.scene.into());
        put(IDLE_WINDOW, self.limits.idle_window_secs.into());
        put(IDLE_ROWS, (self.limits.idle_per_host as u64).into());
        put(
            EXCLUDED,
            Value::Array(self.excluded.iter().cloned().map(Value::String).collect()),
        );
        Value::Object(map).to_string()
    }

    pub(crate) fn scene(&self) -> bool {
        self.scene
    }

    pub(crate) fn toggle_scene(&mut self) {
        self.scene = !self.scene;
        self.edited.insert(SCENE);
    }

    pub(crate) fn scope(&self) -> ScopeChoice {
        self.scope
    }

    pub(crate) fn limits(&self) -> Limits {
        self.limits
    }

    pub(crate) fn set_scope(&mut self, scope: ScopeChoice) {
        self.scope = scope;
        self.edited.insert(SCOPE);
    }

    pub(crate) fn set_idle_window(&mut self, secs: i64) {
        self.limits.idle_window_secs = secs;
        self.edited.insert(IDLE_WINDOW);
    }

    pub(crate) fn set_idle_rows(&mut self, rows: usize) {
        self.limits.idle_per_host = rows;
        self.edited.insert(IDLE_ROWS);
    }

    pub(crate) fn excluded(&self) -> &BTreeSet<String> {
        &self.excluded
    }

    pub(crate) fn includes(&self, pairing: &str) -> bool {
        !self.excluded.contains(pairing)
    }

    pub(crate) fn set_included(&mut self, pairing: &str, included: bool) {
        if included {
            self.excluded.remove(pairing);
        } else {
            self.excluded.insert(pairing.to_owned());
        }
        self.edited.insert(EXCLUDED);
    }
}

/// Whether Home offers the All hosts scope: only with two or more paired
/// hosts that can be opened.
pub(crate) fn offered(openable_hosts: usize) -> bool {
    openable_hosts >= 2
}

/// Whether Home shows the scope control, given the paired hosts once they
/// have been read (`None` before). With All hosts saved, the control and
/// the overview stay up until the list is read, rather than drawing one
/// host's Home first and replacing it a moment later. With the host scope
/// saved, nothing waits.
pub(crate) fn scope_offered(scope: ScopeChoice, openable_hosts: Option<usize>) -> bool {
    match openable_hosts {
        Some(count) => offered(count),
        None => scope == ScopeChoice::All,
    }
}

/// Whether Home shows the overview instead of the selected host's Home.
pub(crate) fn shows_overview(scope: ScopeChoice, openable_hosts: Option<usize>) -> bool {
    scope == ScopeChoice::All && scope_offered(scope, openable_hosts)
}

/// How a host's group can describe its connection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Connection {
    /// Not answered yet.
    Connecting,
    /// Its session list is live.
    Online,
    /// It could not be reached.
    Offline,
    /// It answered but is too old to list its sessions.
    Outdated,
}

/// One paired host, as the overview receives it.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct HostInput {
    pub pairing: String,
    pub name: String,
    /// The name the groups are ordered by. It must not depend on which host
    /// is current, so it is the paired host's saved name or address.
    pub order_name: String,
    pub connection: Connection,
    pub latency_ms: Option<u128>,
    /// The host's sessions: live, merged with saved history, or saved only.
    pub rows: Vec<Recent>,
    /// When the rows come from a saved copy, when it was saved (epoch ms).
    pub saved_at: Option<i64>,
    /// What an outdated host can still report.
    pub counts: Option<ActivityCounts>,
    /// Why the host lists nothing live, in its own words.
    pub note: Option<String>,
    /// Projects with an approval waiting on a thread that does not exist
    /// yet. They have no row of their own.
    pub drafts: usize,
}

/// Put the hosts in the overview's fixed order: by name, then pairing.
/// Which host is current does not move any group or band row.
pub(crate) fn order_hosts(hosts: &mut [HostInput]) {
    hosts.sort_by(|a, b| {
        a.order_name
            .to_lowercase()
            .cmp(&b.order_name.to_lowercase())
            .then_with(|| a.order_name.cmp(&b.order_name))
            .then_with(|| a.pairing.cmp(&b.pairing))
    });
}

/// Saved rows carry no running or waiting state: that is only true live.
pub(crate) fn saved_rows<'a>(
    rows: impl IntoIterator<Item = &'a (Scope, SessionView)>,
) -> Vec<Recent> {
    let none = LiveSessions::default();
    defined::recent_activity(rows.into_iter().map(|(scope, row)| {
        let mut recent = none.recent_session(scope, row, false);
        recent.status = Status::Idle;
        recent
    }))
}

/// A host's live rows over what was saved for it. A live row wins over its
/// saved copy; saved rows the live list no longer carries stay as history.
pub(crate) fn merged_rows(live: Vec<Recent>, saved: Vec<Recent>) -> Vec<Recent> {
    defined::recent_activity(live.into_iter().chain(saved))
}

/// One other host's sessions as the overview keeps them between visits.
///
/// While the host is followed, its list is live. When the overview stops
/// following it (another screen, the background, a host switch), the last
/// list stays with its running and waiting state until the next snapshot
/// replaces it, so returning to the overview does not move rows out of
/// NEEDS YOU and back. Only a host known to be unreachable, or one never
/// seen live, shows the saved copy, without state.
#[derive(Default)]
pub(crate) struct HostSessions {
    live: Option<LiveSessions>,
    /// A snapshot being received. It replaces `live` once it is complete,
    /// so a list is never drawn half read.
    incoming: Option<LiveSessions>,
    /// The saved copy and when it was saved (epoch ms): Home's launch copy,
    /// or what the overview last saw live.
    saved: Option<(i64, Vec<(Scope, SessionView)>)>,
}

impl HostSessions {
    /// Home's launch copy, unless something newer is already known.
    pub(crate) fn seed_saved(&mut self, saved_at: i64, rows: Vec<(Scope, SessionView)>) {
        if self.saved.is_none() {
            self.saved = Some((saved_at, rows));
        }
    }

    /// What a host showed while it was the current one, kept as it was
    /// when the phone switched away from it: its live list, when it had
    /// one, and the history Home had read for it. History newer than any
    /// saved copy replaces it; a row the live list lists or has archived is
    /// kept once or left out, as on Home.
    pub(crate) fn seed_departing(
        &mut self,
        live: Option<LiveSessions>,
        history: Vec<(Scope, SessionView)>,
        now_ms: i64,
    ) {
        if !history.is_empty() {
            self.saved = Some((now_ms, history));
        }
        if let Some(live) = live {
            self.live = Some(live);
            self.pause(now_ms);
        }
    }

    /// Apply one event from the running watch. A reset (the start of a
    /// snapshot frame, first or later) builds a new list aside, and
    /// `settle` shows it when the watch says that snapshot is complete.
    pub(crate) fn apply(&mut self, event: LiveCatalogEvent) {
        if matches!(event, LiveCatalogEvent::Reset) {
            self.incoming = Some(LiveSessions::default());
            return;
        }
        match &mut self.incoming {
            Some(incoming) => incoming.apply(event),
            None => self.live.get_or_insert_default().apply(event),
        };
    }

    /// The snapshot being received is complete: show it.
    pub(crate) fn settle(&mut self) {
        if let Some(fresh) = self.incoming.take() {
            self.live = Some(fresh);
        }
    }

    /// The watch stopped. The list stays, with its state, and becomes the
    /// saved copy as well.
    pub(crate) fn pause(&mut self, now_ms: i64) {
        self.incoming = None;
        let Some(live) = &self.live else {
            return;
        };
        let mut rows = live.rows();
        let mut seen: std::collections::HashSet<(Scope, String)> = rows
            .iter()
            .map(|(scope, row)| (scope.clone(), row.id.clone()))
            .collect();
        // An older saved row the host has archived since stays out, so a
        // later disconnect, which forgets the archive, cannot bring it back.
        if let Some((_, older)) = self.saved.take() {
            rows.extend(older.into_iter().filter(|(scope, row)| {
                !live.archived_id(scope, &row.id) && seen.insert((scope.clone(), row.id.clone()))
            }));
        }
        self.saved = Some((now_ms, rows));
    }

    /// The host went away: what it showed is only a saved copy now.
    pub(crate) fn lose(&mut self, now_ms: i64) {
        self.pause(now_ms);
        self.live = None;
    }

    fn shows_live(&self, connection: Connection) -> bool {
        self.live.is_some() && matches!(connection, Connection::Online | Connection::Connecting)
    }

    /// The rows to list and, when they are a saved copy, when it was saved.
    /// A saved row the live list has archived is left out.
    pub(crate) fn rows(&self, connection: Connection) -> (Vec<Recent>, Option<i64>) {
        let archived = |scope: &Scope, id: &str| {
            self.live
                .as_ref()
                .is_some_and(|live| live.archived_id(scope, id))
        };
        let saved = saved_rows(
            self.saved
                .iter()
                .flat_map(|(_, rows)| rows)
                .filter(|(scope, row)| !archived(scope, &row.id)),
        );
        match &self.live {
            Some(live) if self.shows_live(connection) => (merged_rows(live.recent(), saved), None),
            _ => (saved, self.saved.as_ref().map(|(at, _)| *at)),
        }
    }

    /// Projects whose draft waits for an approval, while the list is shown
    /// with its state.
    pub(crate) fn drafts(&self, connection: Connection) -> usize {
        match &self.live {
            Some(live) if self.shows_live(connection) => live.draft_waiting.len(),
            _ => 0,
        }
    }
}

/// The order needs-you and live rows keep: when the phone first saw each
/// conversation. Updates never move a row; only a change of state does.
#[derive(Debug, Default)]
pub(crate) struct Order {
    next: u64,
    seen: HashMap<(String, Scope, String), u64>,
}

impl Order {
    fn rank(&mut self, pairing: &str, scope: &Scope, id: &str) -> u64 {
        let next = &mut self.next;
        *self
            .seen
            .entry((pairing.to_owned(), scope.clone(), id.to_owned()))
            .or_insert_with(|| {
                *next += 1;
                *next
            })
    }

    /// A host left the overview: its rows start afresh if it comes back.
    pub(crate) fn forget_host(&mut self, pairing: &str) {
        self.seen.retain(|(host, _, _), _| host != pairing);
    }
}

/// The identity of one overview row. Every key names its host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum RowKey {
    NeedsYou,
    Drafts(String),
    Empty,
    Host(String),
    Note(String),
    AllOn(String),
    Thread(String, Scope, String),
}

/// One conversation row: a lead, or a worker shown under its expanded lead.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ThreadRow {
    pub host: usize,
    pub recent: Recent,
    pub depth: usize,
    pub rollup: TreeRollup,
    pub expanded: bool,
    /// The row is in the NEEDS YOU band, which names its host.
    pub band: bool,
    /// Who a lead-less worker belongs to.
    pub parent_label: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Row {
    /// `NEEDS YOU · n`.
    NeedsYou(usize),
    /// Approvals waiting on threads not started yet, on one host.
    Drafts {
        host: usize,
        count: usize,
    },
    /// No host is included.
    Empty,
    /// A host's header: its name and connection.
    Host {
        host: usize,
        status: String,
    },
    /// What an old or unreachable host can still say.
    Note {
        host: usize,
        text: String,
    },
    /// The link to that host's own Home, with what the overview left out.
    AllOn {
        host: usize,
        older: usize,
        other_workers: usize,
    },
    Thread(Box<ThreadRow>),
}

impl Row {
    pub(crate) fn key(&self, hosts: &[HostInput]) -> RowKey {
        let pairing = |host: &usize| hosts[*host].pairing.clone();
        match self {
            Self::NeedsYou(_) => RowKey::NeedsYou,
            Self::Drafts { host, .. } => RowKey::Drafts(pairing(host)),
            Self::Empty => RowKey::Empty,
            Self::Host { host, .. } => RowKey::Host(pairing(host)),
            Self::Note { host, .. } => RowKey::Note(pairing(host)),
            Self::AllOn { host, .. } => RowKey::AllOn(pairing(host)),
            Self::Thread(row) => RowKey::Thread(
                pairing(&row.host),
                row.recent.scope.clone(),
                row.recent.id.clone(),
            ),
        }
    }
}

/// A top-level conversation and what is drawn under it.
struct Family {
    rows: Vec<ThreadRow>,
    state: State,
    updated_at: i64,
    detached: bool,
}

/// Group one host's rows into top-level families, workers rolled up, in the
/// order the phone first saw them.
fn families(
    host: usize,
    input: &HostInput,
    order: &mut Order,
    fold: Option<&FoldState>,
) -> Vec<Family> {
    let empty = FoldState::default();
    let inputs = input
        .rows
        .iter()
        .enumerate()
        .map(|(index, row)| TreeInput {
            key: (row.scope.clone(), row.id.clone()),
            item: index,
            title: row.title.clone(),
            role: row.role,
            parent: row.parent.clone(),
            updated_at: row.updated_at,
            running: row.status == Status::Live,
            waiting: row.status == Status::NeedsApproval,
            matched: true,
        })
        .collect();
    let (tree, _) = session_tree::build_tree(
        inputs,
        crate::catalog_rows::Sort::Recent,
        false,
        fold.unwrap_or(&empty),
    );
    let mut families: Vec<(u64, Family)> = Vec::new();
    for node in tree {
        let recent = input.rows[node.item].clone();
        let row = ThreadRow {
            host,
            depth: node.depth,
            rollup: node.rollup,
            expanded: node.expanded,
            band: false,
            parent_label: node.parent_label,
            recent,
        };
        if node.depth == 0 {
            let lead = &row.recent;
            let state = if lead.status == Status::NeedsApproval || row.rollup.waiting > 0 {
                State::NeedsYou
            } else if lead.status == Status::Live || row.rollup.running > 0 {
                State::Live
            } else {
                State::Idle
            };
            let rank = order.rank(&input.pairing, &lead.scope, &lead.id);
            families.push((
                rank,
                Family {
                    state,
                    updated_at: row.rollup.latest_activity,
                    detached: lead.role.is_subordinate(),
                    rows: vec![row],
                },
            ));
        } else if let Some((_, family)) = families.last_mut() {
            family.rows.push(row);
        }
    }
    families.sort_by_key(|(rank, _)| *rank);
    families.into_iter().map(|(_, family)| family).collect()
}

/// The text after a host's name: its connection, round trip and, when the
/// rows are a saved copy, how old it is.
pub(crate) fn host_status(
    connection: Connection,
    latency_ms: Option<u128>,
    saved_age_secs: Option<i64>,
    counts: Option<ActivityCounts>,
) -> String {
    let mut parts = vec![match connection {
        Connection::Connecting => "connecting…".to_owned(),
        Connection::Online => "online".to_owned(),
        Connection::Offline => "offline".to_owned(),
        Connection::Outdated => "needs an update".to_owned(),
    }];
    if matches!(connection, Connection::Online | Connection::Outdated)
        && let Some(ms) = latency_ms
    {
        parts.push(format!("{ms} ms"));
    }
    if let Some(counts) = counts {
        parts.push(format!("{} running", counts.running));
        if counts.approvals > 0 {
            parts.push(format!("{} need you", counts.approvals));
        }
    }
    if let Some(age) = saved_age_secs {
        parts.push(format!("saved {}", short_ago(age)));
    }
    parts.join(" · ")
}

/// `just now`, `12m ago`, `3h ago` or `2d ago`.
pub(crate) fn short_ago(seconds: i64) -> String {
    match seconds.max(0) {
        s if s < 60 => "just now".into(),
        s if s < 3600 => format!("{}m ago", s / 60),
        s if s < 86_400 => format!("{}h ago", s / 3600),
        s => format!("{}d ago", s / 86_400),
    }
}

/// The NEEDS YOU row for approvals on threads that are not started yet.
pub(crate) fn drafts_label(count: usize) -> String {
    match count {
        1 => "Approval waiting on a new thread".into(),
        count => format!("{count} approvals waiting on new threads"),
    }
}

/// What `All on <host>` says the overview left out.
pub(crate) fn left_out(older: usize, other_workers: usize) -> Option<String> {
    let mut parts = Vec::new();
    if older > 0 {
        parts.push(format!("{older} older"));
    }
    if other_workers > 0 {
        let noun = if other_workers == 1 {
            "other worker"
        } else {
            "other workers"
        };
        parts.push(format!("{other_workers} {noun}"));
    }
    (!parts.is_empty()).then(|| parts.join(" · "))
}

/// The overview's rows, top to bottom.
///
/// `now_ms` is the phone's clock. `folds` holds each host's expanded leads,
/// by pairing.
pub(crate) fn build(
    hosts: &[HostInput],
    order: &mut Order,
    folds: &HashMap<String, FoldState>,
    now_ms: i64,
    limits: Limits,
) -> Vec<Row> {
    if hosts.is_empty() {
        return vec![Row::Empty];
    }
    let mut all: Vec<Vec<Family>> = Vec::with_capacity(hosts.len());
    let mut inputs = Vec::with_capacity(hosts.len());
    for (index, host) in hosts.iter().enumerate() {
        let families = families(index, host, order, folds.get(&host.pairing));
        inputs.push(overview::Host {
            host: index,
            online: host.connection == Connection::Online,
            sessions: families
                .iter()
                .enumerate()
                .map(|(key, family)| overview::Session {
                    key,
                    state: family.state,
                    updated_at: family.updated_at,
                    detached_worker: family.detached,
                })
                .collect(),
        });
        all.push(families);
    }
    let selected = overview::select(inputs, now_ms.div_euclid(1000), limits);
    let mut take = |host: usize, key: usize, band: bool| {
        std::mem::take(&mut all[host][key].rows)
            .into_iter()
            .map(move |mut row| {
                row.band = band;
                Row::Thread(Box::new(row))
            })
    };
    let mut rows = Vec::new();
    let drafts: usize = hosts.iter().map(|host| host.drafts).sum();
    if !selected.needs_you.is_empty() || drafts > 0 {
        rows.push(Row::NeedsYou(selected.needs_you.len() + drafts));
        // Host by host, as the selector orders the band: a host's waiting
        // drafts first, then its threads.
        for (index, host) in hosts.iter().enumerate() {
            if host.drafts > 0 {
                rows.push(Row::Drafts {
                    host: index,
                    count: host.drafts,
                });
            }
            for (_, key) in selected.needs_you.iter().filter(|(h, _)| *h == index) {
                rows.extend(take(index, *key, true));
            }
        }
    }
    for group in &selected.hosts {
        let host = &hosts[group.host];
        let saved_age = host
            .saved_at
            .map(|saved_at| now_ms.saturating_sub(saved_at) / 1000);
        rows.push(Row::Host {
            host: group.host,
            status: host_status(host.connection, host.latency_ms, saved_age, host.counts),
        });
        if let Some(text) = &host.note {
            rows.push(Row::Note {
                host: group.host,
                text: text.clone(),
            });
        }
        for key in group.live.iter().chain(&group.recent) {
            rows.extend(take(group.host, *key, false));
        }
        if !group.quiet() {
            rows.push(Row::AllOn {
                host: group.host,
                older: group.older,
                other_workers: group.other_workers,
            });
        }
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session_tree::{ParentLookup, Role};
    use ox_desk_core::runtime::Route;

    const NOW_MS: i64 = 1_800_000_000_000;
    const NOW: i64 = NOW_MS / 1000;

    fn scope(project: &str) -> Scope {
        Scope {
            project: project.into(),
            route: Route::CODEX_SUBSCRIPTION,
        }
    }

    fn recent(id: &str, status: Status, updated_at: i64) -> Recent {
        Recent {
            scope: scope("/work/ox"),
            id: id.into(),
            title: format!("Thread {id}"),
            updated_at,
            status,
            live: true,
            role: Role::Lead,
            parent_hint: None,
            parent: None,
            handoff: false,
        }
    }

    fn worker(id: &str, lead: Option<&str>, status: Status, updated_at: i64) -> Recent {
        Recent {
            role: Role::Worker { job_id: None },
            parent: lead.map(|lead| ParentLookup::HostScope {
                scope: scope("/work/ox"),
                id: lead.to_owned(),
            }),
            ..recent(id, status, updated_at)
        }
    }

    fn host(pairing: &str, rows: Vec<Recent>) -> HostInput {
        HostInput {
            pairing: pairing.into(),
            name: pairing.into(),
            order_name: pairing.into(),
            connection: Connection::Online,
            latency_ms: None,
            rows,
            saved_at: None,
            counts: None,
            note: None,
            drafts: 0,
        }
    }

    fn pick(hosts: &[HostInput], order: &mut Order) -> Vec<Row> {
        build(hosts, order, &HashMap::new(), NOW_MS, Limits::default())
    }

    /// A compact picture of the rows: `!` band, `#` host, `>` all-on,
    /// `-` note, and `host/id@depth` threads.
    fn shape(hosts: &[HostInput], rows: &[Row]) -> Vec<String> {
        rows.iter()
            .map(|row| match row {
                Row::NeedsYou(n) => format!("! {n}"),
                Row::Drafts { host, count } => format!("? {} {count}", hosts[*host].pairing),
                Row::Empty => "empty".into(),
                Row::Host { host, status } => format!("# {} {status}", hosts[*host].pairing),
                Row::Note { host, text } => format!("- {} {text}", hosts[*host].pairing),
                Row::AllOn {
                    host,
                    older,
                    other_workers,
                } => format!("> {} {older} {other_workers}", hosts[*host].pairing),
                Row::Thread(row) => format!(
                    "{}/{}@{}{}",
                    hosts[row.host].pairing,
                    row.recent.id,
                    row.depth,
                    if row.band { " band" } else { "" }
                ),
            })
            .collect()
    }

    #[test]
    fn bands_follow_the_shared_selector() {
        let hosts = vec![
            host(
                "mini",
                vec![
                    recent("live", Status::Live, NOW - 10),
                    recent("idle", Status::Idle, NOW - 3600),
                    recent("old", Status::Idle, NOW - 3 * 86_400),
                ],
            ),
            host("server", vec![recent("ask", Status::NeedsApproval, NOW)]),
            host(
                "quiet",
                vec![recent("stale", Status::Idle, NOW - 9 * 86_400)],
            ),
        ];
        let rows = pick(&hosts, &mut Order::default());
        assert_eq!(
            shape(&hosts, &rows),
            vec![
                "! 1",
                "server/ask@0 band",
                "# mini online",
                "mini/live@0",
                "mini/idle@0",
                "> mini 1 0",
                "# server online",
                "> server 0 0",
                "# quiet online",
            ]
        );
    }

    #[test]
    fn two_hosts_with_the_same_scope_and_session_stay_apart() {
        let hosts = vec![
            host("a", vec![recent("same", Status::NeedsApproval, NOW)]),
            host("b", vec![recent("same", Status::Live, NOW)]),
        ];
        let rows = pick(&hosts, &mut Order::default());
        assert_eq!(
            shape(&hosts, &rows),
            vec![
                "! 1",
                "a/same@0 band",
                "# a online",
                "> a 0 0",
                "# b online",
                "b/same@0",
                "> b 0 0",
            ]
        );
        assert_eq!(hosts[1].name, "b");
        let keys: Vec<_> = rows.iter().map(|row| row.key(&hosts)).collect();
        assert_eq!(
            keys[1],
            RowKey::Thread("a".into(), scope("/work/ox"), "same".into())
        );
        assert_eq!(
            keys[5],
            RowKey::Thread("b".into(), scope("/work/ox"), "same".into())
        );
        assert_ne!(keys[1], keys[5]);
        for (i, key) in keys.iter().enumerate() {
            assert!(!keys[..i].contains(key), "duplicate key {key:?}");
        }
    }

    #[test]
    fn a_waiting_worker_promotes_its_lead_and_shows_under_it() {
        let hosts = vec![host(
            "mini",
            vec![
                recent("lead", Status::Idle, NOW - 7200),
                worker("w1", Some("lead"), Status::NeedsApproval, NOW - 5),
                worker("w2", Some("lead"), Status::Idle, NOW - 9),
            ],
        )];
        let rows = pick(&hosts, &mut Order::default());
        // A waiting worker expands its lead by default, as on Home.
        assert_eq!(
            shape(&hosts, &rows),
            vec![
                "! 1",
                "mini/lead@0 band",
                "mini/w1@1 band",
                "mini/w2@1 band",
                "# mini online",
                "> mini 0 0",
            ]
        );
        let Row::Thread(lead) = &rows[1] else {
            panic!("lead row")
        };
        assert_eq!(lead.rollup.waiting, 1);
        assert_eq!(lead.rollup.children, 2);
        assert!(lead.expanded);
    }

    #[test]
    fn a_running_worker_makes_its_lead_live_and_stays_folded() {
        let hosts = vec![host(
            "mini",
            vec![
                recent("lead", Status::Idle, NOW - 30 * 86_400),
                worker("w1", Some("lead"), Status::Live, NOW - 30 * 86_400),
            ],
        )];
        let rows = pick(&hosts, &mut Order::default());
        assert_eq!(
            shape(&hosts, &rows),
            vec!["# mini online", "mini/lead@0", "> mini 0 0"]
        );
        let Row::Thread(lead) = &rows[1] else {
            panic!("lead row")
        };
        assert_eq!(lead.rollup.running, 1);
        assert!(!lead.expanded);
        // The user's fold choice for that host opens it, on that host only.
        let mut fold = FoldState::default();
        fold.toggle((scope("/work/ox"), "lead".into()), false);
        let folds = HashMap::from([("mini".to_owned(), fold)]);
        let rows = build(
            &hosts,
            &mut Order::default(),
            &folds,
            NOW_MS,
            Limits::default(),
        );
        assert_eq!(
            shape(&hosts, &rows),
            vec!["# mini online", "mini/lead@0", "mini/w1@1", "> mini 0 0"]
        );
    }

    #[test]
    fn a_detached_worker_is_listed_only_when_it_needs_you() {
        let hosts = vec![host(
            "mini",
            vec![
                worker("waiting", Some("gone"), Status::NeedsApproval, NOW),
                worker("running", Some("gone"), Status::Live, NOW),
                worker("idle", None, Status::Idle, NOW),
                recent("lead", Status::Idle, NOW - 60),
            ],
        )];
        let rows = pick(&hosts, &mut Order::default());
        assert_eq!(
            shape(&hosts, &rows),
            vec![
                "! 1",
                "mini/waiting@0 band",
                "# mini online",
                "mini/lead@0",
                "> mini 0 2",
            ]
        );
        let Row::Thread(waiting) = &rows[1] else {
            panic!("worker row")
        };
        assert_eq!(waiting.parent_label.as_deref(), Some("Lead in ox"));
    }

    #[test]
    fn needs_you_and_live_rows_keep_their_place_while_sessions_update() {
        let mut order = Order::default();
        let before = vec![host(
            "mini",
            vec![
                recent("a", Status::Live, NOW - 30),
                recent("b", Status::Live, NOW - 20),
                recent("c", Status::Live, NOW - 10),
            ],
        )];
        // First seen newest first.
        assert_eq!(
            shape(&before, &pick(&before, &mut order))[1..4],
            ["mini/c@0", "mini/b@0", "mini/a@0"]
        );
        // `a` streams an update and becomes the newest; nothing moves.
        let after = vec![host(
            "mini",
            vec![
                recent("a", Status::Live, NOW),
                recent("b", Status::Live, NOW - 20),
                recent("c", Status::Live, NOW - 10),
            ],
        )];
        assert_eq!(
            shape(&after, &pick(&after, &mut order))[1..4],
            ["mini/c@0", "mini/b@0", "mini/a@0"]
        );
        // `b` asks for approval: only it moves, to the band.
        let waiting = vec![host(
            "mini",
            vec![
                recent("a", Status::Live, NOW),
                recent("b", Status::NeedsApproval, NOW + 1),
                recent("c", Status::Live, NOW - 10),
            ],
        )];
        assert_eq!(
            shape(&waiting, &pick(&waiting, &mut order)),
            vec![
                "! 1",
                "mini/b@0 band",
                "# mini online",
                "mini/c@0",
                "mini/a@0",
                "> mini 0 0",
            ]
        );
    }

    #[test]
    fn saved_rows_are_replaced_by_the_live_snapshot_without_reordering() {
        let s = scope("/work/ox");
        let saved_view = |id: &str, status: &str, updated_at: i64| {
            (
                s.clone(),
                SessionView {
                    id: id.into(),
                    title: format!("Thread {id}"),
                    parent: None,
                    status: status.into(),
                    updated_at,
                    capabilities: Vec::new(),
                    detail: Value::Null,
                },
            )
        };
        let saved = saved_rows(&[
            saved_view("a", "running", NOW - 100),
            saved_view("b", "idle", NOW - 50),
        ]);
        // A saved copy never claims anything is running.
        assert!(
            saved
                .iter()
                .all(|row| row.status == Status::Idle && !row.live)
        );
        let mut order = Order::default();
        let offline = vec![HostInput {
            connection: Connection::Offline,
            saved_at: Some(NOW_MS - 3 * 3_600_000),
            ..host("yoga", saved.clone())
        }];
        assert_eq!(
            shape(&offline, &pick(&offline, &mut order)),
            vec![
                "# yoga offline · saved 3h ago",
                "yoga/b@0",
                "yoga/a@0",
                "> yoga 0 0",
            ]
        );
        // The live snapshot arrives: both are now live and keep the order
        // the saved copy gave them, though `a` is now the newest.
        let live = merged_rows(
            vec![
                recent("a", Status::Live, NOW),
                recent("b", Status::Live, NOW - 50),
            ],
            saved,
        );
        let online = vec![host("yoga", live)];
        let rows = pick(&online, &mut order);
        assert_eq!(
            shape(&online, &rows),
            vec!["# yoga online", "yoga/b@0", "yoga/a@0", "> yoga 0 0"]
        );
        let Row::Thread(row) = &rows[1] else {
            panic!("thread row")
        };
        assert!(row.recent.live);
    }

    #[test]
    fn an_outdated_host_stays_listed_with_its_counts() {
        let hosts = vec![
            host("mini", vec![recent("x", Status::Live, NOW)]),
            HostInput {
                connection: Connection::Outdated,
                latency_ms: Some(80),
                counts: Some(ActivityCounts {
                    approvals: 1,
                    running: 2,
                }),
                note: Some("Update OX on the host to list sessions across projects.".into()),
                ..host("old", Vec::new())
            },
        ];
        let rows = pick(&hosts, &mut Order::default());
        assert_eq!(
            shape(&hosts, &rows),
            vec![
                "# mini online",
                "mini/x@0",
                "> mini 0 0",
                "# old needs an update · 80 ms · 2 running · 1 need you",
                "- old Update OX on the host to list sessions across projects.",
            ]
        );
    }

    #[test]
    fn forgetting_a_host_starts_its_order_afresh() {
        let mut order = Order::default();
        let first = vec![host(
            "h",
            vec![
                recent("a", Status::Live, NOW - 10),
                recent("b", Status::Live, NOW),
            ],
        )];
        assert_eq!(
            shape(&first, &pick(&first, &mut order))[1..3],
            ["h/b@0", "h/a@0"]
        );
        order.forget_host("h");
        let again = vec![host(
            "h",
            vec![
                recent("a", Status::Live, NOW),
                recent("b", Status::Live, NOW - 10),
            ],
        )];
        assert_eq!(
            shape(&again, &pick(&again, &mut order))[1..3],
            ["h/a@0", "h/b@0"]
        );
    }

    #[test]
    fn no_hosts_shows_the_empty_row() {
        assert_eq!(pick(&[], &mut Order::default()), vec![Row::Empty]);
    }

    #[test]
    fn status_lines_name_the_connection() {
        assert_eq!(
            host_status(Connection::Online, Some(79), None, None),
            "online · 79 ms"
        );
        assert_eq!(
            host_status(Connection::Offline, Some(79), Some(3 * 3600), None),
            "offline · saved 3h ago"
        );
        assert_eq!(
            host_status(Connection::Connecting, None, Some(30), None),
            "connecting… · saved just now"
        );
        assert_eq!(short_ago(-5), "just now");
        assert_eq!(short_ago(12 * 60), "12m ago");
        assert_eq!(short_ago(2 * 86_400 + 5), "2d ago");
        assert_eq!(left_out(0, 0), None);
        assert_eq!(left_out(4, 1).as_deref(), Some("4 older · 1 other worker"));
        assert_eq!(left_out(0, 2).as_deref(), Some("2 other workers"));
    }

    #[test]
    fn home_scene_is_opt_in_and_preserves_other_devices_choices() {
        let mut prefs = Preferences::parse(r#"{"scope":"all","idle_rows":7,"future":"keep"}"#);
        assert!(!prefs.scene());
        prefs.toggle_scene();
        let encoded = prefs.encode();
        let saved: Value = serde_json::from_str(&encoded).unwrap();
        assert_eq!(saved["idle_rows"], 7);
        assert_eq!(saved["scope"], "all");
        assert_eq!(saved["future"], "keep");
        let mut restored = Preferences::parse(&encoded);
        assert!(restored.scene());
        restored.toggle_scene();
        assert!(!Preferences::parse(&restored.encode()).scene());

        let mut unknown = Preferences::parse(r#"{"home_scene":"seasonal"}"#);
        assert!(!unknown.scene());
        unknown.set_scope(ScopeChoice::All);
        let json: Value = serde_json::from_str(&unknown.encode()).unwrap();
        assert_eq!(json["home_scene"], "seasonal");
    }

    #[test]
    fn preferences_round_trip_and_keep_unknown_fields() {
        let mut prefs = Preferences::parse("");
        assert_eq!(prefs, Preferences::default());
        assert_eq!(prefs.scope(), ScopeChoice::Host);
        assert!(prefs.includes("any"));
        prefs.set_scope(ScopeChoice::All);
        prefs.set_included("yoga", false);
        prefs.set_idle_window(7 * 86_400);
        prefs.set_idle_rows(10);
        let again = Preferences::parse(&prefs.encode());
        assert_eq!(again, prefs);
        assert!(!again.includes("yoga"));
        assert!(again.includes("newly-paired"));
        let mut back = again.clone();
        back.set_included("yoga", true);
        assert!(back.excluded().is_empty());

        let newer = r#"{"scope":"all","idle_window_secs":3600,"idle_rows":0,"excluded":["a",7,""],"pinned_hosts":["b"]}"#;
        let read = Preferences::parse(newer);
        assert_eq!(read.scope(), ScopeChoice::All);
        assert_eq!(read.limits().idle_window_secs, 3600);
        assert_eq!(read.limits().idle_per_host, 0);
        assert_eq!(read.excluded(), &BTreeSet::from(["a".to_owned()]));
        let written: Value = serde_json::from_str(&read.encode()).unwrap();
        assert_eq!(written["pinned_hosts"], serde_json::json!(["b"]));
    }

    #[test]
    fn damaged_or_unknown_preferences_fall_back_one_by_one() {
        for text in ["not json", "[]", "null", "\"all\""] {
            assert_eq!(Preferences::parse(text), Preferences::default());
        }
        let read =
            Preferences::parse(r#"{"scope":"everything","idle_window_secs":5,"idle_rows":4}"#);
        assert_eq!(read.scope(), ScopeChoice::Host);
        assert_eq!(read.limits(), Limits::default());
        assert!(!offered(1));
        assert!(offered(2));
    }

    #[test]
    fn a_newer_releases_values_survive_an_edit_of_another_field() {
        let newer =
            r#"{"scope":"pinned","idle_window_secs":1800,"idle_rows":7,"excluded":["a",7]}"#;
        let mut read = Preferences::parse(newer);
        // Read as the nearest value this release offers.
        assert_eq!(read.scope(), ScopeChoice::Host);
        assert_eq!(read.limits(), Limits::default());
        read.set_included("b", false);
        let written: Value = serde_json::from_str(&read.encode()).unwrap();
        assert_eq!(written["scope"], "pinned");
        assert_eq!(written["idle_window_secs"], 1800);
        assert_eq!(written["idle_rows"], 7);
        assert_eq!(written["excluded"], serde_json::json!(["a", "b"]));
        // A field changed here is written as chosen.
        read.set_idle_window(3600);
        read.set_scope(ScopeChoice::All);
        let written: Value = serde_json::from_str(&read.encode()).unwrap();
        assert_eq!(written["scope"], "all");
        assert_eq!(written["idle_window_secs"], 3600);
        assert_eq!(written["idle_rows"], 7);
        // And read back as such by this release.
        let again = Preferences::parse(&read.encode());
        assert_eq!(again.scope(), ScopeChoice::All);
        assert_eq!(again.limits().idle_window_secs, 3600);
    }

    #[test]
    fn a_saved_all_hosts_scope_waits_for_the_host_list() {
        // Not read yet: All hosts keeps its overview, the host scope its Home.
        assert!(shows_overview(ScopeChoice::All, None));
        assert!(scope_offered(ScopeChoice::All, None));
        assert!(!shows_overview(ScopeChoice::Host, None));
        assert!(!scope_offered(ScopeChoice::Host, None));
        // Read: two hosts offer it, one does not, whatever was saved.
        assert!(shows_overview(ScopeChoice::All, Some(2)));
        assert!(!shows_overview(ScopeChoice::All, Some(1)));
        assert!(scope_offered(ScopeChoice::Host, Some(3)));
        assert!(!shows_overview(ScopeChoice::Host, Some(3)));
    }

    #[test]
    fn host_groups_keep_their_order_whichever_host_is_current() {
        let named = |pairing: &str, name: &str, id: &str| HostInput {
            order_name: name.into(),
            ..host(pairing, vec![recent(id, Status::NeedsApproval, NOW)])
        };
        // The caller lists the current host first; B is current here.
        let mut b_current = vec![
            named("p-b", "beta", "x"),
            named("p-a", "Alpha", "y"),
            named("p-c", "alpha", "z"),
        ];
        let mut a_current = vec![
            named("p-a", "Alpha", "y"),
            named("p-b", "beta", "x"),
            named("p-c", "alpha", "z"),
        ];
        order_hosts(&mut b_current);
        order_hosts(&mut a_current);
        assert_eq!(b_current, a_current);
        let pairings: Vec<_> = a_current.iter().map(|h| h.pairing.as_str()).collect();
        assert_eq!(pairings, ["p-a", "p-c", "p-b"]);
        let mut order = Order::default();
        let first = shape(&b_current, &pick(&b_current, &mut order));
        let second = shape(&a_current, &pick(&a_current, &mut order));
        assert_eq!(first, second);
        assert_eq!(
            first[..4],
            ["! 3", "p-a/y@0 band", "p-c/z@0 band", "p-b/x@0 band"]
        );
    }

    fn view(id: &str, status: &str, updated_at: i64) -> (Scope, SessionView) {
        (
            scope("/work/ox"),
            SessionView {
                id: id.into(),
                title: format!("Thread {id}"),
                parent: None,
                status: status.into(),
                updated_at,
                capabilities: Vec::new(),
                detail: Value::Null,
            },
        )
    }

    fn snapshot(sessions: &mut HostSessions, rows: Vec<(Scope, SessionView)>, waiting: &[&str]) {
        sessions.apply(LiveCatalogEvent::Reset);
        sessions.apply(LiveCatalogEvent::Waiting(
            scope("/work/ox"),
            waiting.iter().map(|id| (*id).to_owned()).collect(),
        ));
        sessions.apply(LiveCatalogEvent::Replace(
            scope("/work/ox"),
            rows.into_iter().map(|(_, row)| row).collect(),
        ));
    }

    fn states(rows: &[Recent]) -> Vec<(String, Status)> {
        let mut out: Vec<_> = rows.iter().map(|r| (r.id.clone(), r.status)).collect();
        out.sort_by(|a, b| a.0.cmp(&b.0));
        out
    }

    #[test]
    fn a_paused_host_keeps_its_state_until_the_next_snapshot() {
        let mut sessions = HostSessions::default();
        sessions.seed_saved(NOW_MS - 3_600_000, vec![view("old", "idle", NOW - 3600)]);
        // Never live: the saved copy, without state, labelled saved.
        let (rows, saved_at) = sessions.rows(Connection::Connecting);
        assert_eq!(states(&rows), [("old".into(), Status::Idle)]);
        assert_eq!(saved_at, Some(NOW_MS - 3_600_000));

        snapshot(
            &mut sessions,
            vec![view("ask", "idle", NOW), view("run", "running", NOW)],
            &["ask"],
        );
        // A snapshot is not drawn until every event read so far is applied.
        assert_eq!(states(&sessions.rows(Connection::Online).0).len(), 1);
        sessions.settle();
        let live = vec![
            ("ask".to_owned(), Status::NeedsApproval),
            ("old".to_owned(), Status::Idle),
            ("run".to_owned(), Status::Live),
        ];
        assert_eq!(states(&sessions.rows(Connection::Online).0), live);

        // The overview leaves the screen and comes back: same states while
        // the new watch connects, and while its snapshot is being read.
        sessions.pause(NOW_MS);
        let (rows, saved_at) = sessions.rows(Connection::Connecting);
        assert_eq!(states(&rows), live);
        assert_eq!(saved_at, None);
        snapshot(&mut sessions, vec![view("ask", "idle", NOW)], &[]);
        assert_eq!(states(&sessions.rows(Connection::Online).0), live);
        sessions.settle();
        assert_eq!(
            states(&sessions.rows(Connection::Online).0),
            [
                ("ask".to_owned(), Status::Idle),
                ("old".to_owned(), Status::Idle),
                ("run".to_owned(), Status::Idle),
            ]
        );

        // Known unreachable: the saved copy only, without state.
        let (rows, saved_at) = sessions.rows(Connection::Offline);
        assert!(rows.iter().all(|row| row.status == Status::Idle));
        assert_eq!(saved_at, Some(NOW_MS));
        sessions.lose(NOW_MS + 1);
        let (rows, saved_at) = sessions.rows(Connection::Connecting);
        assert!(rows.iter().all(|row| row.status == Status::Idle));
        assert_eq!(saved_at, Some(NOW_MS + 1));
    }

    #[test]
    fn the_host_just_left_keeps_its_list() {
        let mut live = LiveSessions::default();
        live.apply(LiveCatalogEvent::Waiting(
            scope("/work/ox"),
            ["ask".to_owned()].into(),
        ));
        live.apply(LiveCatalogEvent::Replace(
            scope("/work/ox"),
            vec![view("ask", "idle", NOW).1],
        ));
        let mut sessions = HostSessions::default();
        sessions.seed_departing(Some(live), Vec::new(), NOW_MS);
        // The launch copy read afterwards is older and does not replace it.
        sessions.seed_saved(
            NOW_MS - 86_400_000,
            vec![view("stale", "idle", NOW - 86_400)],
        );
        let (rows, _) = sessions.rows(Connection::Connecting);
        assert_eq!(states(&rows), [("ask".to_owned(), Status::NeedsApproval)]);
        let (rows, saved_at) = sessions.rows(Connection::Offline);
        assert_eq!(states(&rows), [("ask".to_owned(), Status::Idle)]);
        assert_eq!(saved_at, Some(NOW_MS));
    }

    #[test]
    fn a_partial_snapshot_never_replaces_the_list_shown() {
        let mut sessions = HostSessions::default();
        snapshot(
            &mut sessions,
            vec![view("ask", "idle", NOW), view("run", "running", NOW)],
            &["ask"],
        );
        sessions.settle();
        let shown = vec![
            ("ask".to_owned(), Status::NeedsApproval),
            ("run".to_owned(), Status::Live),
        ];
        sessions.pause(NOW_MS);
        // The resumed watch sends its snapshot; the frame has only reached
        // the reset and one scope's waiting set when the channel runs dry.
        sessions.apply(LiveCatalogEvent::Reset);
        sessions.apply(LiveCatalogEvent::Waiting(
            scope("/work/ox"),
            Default::default(),
        ));
        assert_eq!(states(&sessions.rows(Connection::Online).0), shown);
        // Leaving now keeps the whole list, not the partial one.
        sessions.pause(NOW_MS + 1);
        assert_eq!(states(&sessions.rows(Connection::Connecting).0), shown);
        // A later full snapshot mid-stream is built aside the same way.
        snapshot(&mut sessions, vec![view("run", "running", NOW)], &[]);
        sessions.apply(LiveCatalogEvent::Reset);
        assert_eq!(states(&sessions.rows(Connection::Online).0), shown);
        sessions.apply(LiveCatalogEvent::Replace(
            scope("/work/ox"),
            vec![view("new", "running", NOW).1],
        ));
        sessions.settle();
        let (rows, _) = sessions.rows(Connection::Online);
        assert!(
            rows.iter()
                .any(|r| r.id == "new" && r.status == Status::Live)
        );
        assert!(!rows.iter().any(|r| r.status == Status::NeedsApproval));
    }

    #[test]
    fn an_archived_saved_row_stays_out_after_a_disconnect() {
        let mut sessions = HostSessions::default();
        sessions.seed_saved(
            NOW_MS - 60_000,
            vec![view("gone", "idle", NOW), view("kept", "idle", NOW)],
        );
        sessions.apply(LiveCatalogEvent::Reset);
        sessions.apply(LiveCatalogEvent::Archived(
            scope("/work/ox"),
            ["gone".to_owned()].into(),
        ));
        sessions.apply(LiveCatalogEvent::Replace(
            scope("/work/ox"),
            vec![view("kept", "idle", NOW).1],
        ));
        sessions.settle();
        // The watch drops: the archive is forgotten with the live list.
        sessions.lose(NOW_MS);
        let (rows, saved_at) = sessions.rows(Connection::Offline);
        assert_eq!(states(&rows), [("kept".to_owned(), Status::Idle)]);
        assert_eq!(saved_at, Some(NOW_MS));
    }

    #[test]
    fn the_host_just_left_keeps_its_history_beside_its_live_list() {
        let mut live = LiveSessions::default();
        live.apply(LiveCatalogEvent::Archived(
            scope("/work/ox"),
            ["archived".to_owned()].into(),
        ));
        live.apply(LiveCatalogEvent::Waiting(
            scope("/work/ox"),
            ["both".to_owned()].into(),
        ));
        live.apply(LiveCatalogEvent::Replace(
            scope("/work/ox"),
            vec![view("both", "idle", NOW).1],
        ));
        let history = vec![
            view("history", "idle", NOW - 600),
            view("both", "idle", NOW - 900),
            view("archived", "idle", NOW - 300),
        ];
        let mut sessions = HostSessions::default();
        sessions.seed_departing(Some(live), history, NOW_MS);
        // An older launch copy read afterwards changes nothing.
        sessions.seed_saved(NOW_MS - 86_400_000, vec![view("old", "idle", NOW)]);
        let expected = [
            ("both".to_owned(), Status::NeedsApproval),
            ("history".to_owned(), Status::Idle),
        ];
        let (rows, _) = sessions.rows(Connection::Connecting);
        assert_eq!(states(&rows), expected);
        // Once its list is lost, the saved copy keeps the history row and
        // the live row once each, and the archived row stays out.
        sessions.lose(NOW_MS + 1);
        let (rows, saved_at) = sessions.rows(Connection::Offline);
        assert_eq!(
            states(&rows),
            [
                ("both".to_owned(), Status::Idle),
                ("history".to_owned(), Status::Idle),
            ]
        );
        assert_eq!(saved_at, Some(NOW_MS + 1));

        // A host whose list was not ready keeps the history it had.
        let mut sessions = HostSessions::default();
        sessions.seed_departing(None, vec![view("history", "idle", NOW - 600)], NOW_MS);
        let (rows, saved_at) = sessions.rows(Connection::Connecting);
        assert_eq!(states(&rows), [("history".to_owned(), Status::Idle)]);
        assert_eq!(saved_at, Some(NOW_MS));
    }

    #[test]
    fn a_saved_row_the_host_archived_is_left_out() {
        let mut sessions = HostSessions::default();
        sessions.seed_saved(
            NOW_MS,
            vec![view("gone", "idle", NOW), view("kept", "idle", NOW)],
        );
        sessions.apply(LiveCatalogEvent::Reset);
        sessions.apply(LiveCatalogEvent::Archived(
            scope("/work/ox"),
            ["gone".to_owned()].into(),
        ));
        sessions.apply(LiveCatalogEvent::Replace(scope("/work/ox"), Vec::new()));
        sessions.settle();
        let (rows, _) = sessions.rows(Connection::Online);
        assert_eq!(states(&rows), [("kept".to_owned(), Status::Idle)]);
    }

    #[test]
    fn draft_approvals_are_counted_and_listed_in_the_band() {
        let mut sessions = HostSessions::default();
        sessions.apply(LiveCatalogEvent::Reset);
        sessions.apply(LiveCatalogEvent::DraftWaiting(scope("/work/ox"), true));
        sessions.apply(LiveCatalogEvent::DraftWaiting(scope("/srv"), true));
        sessions.settle();
        assert_eq!(sessions.drafts(Connection::Online), 2);
        assert_eq!(sessions.drafts(Connection::Offline), 0);
        let hosts = vec![
            HostInput {
                drafts: 1,
                ..host("a", vec![recent("ask", Status::NeedsApproval, NOW)])
            },
            HostInput {
                drafts: sessions.drafts(Connection::Online),
                ..host("b", Vec::new())
            },
        ];
        let rows = pick(&hosts, &mut Order::default());
        assert_eq!(
            shape(&hosts, &rows),
            vec![
                "! 4",
                "? a 1",
                "a/ask@0 band",
                "? b 2",
                "# a online",
                "> a 0 0",
                "# b online",
            ]
        );
        assert_eq!(rows[3].key(&hosts), RowKey::Drafts("b".into()));
        assert_eq!(drafts_label(1), "Approval waiting on a new thread");
        assert_eq!(drafts_label(2), "2 approvals waiting on new threads");
    }
}
