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
    host_status::counted,
    live_sessions::LiveSessions,
    session_tree::{self, FoldState, TreeInput},
};
use ox_desk_core::{
    host_protocol::{Project, Scope, SessionView},
    live_catalog::{ActivityCounts, LiveCatalogEvent},
    overview::{self, Limits, State},
};
use serde_json::{Map, Value};
use std::collections::{BTreeSet, HashMap, HashSet};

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
    mission_control: bool,
    limits: Limits,
    /// Pairings left out of the overview. Storing the exclusions means a
    /// newly paired host is included.
    excluded: BTreeSet<String>,
    /// The operator's order for their hosts, by pairing. Every list of
    /// paired hosts on this phone passes through it
    /// (`ox_desk_core::overview::order`). Empty until a host is moved.
    order: Vec<String>,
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
            && self.limits == other.limits
            && self.excluded == other.excluded
            && self.order == other.order
            && self.scene == other.scene
            && self.mission_control == other.mission_control
            && self.extra == other.extra
    }
}

const SCOPE: &str = "scope";
const IDLE_WINDOW: &str = "idle_window_secs";
const IDLE_ROWS: &str = "idle_rows";
const EXCLUDED: &str = "excluded";
const ORDER: &str = "order";
const SCENE: &str = "home_scene";
const MISSION_CONTROL: &str = "mission_control";

/// Non-empty strings from a stored array, in their stored order.
fn strings(value: Option<&Value>) -> impl Iterator<Item = String> + '_ {
    value
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|item| match item {
            Value::String(text) if !text.is_empty() => Some(text.clone()),
            _ => None,
        })
}

impl Preferences {
    /// Read the stored value. Anything missing, malformed or unknown falls
    /// back to its default on its own.
    pub(crate) fn parse(text: &str) -> Self {
        let Ok(Value::Object(mut map)) = serde_json::from_str::<Value>(text) else {
            return Self::default();
        };
        let mut raw = Map::new();
        for key in [
            SCOPE,
            IDLE_WINDOW,
            IDLE_ROWS,
            EXCLUDED,
            ORDER,
            SCENE,
            MISSION_CONTROL,
        ] {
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
        let excluded = strings(raw.get(EXCLUDED)).collect();
        let mut order: Vec<String> = Vec::new();
        for pairing in strings(raw.get(ORDER)) {
            if !order.contains(&pairing) {
                order.push(pairing);
            }
        }
        Self {
            scope,
            limits: Limits::from_persisted(window, rows),
            excluded,
            order,
            extra: map,
            scene: raw.get(SCENE).and_then(Value::as_bool).unwrap_or_default(),
            mission_control: raw
                .get(MISSION_CONTROL)
                .and_then(Value::as_bool)
                .unwrap_or_default(),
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
        put(IDLE_WINDOW, self.limits.idle_window_secs.into());
        put(IDLE_ROWS, (self.limits.idle_per_host as u64).into());
        put(SCENE, self.scene.into());
        if self.edited.contains(MISSION_CONTROL)
            || self.raw.contains_key(MISSION_CONTROL)
            || self.mission_control
        {
            put(MISSION_CONTROL, self.mission_control.into());
        }
        put(
            EXCLUDED,
            Value::Array(self.excluded.iter().cloned().map(Value::String).collect()),
        );
        // No order is saved until the operator moves a host, so a phone that
        // never chose one keeps following names as hosts are paired.
        if self.edited.contains(ORDER) || self.raw.contains_key(ORDER) {
            put(
                ORDER,
                Value::Array(self.order.iter().cloned().map(Value::String).collect()),
            );
        }
        Value::Object(map).to_string()
    }

    pub(crate) fn scope(&self) -> ScopeChoice {
        self.scope
    }

    pub(crate) fn scene(&self) -> bool {
        self.scene
    }

    pub(crate) fn toggle_scene(&mut self) {
        self.scene = !self.scene;
        self.edited.insert(SCENE);
    }

    #[cfg_attr(
        not(any(target_os = "ios", target_os = "android", test)),
        allow(dead_code)
    )]
    pub(crate) fn mission_control(&self) -> bool {
        self.mission_control
    }

    #[cfg_attr(
        not(any(target_os = "ios", target_os = "android", test)),
        allow(dead_code)
    )]
    pub(crate) fn set_mission_control(&mut self, enabled: bool) {
        self.mission_control = enabled;
        self.edited.insert(MISSION_CONTROL);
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

    /// The saved host order, by pairing. Empty when none was chosen.
    #[cfg(test)]
    pub(crate) fn order(&self) -> &[String] {
        &self.order
    }

    /// Move one host a place up or down among `shown`, the pairings as the
    /// screen lists them now, and keep the result as the saved order.
    pub(crate) fn move_host(&mut self, shown: &[String], pairing: &str, up: bool) {
        let order = overview::order::moved(shown, pairing, up);
        if order != self.order {
            self.order = order;
            self.edited.insert(ORDER);
        }
    }

    /// `items` in the saved host order. Hosts it does not name keep the
    /// caller's order after the named ones.
    pub(crate) fn arrange<T>(&self, items: Vec<T>, pairing: impl Fn(&T) -> &str) -> Vec<T> {
        overview::order::apply(items, &self.order, pairing)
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

/// Sort hosts by name, ignoring case, then by pairing: the order every list
/// of paired hosts starts from. `key` gives a host's name and pairing; the
/// name must not depend on which host is current.
pub(crate) fn by_name<T>(hosts: &mut [T], key: impl Fn(&T) -> (&str, &str)) {
    hosts.sort_by(|a, b| {
        let (a_name, a_pairing) = key(a);
        let (b_name, b_pairing) = key(b);
        a_name
            .to_lowercase()
            .cmp(&b_name.to_lowercase())
            .then_with(|| a_name.cmp(b_name))
            .then_with(|| a_pairing.cmp(b_pairing))
    });
}

/// Hosts in the operator's order: the saved order first, then the hosts it
/// does not name (paired since, or before any was chosen) by name and
/// pairing. Every list of paired hosts on this phone uses it, so Home's
/// overview, Hosts and Settings agree, whichever host is current.
pub(crate) fn arranged<T>(
    mut hosts: Vec<T>,
    prefs: &Preferences,
    key: impl Fn(&T) -> (&str, &str),
) -> Vec<T> {
    by_name(&mut hosts, &key);
    prefs.arrange(hosts, |host| key(host).1)
}

/// Put the overview's hosts in the operator's order. Which host is current
/// does not move any group or band row.
pub(crate) fn order_hosts(hosts: Vec<HostInput>, prefs: &Preferences) -> Vec<HostInput> {
    arranged(hosts, prefs, |host| {
        (host.order_name.as_str(), host.pairing.as_str())
    })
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

    #[cfg_attr(not(any(target_os = "ios", target_os = "android")), allow(dead_code))]
    pub(crate) fn live(&self) -> Option<&LiveSessions> {
        self.live.as_ref()
    }

    #[cfg_attr(not(any(target_os = "ios", target_os = "android")), allow(dead_code))]
    pub(crate) fn saved_history(&self) -> &[(Scope, SessionView)] {
        self.saved.as_ref().map_or(&[], |(_, rows)| rows.as_slice())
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

    /// What needed the user when this list was last live. A saved copy does
    /// not say.
    #[cfg_attr(not(any(target_os = "ios", target_os = "android")), allow(dead_code))]
    pub(crate) fn waiting(&self) -> Option<usize> {
        self.live.as_ref().map(LiveSessions::waiting_count)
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
    /// Families explicitly opened on each host. Never part of saved preferences.
    expanded: HashMap<String, HashSet<(Scope, String)>>,
    /// Host disclosures are independent of individual worker families.
    other_workers: HashSet<String>,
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

    pub(crate) fn toggle_workers(&mut self, pairing: &str, key: (Scope, String)) {
        let open = self.expanded.entry(pairing.to_owned()).or_default();
        if !open.remove(&key) {
            open.insert(key);
        } else if open.is_empty() {
            self.expanded.remove(pairing);
        }
    }

    pub(crate) fn toggle_other_workers(&mut self, pairing: &str) {
        if !self.other_workers.remove(pairing) {
            self.other_workers.insert(pairing.to_owned());
        }
    }

    pub(crate) fn shows_other_workers(&self, pairing: &str) -> bool {
        self.other_workers.contains(pairing)
    }

    /// A host left the overview: its rows start afresh if it comes back.
    pub(crate) fn forget_host(&mut self, pairing: &str) {
        self.seen.retain(|(host, _, _), _| host != pairing);
        self.other_workers.remove(pairing);
        self.expanded.remove(pairing);
    }
}

/// The identity of one overview row. Every key names its host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum RowKey {
    NeedsYou,
    Drafts(String),
    Empty,
    Search,
    OtherWorkers(String),
    /// A host's card header.
    Host(String),
    /// A host with nothing listed, on one line.
    Line(String),
    Thread(String, Scope, String),
    /// A worker under an expanded lead can also have a shortcut in NEEDS YOU.
    Child(String, Scope, String),
}

/// Where a row sits in the card drawn around its group: the band, or one
/// host. Rows of one card are drawn as segments of one bordered surface.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Edges {
    /// The card's first row: it draws the top border and corners.
    pub top: bool,
    /// The card's last row: it draws the bottom border and corners.
    pub bottom: bool,
}

/// One conversation row: a lead in its host's card, or in the NEEDS YOU
/// band a waiting lead or the waiting worker itself. Opening a lead reveals
/// its workers directly below it without changing the host’s idle limit.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ThreadRow {
    pub host: usize,
    pub recent: Recent,
    /// Zero for leads, otherwise the depth in the recorded family.
    pub depth: usize,
    /// The state the row shows: its own, or for a lead in a host's card,
    /// its workers' rolled up with it (a live worker shows the lead LIVE).
    pub status: Status,
    /// The lead has been opened in place.
    pub expanded: bool,
    /// Drawn inside its family, as distinct from a shortcut in NEEDS YOU.
    pub nested: bool,
    /// How many workers are behind a lead.
    pub workers: usize,
    /// The row is in the NEEDS YOU band, which names its host.
    pub band: bool,
    /// A waiting worker's recorded lead (its direct parent), by title.
    pub lead: Option<String>,
    /// Who a lead-less worker belongs to.
    pub parent_label: Option<String>,
    pub edges: Edges,
}

/// What tapping a host's one-line row does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LineAction {
    /// Open that host's own Home.
    OpenHome,
    /// Show or hide why the host lists nothing, in place.
    ToggleNote,
    /// Nothing: the host cannot be reached.
    None,
}

/// The two counts have different targets. Older threads live on the
/// host's Home, while other workers open in place.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Counts {
    pub older: usize,
    pub other_workers: usize,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Row {
    /// `NEEDS YOU · n`.
    NeedsYou(usize),
    /// Approvals waiting on threads not started yet, on one host.
    Drafts {
        host: usize,
        count: usize,
        edges: Edges,
    },
    /// No host is included.
    Empty,
    /// The first line of a search: how far it reaches, and how many threads
    /// it found.
    Search(usize),
    /// In a search, the heading over a host's workers whose lead is not
    /// listed there.
    OtherWorkers {
        host: usize,
        count: usize,
        waiting: usize,
        edges: Edges,
    },
    /// The header of a host's card: its name and connection, and what the
    /// overview left out. Tapping it opens that host's Home.
    Host {
        host: usize,
        status: String,
        counts: Counts,
    },
    /// A host with nothing listed (quiet, offline without saved rows, or too
    /// old to list its sessions), on one line.
    Line {
        host: usize,
        status: String,
        counts: Counts,
        /// Why the host lists nothing, shown when the line is tapped.
        note: Option<String>,
        action: LineAction,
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
            Self::Search(_) => RowKey::Search,
            Self::OtherWorkers { host, .. } => RowKey::OtherWorkers(pairing(host)),
            Self::Host { host, .. } => RowKey::Host(pairing(host)),
            // An otherwise empty host turns into a card when revealed.
            // Keep the header anchored while its worker rows come and go.
            Self::Line { host, counts, .. } if counts.other_workers > 0 => {
                RowKey::Host(pairing(host))
            }
            Self::Line { host, .. } => RowKey::Line(pairing(host)),
            Self::Thread(row) if row.nested => RowKey::Child(
                pairing(&row.host),
                row.recent.scope.clone(),
                row.recent.id.clone(),
            ),
            Self::Thread(row) => RowKey::Thread(
                pairing(&row.host),
                row.recent.scope.clone(),
                row.recent.id.clone(),
            ),
        }
    }
}

/// One row the overview can list for a host, as the selector sees it.
///
/// A lead is one item, in its host's card, with the state of its family
/// apart from waiting workers. Each waiting worker is an item of its own,
/// listed in NEEDS YOU, so its lead keeps its place in the card. A lead
/// that waits itself is listed in NEEDS YOU and not in its card.
struct Item {
    row: ThreadRow,
    children: Vec<ThreadRow>,
    state: State,
    updated_at: i64,
    detached: bool,
}

/// A host's rows as the session tree reads them.
fn tree_inputs(rows: &[Recent], matched: impl Fn(&Recent) -> bool) -> Vec<TreeInput<usize>> {
    rows.iter()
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
            matched: matched(row),
        })
        .collect()
}

/// One host's items, in the order the phone first saw each of them, so a
/// row moves only when its state changes.
fn items(host: usize, input: &HostInput, order: &mut Order) -> Vec<Item> {
    let inputs = tree_inputs(&input.rows, |_| true);
    // Normally the tree only needs to reveal paths to waiting workers. For an
    // explicit disclosure request all paths, keeping just the opened families.
    let reveal = order.expanded.contains_key(&input.pairing);
    let (tree, _) = session_tree::build_tree(
        inputs,
        crate::catalog_rows::Sort::Recent,
        reveal,
        &FoldState::default(),
    );
    let mut items: Vec<(u64, Item)> = Vec::new();
    // The titles of the open chain above the current node, by depth.
    let mut chain: Vec<&str> = Vec::new();
    let mut open_root: Option<usize> = None;
    for node in tree {
        let recent = &input.rows[node.item];
        chain.truncate(node.depth);
        let lead = chain.last().copied();
        chain.push(&recent.title);
        let waiting = recent.status == Status::NeedsApproval;
        if node.depth == 0 {
            open_root = (node.rollup.children > 0
                && order
                    .expanded
                    .get(&input.pairing)
                    .is_some_and(|keys| keys.contains(&node.key)))
            .then_some(items.len());
        } else {
            if let Some(root) = open_root {
                let family = &mut items[root].1;
                family.children.push(ThreadRow {
                    host,
                    recent: recent.clone(),
                    depth: node.depth,
                    status: recent.status,
                    workers: 0,
                    expanded: false,
                    nested: true,
                    band: false,
                    lead: lead.map(str::to_owned),
                    parent_label: None,
                    edges: Edges::default(),
                });
                // A family already in NEEDS YOU shows its waiting children
                // directly. Don't also list them as separate shortcuts.
                if family.state == State::NeedsYou {
                    if waiting {
                        // Remember first sight even if the shortcut is currently folded in.
                        order.rank(&input.pairing, &recent.scope, &recent.id);
                    }
                    continue;
                }
            }
            if !waiting {
                continue;
            }
        }
        let rank = order.rank(&input.pairing, &recent.scope, &recent.id);
        let state = if waiting {
            State::NeedsYou
        } else if recent.status == Status::Live || node.rollup.running > 0 {
            State::Live
        } else {
            State::Idle
        };
        let row = ThreadRow {
            host,
            depth: node.depth,
            status: match state {
                State::NeedsYou => Status::NeedsApproval,
                State::Live => Status::Live,
                State::Idle => Status::Idle,
            },
            workers: if node.depth == 0 {
                node.rollup.descendants.max(node.rollup.children)
            } else {
                0
            },
            expanded: node.depth == 0 && open_root.is_some(),
            nested: false,
            band: false,
            lead: lead.map(str::to_owned),
            parent_label: node.parent_label,
            edges: Edges::default(),
            recent: recent.clone(),
        };
        let detached = node.depth > 0 || row.recent.role.is_subordinate();
        items.push((
            rank,
            Item {
                row,
                children: Vec::new(),
                state,
                updated_at: node.rollup.latest_activity,
                detached,
            },
        ));
    }
    items.sort_by_key(|(rank, _)| *rank);
    items.into_iter().map(|(_, item)| item).collect()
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
            parts.push(counted(counts.approvals, "needs you", "need you"));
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

/// An idle row's age at its trailing edge: `now`, `12m`, `3h` or `2d`.
pub(crate) fn age(seconds: i64) -> String {
    match seconds.max(0) {
        s if s < 60 => "now".into(),
        s if s < 3600 => format!("{}m", s / 60),
        s if s < 86_400 => format!("{}h", s / 3600),
        s => format!("{}d", s / 86_400),
    }
}

/// The NEEDS YOU row for approvals on threads that are not started yet.
pub(crate) fn drafts_label(count: usize) -> String {
    match count {
        1 => "Approval waiting on a new thread".into(),
        count => format!("{count} approvals waiting on new threads"),
    }
}

/// What a host's header or line says the overview left out.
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

/// The trailing text of a host's card header, which opens that host's Home:
/// what was left out, then `›`.
pub(crate) fn header_trailing(left_out: Option<&str>) -> String {
    match left_out {
        Some(text) => format!("{text} ›"),
        None => "›".into(),
    }
}

/// What a screen reader says for a host's header or line.
pub(crate) fn host_accessibility(
    name: &str,
    status: &str,
    left_out: Option<&str>,
    action: LineAction,
    note_open: bool,
) -> String {
    let mut text = format!("{name}, {status}.");
    if let Some(left_out) = left_out {
        text.push_str(&format!(" Not listed here: {left_out}."));
    }
    text.push_str(match action {
        LineAction::OpenHome => " Opens Home on this host.",
        LineAction::ToggleNote if note_open => " Hides why it lists nothing.",
        LineAction::ToggleNote => " Shows why it lists nothing.",
        LineAction::None => "",
    });
    text
}

/// What a one-line host does when tapped. An old host explains itself. An
/// unreachable one still opens its Home, which shows what was saved there and
/// is where to reconnect.
pub(crate) fn line_action(connection: Connection, has_note: bool) -> LineAction {
    match connection {
        Connection::Outdated if has_note => LineAction::ToggleNote,
        Connection::Outdated => LineAction::None,
        Connection::Online | Connection::Connecting | Connection::Offline => LineAction::OpenHome,
    }
}

/// The second line of a NEEDS YOU row: the host, then for a waiting worker
/// its recorded lead (or, without one, who it belongs to), and for a lead
/// its project and folder.
pub(crate) fn band_detail(
    host: &str,
    lead: Option<&str>,
    parent_label: Option<&str>,
    place: &str,
) -> String {
    let context = match (lead, parent_label) {
        (Some(lead), _) => format!("under {lead}"),
        (None, Some(label)) => label.to_owned(),
        (None, None) => place.to_owned(),
    };
    if context.is_empty() {
        host.to_owned()
    } else {
        format!("{host} · {context}")
    }
}

/// The muted worker count after a lead's title in a host's card, when the
/// row has room for it: `room` is about how many characters fit beside the
/// cartridge and the trailing badge or age. The title keeps priority, so the
/// count is dropped once title and count no longer both fit.
pub(crate) fn worker_count(workers: usize, title: &str, room: usize) -> Option<String> {
    if workers == 0 {
        return None;
    }
    let label = match workers {
        1 => "1 worker".to_owned(),
        n => format!("{n} workers"),
    };
    // Two characters of gap between the title and the count.
    (title.chars().count() + 2 + label.chars().count() <= room).then_some(label)
}

/// About how many characters of the row's text size fit in `width` points:
/// an average proportional glyph is a little over half the text size.
pub(crate) fn characters_in(width: f32, text_size: f32) -> usize {
    if width <= 0. || text_size <= 0. {
        return 0;
    }
    (width / (text_size * 0.55)).floor() as usize
}

/// How many title characters a host-card thread row has beside its
/// cartridge and its trailing badge or age, at `text_size` in a viewport
/// `width` points wide. The trailing element is the one that must never be
/// clipped, so its room is reserved first and grows with the text size: the
/// pill's small monospaced label, dot and padding, or a short age.
pub(crate) fn row_room(width: f32, text_size: f32, badge: Option<&str>) -> usize {
    // Small monospaced text is about three quarters of the text size, and a
    // monospaced glyph about 0.62 of its size.
    let glyph = 0.75 * text_size * 0.62;
    let trailing = match badge {
        // Padding 16, dot 6, gap 6, border 2.
        Some(label) => 30. + glyph * label.chars().count() as f32,
        None => glyph * 3.,
    };
    // Page margins 32, card borders 2, row padding 24, cartridge and gap
    // 22, and the gaps around the count and the trailing element 16.
    let room = width - 32. - 2. - 24. - 22. - 16. - trailing;
    characters_in(room, text_size)
}

/// What a screen reader says for a thread row: the title, the state the row
/// shows, the hidden workers and, in the band, the second line.
pub(crate) fn thread_accessibility(
    title: &str,
    state: Option<&str>,
    workers: usize,
    detail: Option<&str>,
) -> String {
    let mut text = title.to_owned();
    if let Some(state) = state {
        text.push_str(&format!(", {}", state.to_lowercase()));
    }
    match workers {
        0 => {}
        1 => text.push_str(", 1 worker"),
        n => text.push_str(&format!(", {n} workers")),
    }
    if let Some(detail) = detail.filter(|detail| !detail.is_empty()) {
        text.push_str(&format!(", {detail}"));
    }
    text.push_str(". Opens the conversation.");
    text
}

/// Mark the first and last rows of one card.
fn close_card(rows: &mut [Row]) {
    let count = rows.len();
    for (index, row) in rows.iter_mut().enumerate() {
        let edges = Edges {
            top: index == 0,
            bottom: index + 1 == count,
        };
        match row {
            Row::Thread(row) => row.edges = edges,
            Row::Drafts { edges: at, .. } | Row::OtherWorkers { edges: at, .. } => *at = edges,
            _ => {}
        }
    }
}

/// The overview's rows, top to bottom.
///
/// `now_ms` is the phone's clock.
pub(crate) fn build(
    hosts: &[HostInput],
    order: &mut Order,
    now_ms: i64,
    limits: Limits,
) -> Vec<Row> {
    if hosts.is_empty() {
        return vec![Row::Empty];
    }
    let mut all: Vec<Vec<Option<Item>>> = Vec::with_capacity(hosts.len());
    let mut inputs = Vec::with_capacity(hosts.len());
    let mut workers = Vec::with_capacity(hosts.len());
    for (index, host) in hosts.iter().enumerate() {
        let items = items(index, host, order);
        // Use the same tree, identities and statuses that produced the
        // count. Waiting shortcuts already appear in NEEDS YOU. Live
        // families keep their first-seen order, then newest history first.
        let mut revealed = Vec::new();
        if order.shows_other_workers(&host.pairing) {
            revealed.extend(items.iter().enumerate().filter_map(|(key, item)| {
                (item.detached && item.state != State::NeedsYou).then_some(key)
            }));
            revealed.sort_by_key(|&key| {
                let item = &items[key];
                (item.state == State::Idle).then_some(std::cmp::Reverse(item.updated_at))
            });
        }
        workers.push(revealed);
        inputs.push(overview::Host {
            host: index,
            online: host.connection == Connection::Online,
            sessions: items
                .iter()
                .enumerate()
                .map(|(key, item)| overview::Session {
                    key,
                    state: item.state,
                    updated_at: item.updated_at,
                    detached_worker: item.detached,
                })
                .collect(),
        });
        all.push(items.into_iter().map(Some).collect());
    }
    let selected = overview::select(inputs, now_ms.div_euclid(1000), limits);
    let mut take = |host: usize, key: usize, band: bool| {
        all[host][key]
            .take()
            .into_iter()
            .flat_map(|item| std::iter::once(item.row).chain(item.children))
            .map(move |mut row| {
                row.band = band;
                Row::Thread(Box::new(row))
            })
    };
    let mut rows = Vec::new();
    let drafts: usize = hosts.iter().map(|host| host.drafts).sum();
    // Host by host, as the selector orders the band: a host's waiting drafts
    // first, then what waits, in the order the phone first saw it. The band
    // is one card.
    let mut band = Vec::new();
    for (index, host) in hosts.iter().enumerate() {
        if host.drafts > 0 {
            band.push(Row::Drafts {
                host: index,
                count: host.drafts,
                edges: Edges::default(),
            });
        }
        for (_, key) in selected.needs_you.iter().filter(|(h, _)| *h == index) {
            band.extend(take(index, *key, true));
        }
    }
    if !band.is_empty() {
        let threads = band
            .iter()
            .filter(
                |row| matches!(row, Row::Thread(thread) if thread.status == Status::NeedsApproval),
            )
            .count();
        rows.push(Row::NeedsYou(threads + drafts));
        close_card(&mut band);
        rows.extend(band);
    }
    for group in &selected.hosts {
        let host = &hosts[group.host];
        let saved_age = host
            .saved_at
            .map(|saved_at| now_ms.saturating_sub(saved_at) / 1000);
        let status = host_status(host.connection, host.latency_ms, saved_age, host.counts);
        let counts = Counts {
            older: group.older,
            other_workers: group.other_workers,
        };
        let mut threads: Vec<Row> = workers[group.host]
            .iter()
            .chain(&group.live)
            .chain(&group.recent)
            .flat_map(|key| take(group.host, *key, false))
            .collect();
        if threads.is_empty() {
            rows.push(Row::Line {
                host: group.host,
                status,
                counts,
                action: line_action(host.connection, host.note.is_some()),
                note: host.note.clone(),
            });
            continue;
        }
        // The header is the card's top; its threads follow under hairlines.
        close_card(&mut threads);
        if let Some(Row::Thread(first)) = threads.first_mut() {
            first.edges.top = false;
        }
        rows.push(Row::Host {
            host: group.host,
            status,
            counts,
        });
        rows.extend(threads);
    }
    rows
}

/// The rows of a search across hosts: every host in its usual place, with the
/// threads this phone already lists for it, each under its recorded lead. No host is asked, so a host's own
/// Home, which its header opens, can find more.
pub(crate) fn search(
    hosts: &[HostInput],
    projects: &[&[Project]],
    query: &str,
    now_ms: i64,
) -> Vec<Row> {
    if hosts.is_empty() {
        return vec![Row::Empty];
    }
    let query = query.trim();
    let mut rows = vec![Row::Search(0)];
    let mut found = 0;
    for (index, host) in hosts.iter().enumerate() {
        let projects = projects.get(index).copied().unwrap_or_default();
        let saved_age = host
            .saved_at
            .map(|saved_at| now_ms.saturating_sub(saved_at) / 1000);
        let status = host_status(host.connection, host.latency_ms, saved_age, host.counts);
        // Every family is open while searching, so a match keeps the leads
        // above it, matched or not.
        let (tree, tree_counts) = session_tree::build_tree(
            tree_inputs(&host.rows, |recent| recent.matches(query, projects)),
            crate::catalog_rows::Sort::Recent,
            true,
            &FoldState::default(),
        );
        let mut threads: Vec<Row> = tree
            .into_iter()
            .map(|node| {
                let recent = host.rows[node.item].clone();
                Row::Thread(Box::new(ThreadRow {
                    host: index,
                    depth: node.depth,
                    status: recent.status,
                    expanded: node.expanded,
                    nested: node.depth > 0,
                    workers: if node.depth == 0 {
                        node.rollup.descendants
                    } else {
                        0
                    },
                    band: false,
                    lead: None,
                    parent_label: node.parent_label,
                    edges: Edges::default(),
                    recent,
                }))
            })
            .collect();
        // Workers without a listed lead form their own labelled group, ahead
        // of the leads while one of them waits, as on the host's Home.
        if let Some(first) = tree_counts.first_unattached {
            let mut others = threads.split_off(first);
            others.insert(
                0,
                Row::OtherWorkers {
                    host: index,
                    count: tree_counts.unattached,
                    waiting: tree_counts.unattached_waiting,
                    edges: Edges::default(),
                },
            );
            if tree_counts.unattached_waiting > 0 {
                others.append(&mut threads);
                threads = others;
            } else {
                threads.append(&mut others);
            }
        }
        if threads.is_empty() {
            rows.push(Row::Line {
                host: index,
                status,
                counts: Counts::default(),
                action: line_action(host.connection, host.note.is_some()),
                note: host.note.clone(),
            });
            continue;
        }
        found += tree_counts.matched;
        close_card(&mut threads);
        match threads.first_mut() {
            Some(Row::Thread(first)) => first.edges.top = false,
            Some(Row::OtherWorkers { edges, .. }) => edges.top = false,
            _ => {}
        }
        rows.push(Row::Host {
            host: index,
            status,
            counts: Counts::default(),
        });
        rows.extend(threads);
    }
    rows[0] = Row::Search(found);
    rows
}

/// The first line of a search across hosts.
#[cfg_attr(not(any(target_os = "ios", target_os = "android")), allow(dead_code))]
pub(crate) fn search_note(found: usize) -> &'static str {
    if found == 0 {
        "No matches in what this phone has seen. Tap a host to search all of its threads."
    } else {
        "Matches from what this phone has seen. Tap a host to search all of its threads."
    }
}

/// How long another host's last count stays on the Home tab after its list
/// stopped updating.
pub(crate) const BADGE_KEEPS: std::time::Duration = std::time::Duration::from_secs(10 * 60);

/// What another host adds to the Home tab's badge: the Hosts tab's poll while
/// it has one, or the overview's last live list and how long ago that was.
pub(crate) fn badge_count(
    polled: Option<usize>,
    listed: Option<(usize, std::time::Duration)>,
) -> usize {
    polled
        .or_else(|| {
            listed
                .filter(|(_, age)| *age < BADGE_KEEPS)
                .map(|(count, _)| count)
        })
        .unwrap_or(0)
}

/// The same linked origin goes through the catalog decoder in the
/// simulator and for every live/saved harness combination in tests.
#[cfg(any(test, debug_assertions, all(target_os = "ios", target_abi = "sim")))]
pub(crate) fn linked_fixture(
    host: &str,
    parent_scope: &Scope,
    route: &ox_desk_core::runtime::Route,
    job: u64,
) -> Value {
    let parent = serde_json::json!({
        "scope": parent_scope, "project": parent_scope.project,
        "session": "lead", "runtime": parent_scope.route.runtime
    });
    serde_json::json!({"origin": {
        "linked": {"host": host, "device": "phone", "request_id": format!("job-{job}"),
            "parent": parent, "verified_level": "write", "link_ceiling": "write"},
        "relation": "worker", "parent": parent, "launch": "fixture", "by_operator": false,
        "runtime": route.runtime, "route": route, "mode": "session", "job_id": job,
        "requested": "write", "ceiling": "write"
    }})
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
        build(hosts, order, NOW_MS, Limits::default())
    }

    /// A compact picture of the rows: `!` band, `?` drafts, `#` card
    /// header, `=` one-line host, `[...]` what was left out, and
    /// `host/id@depth` threads.
    fn shape(hosts: &[HostInput], rows: &[Row]) -> Vec<String> {
        let left = |counts: &Counts| {
            left_out(counts.older, counts.other_workers)
                .map(|text| format!(" [{text}]"))
                .unwrap_or_default()
        };
        rows.iter()
            .map(|row| match row {
                Row::NeedsYou(n) => format!("! {n}"),
                Row::Drafts { host, count, .. } => {
                    format!("? {} {count}", hosts[*host].pairing)
                }
                Row::Empty => "empty".into(),
                Row::Search(found) => format!("/ {found}"),
                Row::OtherWorkers {
                    host,
                    count,
                    waiting,
                    ..
                } => format!("+ {} {count} {waiting}", hosts[*host].pairing),
                Row::Host {
                    host,
                    status,
                    counts,
                } => format!("# {} {status}{}", hosts[*host].pairing, left(counts)),
                Row::Line {
                    host,
                    status,
                    counts,
                    ..
                } => format!("= {} {status}{}", hosts[*host].pairing, left(counts)),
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

    /// Each row's card edges: `T` top, `B` bottom, `-` neither, ` ` a row
    /// outside any card's segments (headers, lines, the band title).
    fn edges(rows: &[Row]) -> String {
        rows.iter()
            .map(|row| {
                let edges = match row {
                    Row::Thread(row) => row.edges,
                    Row::Drafts { edges, .. } | Row::OtherWorkers { edges, .. } => *edges,
                    _ => return ' ',
                };
                match (edges.top, edges.bottom) {
                    (true, true) => 'O',
                    (true, false) => 'T',
                    (false, true) => 'B',
                    (false, false) => '-',
                }
            })
            .collect()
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
    fn host_order_and_home_scene_survive_each_others_edits() {
        let mut prefs =
            Preferences::parse(r#"{"order":["work","studio"],"future":{"enabled":true}}"#);
        prefs.toggle_scene();
        let mut restored = Preferences::parse(&prefs.encode());
        assert_eq!(restored.order(), ["work", "studio"]);
        restored.move_host(&["work".into(), "studio".into()], "studio", true);
        let json: Value = serde_json::from_str(&restored.encode()).unwrap();
        assert_eq!(json["future"]["enabled"], true);
        assert_eq!(json["home_scene"], true);
        assert_eq!(json["order"], serde_json::json!(["studio", "work"]));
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
                "# mini online [1 older]",
                "mini/live@0",
                "mini/idle@0",
                "= server online",
                "= quiet online [1 older]",
            ]
        );
        // The band is one card; mini's card is its header and two threads
        // under hairlines; the hosts with nothing listed are lines.
        assert_eq!(edges(&rows), " O -B  ");
        let Row::Line { action, .. } = &rows[5] else {
            panic!("line")
        };
        assert_eq!(*action, LineAction::OpenHome);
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
                "= a online",
                "# b online",
                "b/same@0",
            ]
        );
        assert_eq!(hosts[1].name, "b");
        let keys: Vec<_> = rows.iter().map(|row| row.key(&hosts)).collect();
        assert_eq!(
            keys[1],
            RowKey::Thread("a".into(), scope("/work/ox"), "same".into())
        );
        assert_eq!(
            keys[4],
            RowKey::Thread("b".into(), scope("/work/ox"), "same".into())
        );
        assert_ne!(keys[1], keys[4]);
        assert_eq!(keys[2], RowKey::Line("a".into()));
        assert_eq!(keys[3], RowKey::Host("b".into()));
        for (i, key) in keys.iter().enumerate() {
            assert!(!keys[..i].contains(key), "duplicate key {key:?}");
        }
    }

    #[test]
    fn a_waiting_worker_is_listed_itself_with_its_lead_named() {
        let hosts = vec![host(
            "mini",
            vec![
                recent("lead", Status::Idle, NOW - 7200),
                worker("w1", Some("lead"), Status::NeedsApproval, NOW - 5),
                worker("w2", Some("lead"), Status::Idle, NOW - 9),
            ],
        )];
        let rows = pick(&hosts, &mut Order::default());
        // The band lists the worker that needs the answer; its lead keeps
        // its own row in the card, idle like the rest of its family, with
        // its worker count. Nothing is counted twice.
        assert_eq!(
            shape(&hosts, &rows),
            vec!["! 1", "mini/w1@1 band", "# mini online", "mini/lead@0"]
        );
        assert_eq!(edges(&rows), " O B");
        let Row::Thread(lead) = &rows[3] else {
            panic!("lead row")
        };
        assert_eq!(lead.status, Status::Idle);
        assert_eq!(lead.workers, 2);
        assert!(!lead.band);
        let Row::Thread(waiting) = &rows[1] else {
            panic!("worker row")
        };
        assert_eq!(waiting.lead.as_deref(), Some("Thread lead"));
        assert_eq!(waiting.status, Status::NeedsApproval);
        assert_eq!(
            band_detail("mini", waiting.lead.as_deref(), None, "ox"),
            "mini · under Thread lead"
        );
    }

    #[test]
    fn a_waiting_lead_is_listed_as_itself_beside_its_waiting_worker() {
        let hosts = vec![host(
            "mini",
            vec![
                recent("lead", Status::NeedsApproval, NOW - 60),
                worker("w1", Some("lead"), Status::NeedsApproval, NOW - 5),
                worker("w2", Some("lead"), Status::Live, NOW - 9),
            ],
        )];
        let rows = pick(&hosts, &mut Order::default());
        assert_eq!(
            shape(&hosts, &rows),
            vec!["! 2", "mini/lead@0 band", "mini/w1@1 band", "= mini online"]
        );
        assert_eq!(edges(&rows), " TB ");
        let Row::Thread(lead) = &rows[1] else {
            panic!("lead row")
        };
        assert_eq!(lead.lead, None);
        assert_eq!(band_detail("mini", None, None, "ox"), "mini · ox");
    }

    #[test]
    fn a_nested_waiting_worker_names_its_recorded_lead() {
        // A leads B, B leads C, and C waits.
        let mut c = worker("c", Some("b"), Status::NeedsApproval, NOW - 5);
        c.title = "Worker C".into();
        let mut b = worker("b", Some("a"), Status::Idle, NOW - 50);
        b.title = "Worker B".into();
        let hosts = vec![host(
            "mini",
            vec![recent("a", Status::Idle, NOW - 600), b, c],
        )];
        let rows = pick(&hosts, &mut Order::default());
        assert_eq!(
            shape(&hosts, &rows),
            vec!["! 1", "mini/c@2 band", "# mini online", "mini/a@0"]
        );
        let Row::Thread(row) = &rows[1] else {
            panic!("worker row")
        };
        assert_eq!(row.depth, 2);
        assert_eq!(row.lead.as_deref(), Some("Worker B"));
    }

    #[test]
    fn a_lead_whose_worker_waits_stays_in_its_card_with_the_rest_of_its_state() {
        let hosts = vec![host(
            "mini",
            vec![
                recent("lead", Status::Idle, NOW - 600),
                worker("ask", Some("lead"), Status::NeedsApproval, NOW - 5),
                worker("run", Some("lead"), Status::Live, NOW - 9),
            ],
        )];
        let rows = pick(&hosts, &mut Order::default());
        assert_eq!(
            shape(&hosts, &rows),
            vec!["! 1", "mini/ask@1 band", "# mini online", "mini/lead@0"]
        );
        // Another worker runs, so the lead shows LIVE in its card.
        let Row::Thread(lead) = &rows[3] else {
            panic!("lead row")
        };
        assert_eq!(lead.status, Status::Live);
        assert_eq!(lead.workers, 2);
        // A lead outside the idle window leaves the card as usual and is
        // counted as older; its waiting worker stays in the band.
        let old = vec![host(
            "mini",
            vec![
                recent("lead", Status::Idle, NOW - 9 * 86_400),
                worker("ask", Some("lead"), Status::NeedsApproval, NOW - 9 * 86_400),
            ],
        )];
        assert_eq!(
            shape(&old, &pick(&old, &mut Order::default())),
            vec!["! 1", "mini/ask@1 band", "= mini online [1 older]"]
        );
    }

    #[test]
    fn waiting_workers_keep_their_band_order_while_they_update() {
        let family = |first: (Status, i64), second: (Status, i64), other: Status| {
            vec![host(
                "mini",
                vec![
                    recent("lead", Status::Idle, NOW - 600),
                    worker("w1", Some("lead"), first.0, first.1),
                    worker("w2", Some("lead"), second.0, second.1),
                    worker("w3", Some("lead"), other, NOW - 900),
                ],
            )]
        };
        let mut order = Order::default();
        let start = family(
            (Status::NeedsApproval, NOW - 10),
            (Status::NeedsApproval, NOW - 20),
            Status::Idle,
        );
        let band = |hosts: &[HostInput], order: &mut Order| {
            shape(hosts, &pick(hosts, order))[1..3].to_vec()
        };
        assert_eq!(
            band(&start, &mut order),
            ["mini/w1@1 band", "mini/w2@1 band"]
        );
        // w2 posts newer activity and w3 starts running: nothing in the band
        // moves.
        let later = family(
            (Status::NeedsApproval, NOW - 10),
            (Status::NeedsApproval, NOW),
            Status::Live,
        );
        assert_eq!(
            band(&later, &mut order),
            ["mini/w1@1 band", "mini/w2@1 band"]
        );
        let rows = pick(&later, &mut order);
        assert_eq!(rows[0], Row::NeedsYou(2));
        let Row::Thread(lead) = &rows[4] else {
            panic!("lead row")
        };
        assert_eq!(lead.status, Status::Live);
    }

    #[test]
    fn a_running_worker_shows_its_lead_live_and_stays_hidden() {
        let hosts = vec![host(
            "mini",
            vec![
                recent("lead", Status::Idle, NOW - 30 * 86_400),
                worker("w1", Some("lead"), Status::Live, NOW - 30 * 86_400),
                worker("w2", Some("lead"), Status::Idle, NOW - 30 * 86_400),
            ],
        )];
        let rows = pick(&hosts, &mut Order::default());
        assert_eq!(shape(&hosts, &rows), vec!["# mini online", "mini/lead@0"]);
        // The header is the card's top; its one thread closes it.
        assert_eq!(edges(&rows), " B");
        let Row::Thread(lead) = &rows[1] else {
            panic!("lead row")
        };
        // The lead is idle itself; its live worker makes the row LIVE.
        assert_eq!(lead.recent.status, Status::Idle);
        assert_eq!(lead.status, Status::Live);
        assert_eq!(lead.workers, 2);
    }

    #[test]
    fn expanded_workers_are_scoped_and_keep_their_approval_shortcut() {
        let family = vec![
            recent("lead", Status::Idle, NOW),
            worker("middle", Some("lead"), Status::Live, NOW),
            worker("ask", Some("middle"), Status::NeedsApproval, NOW),
        ];
        let hosts = vec![host("a", family.clone()), host("b", family)];
        let mut order = Order::default();
        let key = (scope("/work/ox"), "lead".to_owned());
        let collapsed = pick(&hosts, &mut order);
        order.toggle_workers("b", key.clone());
        let rows = pick(&hosts, &mut order);
        assert_eq!(
            shape(&hosts, &rows),
            vec![
                "! 2",
                "a/ask@2 band",
                "b/ask@2 band",
                "# a online",
                "a/lead@0",
                "# b online",
                "b/lead@0",
                "b/middle@1",
                "b/ask@2"
            ]
        );
        assert_ne!(rows[2].key(&hosts), rows[8].key(&hosts));
        assert_eq!(edges(&rows), " TB B --B");
        order.toggle_workers("b", key.clone());
        assert_eq!(pick(&hosts, &mut order), collapsed);
        order.toggle_workers("b", key);
        order.forget_host("b");
        assert_eq!(pick(&hosts, &mut order), collapsed);
    }

    #[test]
    fn overview_disclosures_follow_each_live_and_saved_harness_pair() {
        use ox_desk_core::runtime::Runtime;
        let routes: Vec<_> = Runtime::ALL
            .into_iter()
            .filter(|runtime| runtime.supports_workers())
            .map(|runtime| {
                runtime.route((runtime == Runtime::OpenCode).then(|| "fixture/model".into()))
            })
            .collect();
        for parent in &routes {
            for child in &routes {
                let mut lead = recent("lead", Status::Idle, NOW);
                lead.scope.route = parent.clone();
                let mut job = worker("child", None, Status::Idle, NOW);
                job.scope = Scope {
                    project: "/work/checkout".into(),
                    route: child.clone(),
                };
                job.parent = Some(ParentLookup::HostScope {
                    scope: lead.scope.clone(),
                    id: lead.id.clone(),
                });
                let mut order = Order::default();
                order.toggle_workers("mini", (lead.scope.clone(), lead.id.clone()));
                for live in [true, false] {
                    lead.live = live;
                    job.live = live;
                    let hosts = vec![host("mini", vec![job.clone(), lead.clone()])];
                    let rows = pick(&hosts, &mut order);
                    assert_eq!(
                        shape(&hosts, &rows),
                        ["# mini online", "mini/lead@0", "mini/child@1"]
                    );
                    assert!(
                        matches!(&rows[2], Row::Thread(row) if row.nested && row.recent == job)
                    );

                    // A linked lead on another machine never substitutes for
                    // the machine, checkout or harness that owns the transcript.
                    let view = SessionView {
                        id: job.id.clone(),
                        title: job.title.clone(),
                        parent: None,
                        status: "idle".into(),
                        updated_at: NOW,
                        capabilities: Vec::new(),
                        detail: linked_fixture("mini", &lead.scope, child, 42),
                    };
                    let linked = if live {
                        LiveSessions::default().recent_session(&job.scope, &view, true)
                    } else {
                        saved_rows(&[(job.scope.clone(), view)]).pop().unwrap()
                    };
                    assert_eq!(linked.role, Role::Worker { job_id: Some(42) });
                    assert_eq!(linked.live, live);
                    let hosts = vec![
                        host("mini", vec![lead.clone()]),
                        host("air", vec![linked.clone()]),
                    ];
                    let mut linked_order = Order::default();
                    linked_order.toggle_other_workers("air");
                    let rows = pick(&hosts, &mut linked_order);
                    assert_eq!(
                        shape(&hosts, &rows),
                        [
                            "# mini online",
                            "mini/lead@0",
                            "# air online [1 other worker]",
                            "air/child@0"
                        ]
                    );
                    assert!(matches!(&rows[3], Row::Thread(row) if row.recent == linked
                        && row.parent_label.as_deref() == Some("Lead on mini")));
                    assert_eq!(
                        rows[3].key(&hosts),
                        RowKey::Thread("air".into(), linked.scope, linked.id)
                    );
                }
            }
        }
    }

    #[test]
    fn expanding_a_waiting_family_counts_only_waiting_sessions_once() {
        let hosts = vec![host(
            "studio",
            vec![
                recent("lead", Status::NeedsApproval, NOW),
                worker("live", Some("lead"), Status::Live, NOW),
                worker("ask", Some("lead"), Status::NeedsApproval, NOW),
            ],
        )];
        let mut order = Order::default();
        order.toggle_workers("studio", (scope("/work/ox"), "lead".into()));
        let rows = pick(&hosts, &mut order);
        assert_eq!(
            shape(&hosts, &rows),
            vec![
                "! 2",
                "studio/lead@0 band",
                "studio/ask@1 band",
                "studio/live@1 band",
                "= studio online"
            ]
        );
        assert_eq!(edges(&rows), " T-B ");
    }

    #[test]
    fn the_worker_count_gives_way_to_the_title() {
        assert_eq!(worker_count(0, "Short", 40), None);
        assert_eq!(worker_count(1, "Short", 40).as_deref(), Some("1 worker"));
        assert_eq!(worker_count(15, "Short", 40).as_deref(), Some("15 workers"));
        // "Mobile multi-host thread switching" is 34 characters; with the
        // gap and "15 workers" it needs 46.
        let title = "Mobile multi-host thread switching";
        assert_eq!(worker_count(15, title, 46).as_deref(), Some("15 workers"));
        assert_eq!(worker_count(15, title, 45), None);
        // About 29 characters of 15pt text fit in 240pt.
        assert_eq!(characters_in(240., 15.), 29);
        // The trailing badge's room grows with the text size, so the count
        // gives way before the badge could be pushed out.
        let default = row_room(390., 16., Some("LIVE"));
        let largest = row_room(390., 30., Some("LIVE"));
        assert!(default > 24, "{default}");
        assert!(largest < default / 2, "{largest} vs {default}");
        assert_eq!(worker_count(15, "Gateway", largest), None);
        assert_eq!(
            worker_count(15, "Gateway", default).as_deref(),
            Some("15 workers")
        );
        assert!(row_room(390., 16., None) > default);
        assert_eq!(row_room(100., 30., Some("LIVE")), 0);
        assert_eq!(characters_in(0., 15.), 0);
        assert_eq!(characters_in(100., 0.), 0);
        assert_eq!(
            thread_accessibility("Gateway", Some("LIVE"), 2, None),
            "Gateway, live, 2 workers. Opens the conversation."
        );
        assert_eq!(
            thread_accessibility("Ask", Some("NEEDS YOU"), 0, Some("mini · under Lead")),
            "Ask, needs you, mini · under Lead. Opens the conversation."
        );
    }

    #[test]
    fn other_workers_expand_on_one_host_even_without_leads_and_do_not_displace_them() {
        let jobs = vec![
            worker("old", None, Status::Idle, NOW - 5 * 86400),
            worker("new", None, Status::Idle, NOW - 60),
            worker("live", None, Status::Live, NOW - 120),
            worker("child", Some("live"), Status::Idle, NOW),
            worker("ask", None, Status::NeedsApproval, NOW),
        ];
        let mut with_lead = jobs.clone();
        with_lead.push(recent("lead", Status::Live, NOW));
        let hosts = vec![host("air", jobs), host("mini", with_lead)];
        let mut order = Order::default();
        let initial = pick(&hosts, &mut order);
        order.toggle_other_workers("air");
        let revealed = pick(&hosts, &mut order);
        assert_eq!(
            shape(&hosts, &revealed),
            [
                "! 2",
                "air/ask@0 band",
                "mini/ask@0 band",
                "# air online [3 other workers]",
                "air/live@0",
                "air/new@0",
                "air/old@0",
                "# mini online [3 other workers]",
                "mini/lead@0",
            ]
        );
        assert_eq!(initial[3].key(&hosts), revealed[3].key(&hosts));
        order.toggle_workers("air", (scope("/work/ox"), "live".into()));
        order.toggle_other_workers("mini");
        let both = pick(&hosts, &mut order);
        assert_eq!(
            shape(&hosts, &both),
            [
                "! 2",
                "air/ask@0 band",
                "mini/ask@0 band",
                "# air online [3 other workers]",
                "air/live@0",
                "air/child@1",
                "air/new@0",
                "air/old@0",
                "# mini online [3 other workers]",
                "mini/live@0",
                "mini/new@0",
                "mini/old@0",
                "mini/lead@0",
            ]
        );
        order.toggle_other_workers("air");
        order.forget_host("mini");
        assert_eq!(pick(&hosts, &mut order), initial);
    }

    #[test]
    fn a_collapsed_detached_worker_is_listed_only_when_it_needs_you() {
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
                "# mini online [2 other workers]",
                "mini/lead@0",
            ]
        );
        let Row::Thread(waiting) = &rows[1] else {
            panic!("worker row")
        };
        assert_eq!(waiting.parent_label.as_deref(), Some("Lead in ox"));
        assert_eq!(
            band_detail("mini", None, waiting.parent_label.as_deref(), "ox"),
            "mini · Lead in ox"
        );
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
            vec!["# yoga offline · saved 3h ago", "yoga/b@0", "yoga/a@0",]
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
            vec!["# yoga online", "yoga/b@0", "yoga/a@0"]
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
                "= old needs an update · 80 ms · 2 running · 1 needs you",
            ]
        );
        // Its explanation waits behind a tap on the line.
        let Row::Line { note, action, .. } = &rows[2] else {
            panic!("line")
        };
        assert_eq!(*action, LineAction::ToggleNote);
        assert_eq!(
            note.as_deref(),
            Some("Update OX on the host to list sessions across projects.")
        );
        assert_eq!(line_action(Connection::Outdated, false), LineAction::None);
        assert_eq!(
            line_action(Connection::Offline, false),
            LineAction::OpenHome
        );
        assert_eq!(
            line_action(Connection::Connecting, false),
            LineAction::OpenHome
        );
        assert_eq!(
            host_accessibility(
                "old",
                "needs an update",
                None,
                LineAction::ToggleNote,
                false
            ),
            "old, needs an update. Shows why it lists nothing."
        );
        assert_eq!(
            host_accessibility(
                "mini",
                "online · 74 ms",
                Some("3 older"),
                LineAction::OpenHome,
                false
            ),
            "mini, online · 74 ms. Not listed here: 3 older. Opens Home on this host."
        );
        assert_eq!(header_trailing(Some("3 older")), "3 older ›");
        assert_eq!(header_trailing(None), "›");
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
    fn a_search_lists_each_hosts_matches_and_keeps_every_host_reachable() {
        let hosts = [
            host(
                "studio",
                vec![
                    recent("fix", Status::NeedsApproval, NOW),
                    worker("fixer", Some("fix"), Status::Live, NOW),
                    recent("other", Status::Idle, NOW - 90 * 86_400),
                ],
            ),
            HostInput {
                connection: Connection::Offline,
                saved_at: Some(NOW_MS - 3_600_000),
                ..host("mini", vec![recent("docs", Status::Idle, 5)])
            },
        ];
        let none: [&[Project]; 2] = [&[], &[]];
        assert_eq!(
            shape(&hosts, &search(&hosts, &none, " THREAD fix ", NOW_MS)),
            vec![
                "/ 2",
                "# studio online",
                "studio/fix@0",
                "studio/fixer@1",
                "= mini offline · saved 1h ago",
            ]
        );
        // Older than the overview's idle window, and still found.
        let rows = search(&hosts, &none, "other", NOW_MS);
        assert_eq!(shape(&hosts, &rows)[2], "studio/other@0");
        assert_eq!(edges(&rows), "  B ");
        let nothing = search(&hosts, &none, "nowhere", NOW_MS);
        assert_eq!(nothing[0], Row::Search(0));
        assert!(nothing[1..].iter().all(|row| matches!(
            row,
            Row::Line {
                action: LineAction::OpenHome,
                ..
            }
        )));
    }

    #[test]
    fn a_search_keeps_matching_workers_under_their_leads() {
        let titled = |mut row: Recent, title: &str| {
            row.title = title.into();
            row
        };
        let hosts = [host(
            "studio",
            vec![
                recent("lead", Status::Idle, NOW - 100),
                worker("middle", Some("lead"), Status::Idle, NOW - 90),
                titled(
                    worker("deep", Some("middle"), Status::Live, NOW - 80),
                    "Load test",
                ),
                worker("sibling", Some("lead"), Status::Live, NOW),
                titled(
                    worker("orphan", Some("gone"), Status::Idle, NOW),
                    "Load report",
                ),
            ],
        )];
        let none: [&[Project]; 1] = [&[]];
        // Only the deepest worker and the orphan match. The leads above the
        // first are context: listed, but not counted.
        let rows = search(&hosts, &none, "load", NOW_MS);
        assert_eq!(
            shape(&hosts, &rows),
            vec![
                "/ 2",
                "# studio online",
                "studio/lead@0",
                "studio/middle@1",
                "studio/deep@2",
                "+ studio 1 0",
                "studio/orphan@0",
            ]
        );
        assert_eq!(edges(&rows), "  ----B");
        let Row::Thread(lead) = &rows[2] else {
            panic!("the lead is a thread");
        };
        assert_eq!((lead.workers, lead.expanded, lead.nested), (2, true, false));
        let Row::Thread(orphan) = &rows[6] else {
            panic!("the orphan is a thread");
        };
        assert_eq!(orphan.parent_label.as_deref(), Some("Lead in ox"));

        // A waiting worker without a lead comes first.
        let hosts = [host(
            "studio",
            vec![
                recent("lead", Status::Live, NOW),
                worker("orphan", Some("gone"), Status::NeedsApproval, NOW - 50),
            ],
        )];
        assert_eq!(
            shape(&hosts, &search(&hosts, &none, "thread", NOW_MS)),
            vec![
                "/ 2",
                "# studio online",
                "+ studio 1 1",
                "studio/orphan@0",
                "studio/lead@0",
            ]
        );
    }

    #[test]
    fn a_search_reads_each_hosts_own_project_names() {
        let hosts = [
            host("a", vec![recent("one", Status::Idle, NOW)]),
            host("b", vec![recent("two", Status::Idle, NOW)]),
        ];
        let named = [Project {
            id: "p".into(),
            name: "Arcade".into(),
            repository: None,
            repository_id: None,
            folders: vec!["/work/ox".into()],
            pinned_at: None,
            workers: None,
            new_session: None,
            yolo_grant_folders: Vec::new(),
            repo_actions: Vec::new(),
            worktree_hooks: None,
        }];
        let rows = search(&hosts, &[&named, &[]], "arcade", NOW_MS);
        assert_eq!(rows[0], Row::Search(1));
        assert_eq!(shape(&hosts, &rows)[2], "a/one@0");
    }

    #[test]
    fn the_badge_forgets_a_host_it_has_not_heard_from() {
        use std::time::Duration;
        assert_eq!(badge_count(None, None), 0);
        assert_eq!(badge_count(None, Some((2, Duration::ZERO))), 2);
        assert_eq!(badge_count(None, Some((2, BADGE_KEEPS))), 0);
        assert_eq!(
            badge_count(Some(0), Some((2, Duration::ZERO))),
            0,
            "the newer poll wins"
        );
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
        assert_eq!(age(-1), "now");
        assert_eq!(age(5 * 60), "5m");
        assert_eq!(age(2 * 3600 + 1), "2h");
        assert_eq!(age(3 * 86_400), "3d");
        assert_eq!(left_out(0, 0), None);
        assert_eq!(left_out(4, 1).as_deref(), Some("4 older · 1 other worker"));
        assert_eq!(left_out(0, 2).as_deref(), Some("2 other workers"));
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
        let b_current = vec![
            named("p-b", "beta", "x"),
            named("p-a", "Alpha", "y"),
            named("p-c", "alpha", "z"),
        ];
        let a_current = vec![
            named("p-a", "Alpha", "y"),
            named("p-b", "beta", "x"),
            named("p-c", "alpha", "z"),
        ];
        let none = Preferences::default();
        let b_current = order_hosts(b_current, &none);
        let a_current = order_hosts(a_current, &none);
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

        // A saved order leads, whichever host is current; a host it does
        // not name follows by name.
        let mut prefs = Preferences::default();
        let shown: Vec<String> = a_current.iter().map(|h| h.pairing.clone()).collect();
        prefs.move_host(&shown, "p-b", true);
        assert_eq!(prefs.order(), ["p-a", "p-b", "p-c"]);
        let shown = order_hosts(a_current.clone(), &prefs)
            .into_iter()
            .map(|h| h.pairing)
            .collect::<Vec<_>>();
        prefs.move_host(&shown, "p-b", true);
        assert_eq!(prefs.order(), ["p-b", "p-a", "p-c"]);
        let mut with_new = b_current.clone();
        with_new.push(named("p-0", "aardvark", "n"));
        let ordered = order_hosts(with_new, &prefs);
        let pairings: Vec<_> = ordered.iter().map(|h| h.pairing.as_str()).collect();
        assert_eq!(pairings, ["p-b", "p-a", "p-c", "p-0"]);
        let ordered = order_hosts(a_current.clone(), &prefs);
        let first = shape(&ordered, &pick(&ordered, &mut order));
        assert_eq!(
            first[..4],
            ["! 3", "p-b/x@0 band", "p-a/y@0 band", "p-c/z@0 band"]
        );
    }

    #[test]
    fn the_saved_order_survives_edits_and_older_files() {
        // A file from before the order existed: no saved order, and saving
        // another field does not invent one.
        let older = r#"{"scope":"all","idle_window_secs":3600,"idle_rows":3,"excluded":[]}"#;
        let mut read = Preferences::parse(older);
        assert!(read.order().is_empty());
        read.set_included("x", false);
        let written: Value = serde_json::from_str(&read.encode()).unwrap();
        assert!(written.get("order").is_none());

        // An order is kept when another field is edited, here or by a
        // release that keeps unknown fields.
        let mut prefs = Preferences::default();
        prefs.move_host(&["a".into(), "b".into()], "b", true);
        let mut again = Preferences::parse(&prefs.encode());
        assert_eq!(again.order(), ["b", "a"]);
        again.set_idle_rows(5);
        again.set_scope(ScopeChoice::All);
        let written: Value = serde_json::from_str(&again.encode()).unwrap();
        assert_eq!(written["order"], serde_json::json!(["b", "a"]));
        assert_eq!(Preferences::parse(&again.encode()), again);

        // A damaged entry is skipped and a repeated one read once; the raw
        // value is written back until the order is changed here.
        let damaged = r#"{"order":["b",7,"","a","b"]}"#;
        let mut read = Preferences::parse(damaged);
        assert_eq!(read.order(), ["b", "a"]);
        read.set_idle_rows(0);
        let written: Value = serde_json::from_str(&read.encode()).unwrap();
        assert_eq!(written["order"], serde_json::json!(["b", 7, "", "a", "b"]));
        read.move_host(&["b".into(), "a".into()], "a", true);
        let written: Value = serde_json::from_str(&read.encode()).unwrap();
        assert_eq!(written["order"], serde_json::json!(["a", "b"]));
        // A move that changes nothing is not an edit.
        let mut same = Preferences::parse(damaged);
        same.move_host(&["b".into(), "a".into()], "b", true);
        let written: Value = serde_json::from_str(&same.encode()).unwrap();
        assert_eq!(written["order"], serde_json::json!(["b", 7, "", "a", "b"]));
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
                "= a online",
                "= b online",
            ]
        );
        assert_eq!(rows[3].key(&hosts), RowKey::Drafts("b".into()));
        assert_eq!(drafts_label(1), "Approval waiting on a new thread");
        assert_eq!(drafts_label(2), "2 approvals waiting on new threads");
    }

    #[test]
    fn mission_control_preference_round_trips_and_preserves_unknown_fields() {
        let mut prefs = Preferences::parse(r#"{"scope":"all","future_key":42}"#);
        assert!(!prefs.mission_control());
        prefs.set_mission_control(true);
        let encoded = prefs.encode();
        let reloaded = Preferences::parse(&encoded);
        assert!(reloaded.mission_control());
        assert_eq!(reloaded.scope(), ScopeChoice::All);
        assert!(reloaded.encode().contains(r#""future_key":42"#));
    }
}
