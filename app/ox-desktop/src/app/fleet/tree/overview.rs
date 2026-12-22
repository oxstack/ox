//! The rows of the sidebar's All hosts overview.
//!
//! Every host's live and saved sessions come from the workspace's inventories,
//! which already hold them for the host tree and quick open. Lineage is
//! resolved across hosts as Fleet does, each top-level family is rolled up,
//! and `ox_desk_core::overview::select` picks the bands, as it does on Mobile.
use super::{Action, TreeRow};
use crate::{
    app::{
        fleet::{Destination, Inventory, PaletteRow, Query, resolve_palette_parents},
        overview::Settings,
    },
    appearance::Palette,
    sidebar_state::{SidebarState, ThreadMetaKey},
};
use gpui::EntityId;
use ox_desk_core::{
    host_protocol::Scope,
    overview::{self, State},
};
use std::collections::{HashMap, HashSet};

/// The registration of rows that belong to no host: the NEEDS YOU heading.
pub(crate) fn band() -> EntityId {
    u64::MAX.into()
}

/// One host as the overview reads it.
pub(in crate::app) struct Input<'a> {
    pub id: Option<String>,
    pub registration: EntityId,
    /// The name the workbench shows, disambiguated between equal names.
    pub name: String,
    pub inventory: &'a Inventory,
    pub sidebar: &'a SidebarState,
}

struct Member {
    host: usize,
    target: Destination,
    title: String,
    context: String,
    waiting: bool,
    running: bool,
    updated_at: i64,
    role: Option<&'static str>,
    parent: Option<super::super::Parent>,
    matched: bool,
}

struct Family {
    host: usize,
    /// Indices into the members, root first, with their depth below the root.
    members: Vec<(usize, usize)>,
    detached: bool,
    matched: bool,
}

/// The sessions of one host, in a stable order that ignores activity: rows in
/// NEEDS YOU and LIVE must not move while their sessions stream updates.
fn members(index: usize, input: &Input<'_>, query: &Query<'_>) -> Vec<Member> {
    let inv = input.inventory;
    let online = inv.online();
    let mut listed = inv.rows(false);
    let known: HashSet<_> = listed
        .iter()
        .map(|(scope, id, _)| (scope.clone(), id.clone()))
        .collect();
    // A host can report a waiting session or a draft's approval before its listing.
    listed.extend(
        inv.rows(true)
            .into_iter()
            .filter(|(scope, id, _)| !known.contains(&(scope.clone(), id.clone()))),
    );
    let host_matches = query.accepts(inv, &input.id);
    let words: Vec<_> = query.text.split_whitespace().collect();
    let mut output = Vec::new();
    for (scope, thread, mut title) in listed {
        let project = inv.projects.get(&scope);
        // An offline host's last answer can be stale: nothing is shown as
        // waiting or running until it reconnects.
        let waiting = online
            && project.is_some_and(|p| match &thread {
                Some(id) => p.waiting.contains(id),
                None => p.draft_waiting,
            });
        let running = online
            && thread.as_ref().is_some_and(|id| {
                project
                    .and_then(|p| p.titles.get(id))
                    .is_some_and(|row| row.running)
            });
        if let Some(meta) = thread.as_ref().and_then(|id| {
            input.sidebar.thread(&ThreadMetaKey::new(
                scope.project.clone(),
                scope.route.runtime,
                id.clone(),
            ))
        }) {
            if meta.hidden && !waiting {
                continue;
            }
            if let Some(custom) = &meta.custom_title {
                title.clone_from(custom);
            }
        }
        let updated_at = thread
            .as_deref()
            .and_then(|id| inv.native_row(&scope, id))
            .map_or(0, |row| row.updated_at);
        let lineage = thread
            .as_deref()
            .map(|id| inv.lineage(&scope, id))
            .unwrap_or_default();
        let context = format!("{} · {}", project_name(&scope), scope.route.label());
        let searched = format!(
            "{title} {} {} {}",
            input.name,
            scope.project.display(),
            scope.route.label()
        )
        .to_lowercase();
        let matched = host_matches
            && (!query.waiting || waiting)
            && (!query.running || running)
            && words.iter().all(|word| searched.contains(word));
        output.push(Member {
            host: index,
            target: Destination {
                host: input.id.clone(),
                registration: input.registration,
                scope: Some(scope),
                thread,
            },
            title,
            context,
            waiting,
            running,
            updated_at,
            role: lineage.role(),
            parent: lineage.parent,
            matched,
        });
    }
    output
}

fn project_name(scope: &Scope) -> String {
    super::project_name(&scope.project)
}

/// Resolve each member's lead across every included host and group the
/// members into families under their top-level conversation.
fn families(members: &[Member], inputs: &[Input<'_>]) -> Vec<Family> {
    let mut rows: Vec<PaletteRow> = members
        .iter()
        .map(|m| PaletteRow {
            title: m.title.clone(),
            context: String::new(),
            target: m.target.clone(),
            online: true,
            needs_you: m.waiting,
            eligible: true,
            parent: None,
            role: m.role,
            depth: 0,
            detached: false,
        })
        .collect();
    let pending: Vec<_> = members
        .iter()
        .enumerate()
        .filter_map(|(i, m)| Some((i, m.parent.clone()?)))
        .collect();
    let mut aliases = HashMap::new();
    for input in inputs {
        if let Some(id) = input.inventory.info.as_ref().and_then(|i| i.id.as_ref()) {
            aliases.insert(id.clone(), input.registration);
        }
        if let Some(id) = &input.id {
            aliases.insert(id.clone(), input.registration);
        }
    }
    resolve_palette_parents(&mut rows, pending, &aliases);
    let forest: Vec<_> = rows
        .iter()
        .map(|row| (&row.target, row.parent.as_ref(), row.role.is_some(), true))
        .collect();
    let mut families: Vec<Family> = Vec::new();
    for node in crate::session_forest::project(&forest) {
        if node.index == node.root {
            families.push(Family {
                host: members[node.index].host,
                members: Vec::new(),
                detached: node.detached,
                matched: false,
            });
        }
        let family = families.last_mut().expect("a root precedes its branch");
        family
            .members
            .push((node.index, node.depth - usize::from(node.detached)));
        family.matched |= members[node.index].matched;
    }
    families
}

/// While the overview stays open in the active window, each host's saved
/// history is rescanned this often. A scan reads every saved session of
/// every runtime on the host, so it runs far less often than the minute
/// clock; nothing else in Desktop rescans on a timer.
pub(crate) const REFRESH: std::time::Duration = std::time::Duration::from_secs(5 * 60);
/// Returning to the window rescans history at most this often per host: the
/// throttle `Inventory::load_saved` already applies.
pub(crate) const ON_RETURN: std::time::Duration = std::time::Duration::from_secs(60);

/// Whether a host's saved history is due for a rescan: it is included and
/// online, no scan is running, and the last one is at least `every` old.
fn history_due(
    included: bool,
    online: bool,
    scanning: bool,
    since_scan: Option<std::time::Duration>,
    every: std::time::Duration,
) -> bool {
    included && online && !scanning && since_scan.is_none_or(|since| since >= every)
}

/// A host whose saved history the overview has not asked for yet.
fn needs_history(inv: &Inventory) -> bool {
    !inv.scan_requested
}

/// What a host group's heading says about its connection: "offline" only for
/// a host known to be unreachable, as the host tree and Settings do.
fn host_state(inv: &Inventory) -> &'static str {
    if inv.online() {
        "online"
    } else if inv.error.is_none() {
        "connecting"
    } else {
        "offline"
    }
}

/// A lead listed because one of its workers waits.
const WORKER_WAITS: &str = "Worker needs you · ";
const NEEDS_YOU: &str = "NEEDS YOU";

/// The session Enter in the filter opens: the first listed one, except that a
/// lead listed for a waiting worker opens that worker, the row that needs you.
fn enter_target(rows: &[TreeRow]) -> Option<Destination> {
    let (at, first) = rows
        .iter()
        .enumerate()
        .find(|(_, row)| row.enabled && matches!(row.action, Action::Session(_)))?;
    let chosen = if first.detail.starts_with(WORKER_WAITS) {
        rows[at + 1..]
            .iter()
            .take_while(|row| row.depth > 0)
            .find(|row| {
                row.enabled
                    && matches!(row.action, Action::Session(_))
                    && row
                        .badge
                        .as_ref()
                        .is_some_and(|(badge, _)| badge == NEEDS_YOU)
            })
            .unwrap_or(first)
    } else {
        first
    };
    match &chosen.action {
        Action::Session(target) => Some(target.clone()),
        _ => None,
    }
}

/// Which workers to show, in tree order with depths below the lead: each one
/// `wanted` accepts, and every worker on the chain from the lead down to it.
fn with_ancestors(workers: &[(usize, usize)], wanted: impl Fn(usize) -> bool) -> Vec<bool> {
    let mut shown = vec![false; workers.len()];
    for at in (0..workers.len()).rev() {
        let (index, depth) = workers[at];
        let below = workers[at + 1..]
            .iter()
            .zip(&shown[at + 1..])
            .take_while(|((_, d), _)| *d > depth)
            .any(|(_, shown)| *shown);
        shown[at] = wanted(index) || below;
    }
    shown
}

/// Rows for the sidebar's All hosts scope.
pub(in crate::app) fn rows(
    mut inputs: Vec<Input<'_>>,
    settings: &Settings,
    open: &HashSet<Destination>,
    filter: &str,
    now: i64,
    p: Palette,
) -> Vec<TreeRow> {
    inputs.retain(|input| settings.includes(&input.id));
    // The operator's order; hosts it does not name follow with this computer
    // first, then by name. The order ignores which host is active, so opening
    // a row on another host does not move any group.
    inputs.sort_by_cached_key(|input| {
        (
            input.id.is_some(),
            input.name.to_lowercase(),
            input.id.clone(),
        )
    });
    let inputs = settings.ordered(inputs, |input| &input.id);
    // Every other filter of host and session lists matches in lower case.
    let filter = filter.to_lowercase();
    let query = Query::parse(&filter);
    let filtering = !filter.trim().is_empty();
    let mut members: Vec<Member> = inputs
        .iter()
        .enumerate()
        .flat_map(|(index, input)| members(index, input, &query))
        .collect();
    members.sort_by_cached_key(|m| {
        let scope = m
            .target
            .scope
            .as_ref()
            .expect("overview members have a scope");
        (
            m.host,
            scope.project.clone(),
            scope.route.label(),
            m.target.thread.clone(),
        )
    });
    let families = families(&members, &inputs);
    let mut sessions: Vec<Vec<overview::Session<usize>>> =
        (0..inputs.len()).map(|_| Vec::new()).collect();
    for (key, family) in families.iter().enumerate() {
        if filtering && !family.matched {
            continue;
        }
        let state = if family.members.iter().any(|(i, _)| members[*i].waiting) {
            State::NeedsYou
        } else if family.members.iter().any(|(i, _)| members[*i].running) {
            State::Live
        } else {
            State::Idle
        };
        sessions[family.host].push(overview::Session {
            key,
            state,
            updated_at: family
                .members
                .iter()
                .map(|(i, _)| members[*i].updated_at)
                .max()
                .unwrap_or(0),
            detached_worker: family.detached,
        });
    }
    let selected = overview::select(
        sessions
            .into_iter()
            .enumerate()
            .map(|(host, sessions)| overview::Host {
                host,
                online: inputs[host].inventory.online(),
                sessions,
            })
            .collect(),
        now,
        settings.limits,
    );
    let build = Build {
        inputs: &inputs,
        members: &members,
        families: &families,
        open,
        filtering,
        now,
        p,
    };
    let mut output = Vec::new();
    if !selected.needs_you.is_empty() {
        output.push(build.band(
            None,
            band(),
            format!("Needs you · {}", selected.needs_you.len()),
        ));
        for (host, family) in &selected.needs_you {
            let badge = (inputs[*host].name.clone(), p.muted);
            build.family(&mut output, *family, badge);
        }
    }
    for group in &selected.hosts {
        // A search lists only the hosts with matching threads.
        if filtering && group.quiet() {
            continue;
        }
        let input = &inputs[group.host];
        output.push(build.band(
            input.id.clone(),
            input.registration,
            format!("{} · {}", input.name, host_state(input.inventory)),
        ));
        if group.quiet() {
            continue;
        }
        for family in &group.live {
            build.family(&mut output, *family, ("LIVE".into(), p.success));
        }
        for family in &group.recent {
            // The family's latest activity, as the selector ordered it.
            let latest = families[*family]
                .members
                .iter()
                .map(|(i, _)| members[*i].updated_at)
                .max()
                .unwrap_or(0);
            let badge = if group.online {
                (crate::views::host::age(now, latest), p.muted)
            } else {
                ("SAVED".into(), p.muted)
            };
            build.family(&mut output, *family, badge);
        }
        let mut notes = Vec::new();
        if group.older > 0 {
            notes.push(format!("{} older", group.older));
        }
        if group.other_workers > 0 {
            notes.push(format!(
                "{} {} without a visible lead",
                group.other_workers,
                if group.other_workers == 1 {
                    "worker"
                } else {
                    "workers"
                }
            ));
        }
        output.push(TreeRow {
            host: input.id.clone(),
            registration: input.registration,
            title: format!("All on {} ›", input.name),
            detail: notes.join(" · "),
            tooltip: format!("Open Home on {}", input.name),
            action: Action::HostHome,
            status: None,
            policy: None,
            muted: true,
            enabled: true,
            new_project: None,
            depth: 0,
            badge: None,
        });
    }
    output
}

struct Build<'a> {
    inputs: &'a [Input<'a>],
    members: &'a [Member],
    families: &'a [Family],
    open: &'a HashSet<Destination>,
    filtering: bool,
    now: i64,
    p: Palette,
}

impl Build<'_> {
    fn band(&self, host: Option<String>, registration: EntityId, title: String) -> TreeRow {
        TreeRow {
            host,
            registration,
            tooltip: title.clone(),
            title,
            detail: String::new(),
            action: Action::Band,
            status: None,
            policy: None,
            muted: true,
            enabled: false,
            new_project: None,
            depth: 0,
            badge: None,
        }
    }

    fn session(&self, index: usize, depth: usize, badge: (String, u32)) -> TreeRow {
        let member = &self.members[index];
        let input = &self.inputs[member.host];
        let online = input.inventory.online();
        let mut detail = member.context.clone();
        if let Some(role) = member.role {
            detail = format!("{role} · {detail}");
        }
        if !online && member.updated_at > 0 {
            detail = format!(
                "{detail} · {}",
                crate::views::host::age(self.now, member.updated_at)
            );
        }
        TreeRow {
            host: input.id.clone(),
            registration: input.registration,
            tooltip: format!("{} · {} · {}", member.title, input.name, member.context),
            title: member.title.clone(),
            detail,
            action: Action::Session(member.target.clone()),
            status: None,
            policy: None,
            muted: !online,
            enabled: online,
            new_project: None,
            depth,
            badge: Some(badge),
        }
    }

    fn member_badge(&self, index: usize) -> (String, u32) {
        let member = &self.members[index];
        if member.waiting {
            (NEEDS_YOU.into(), self.p.warning)
        } else if member.running {
            ("LIVE".into(), self.p.success)
        } else if !self.inputs[member.host].inventory.online() {
            ("SAVED".into(), self.p.muted)
        } else {
            (
                crate::views::host::age(self.now, member.updated_at),
                self.p.muted,
            )
        }
    }

    /// A family's lead, then its workers: collapsed behind their count, except
    /// a waiting worker, which stays directly openable. A filter reveals the
    /// matching workers and the chain above them.
    fn family(&self, output: &mut Vec<TreeRow>, family: usize, badge: (String, u32)) {
        let family = &self.families[family];
        let (root, _) = family.members[0];
        let mut lead = self.session(root, 0, badge);
        let waiting_worker = family.members[1..]
            .iter()
            .any(|(i, _)| self.members[*i].waiting);
        if waiting_worker && !self.members[root].waiting {
            lead.detail = format!("{WORKER_WAITS}{}", lead.detail);
        }
        if family.detached {
            lead.detail = format!("No visible lead · {}", lead.detail);
        }
        output.push(lead);
        let workers = &family.members[1..];
        if workers.is_empty() {
            return;
        }
        if self.filtering {
            let shown = with_ancestors(workers, |index| self.members[index].matched);
            for ((index, depth), shown) in workers.iter().zip(shown) {
                if shown {
                    output.push(self.session(*index, *depth, self.member_badge(*index)));
                }
            }
            return;
        }
        let lead_target = &self.members[root].target;
        let open = self.open.contains(lead_target);
        // Collapsed, a waiting worker stays openable under its own chain of
        // leads, at their true depths; the rest are counted.
        let shown = if open {
            vec![false; workers.len()]
        } else {
            with_ancestors(workers, |index| self.members[index].waiting)
        };
        for ((index, depth), shown) in workers.iter().zip(&shown) {
            if *shown {
                output.push(self.session(*index, *depth, self.member_badge(*index)));
            }
        }
        let count = shown.iter().filter(|shown| !**shown).count();
        if count == 0 {
            return;
        }
        let input = &self.inputs[self.members[root].host];
        output.push(TreeRow {
            host: input.id.clone(),
            registration: input.registration,
            title: format!("{count} {}", if count == 1 { "worker" } else { "workers" }),
            detail: String::new(),
            tooltip: format!("Workers of {}", self.members[root].title),
            action: Action::Workers(lead_target.clone(), open),
            status: None,
            policy: None,
            muted: true,
            enabled: true,
            new_project: None,
            depth: 1,
            badge: None,
        });
        if open {
            for (index, depth) in workers {
                output.push(self.session(*index, *depth, self.member_badge(*index)));
            }
        }
    }
}

impl crate::app::Workspace {
    /// The All hosts scope is offered when the workspace knows more than one host.
    pub(crate) fn overview_available(&self) -> bool {
        self.inventory.len() > 1
    }

    /// The sidebar shows the All hosts overview.
    pub(crate) fn overview_shown(&self, cx: &gpui::App) -> bool {
        self.overview_available()
            && cx
                .try_global::<Settings>()
                .is_some_and(|settings| settings.all_hosts)
    }

    pub(crate) fn set_overview_scope(&mut self, all_hosts: bool, cx: &mut gpui::Context<Self>) {
        if cx
            .try_global::<Settings>()
            .is_some_and(|settings| settings.all_hosts == all_hosts)
        {
            return;
        }
        self.tree_cursor = None;
        if all_hosts {
            self.load_overview_history(cx);
        }
        let save = crate::app::overview::change(cx, move |settings| settings.all_hosts = all_hosts);
        cx.spawn(async move |this, cx| {
            if let Err(e) = save.await {
                let _ = this.update(cx, |s, cx| {
                    s.error = Some(format!("Could not save the sidebar scope: {e}"));
                    cx.notify();
                });
            }
        })
        .detach();
        self.fleet_changed(cx);
    }

    /// While the overview is shown, rebuild its rows every minute, so ages and
    /// the idle window follow the clock on a quiet fleet. The clock stops at
    /// the first minute the overview is no longer shown.
    pub(crate) fn run_overview_clock(&mut self, cx: &mut gpui::Context<Self>) {
        if self.overview_clock {
            return;
        }
        self.overview_clock = true;
        cx.spawn(async move |this, cx| {
            loop {
                let into = 60 - chrono::Local::now().timestamp().rem_euclid(60);
                cx.background_executor()
                    .timer(std::time::Duration::from_secs(into as u64))
                    .await;
                let running = this.update(cx, |s, cx| {
                    if s.overview_shown(cx) {
                        if s.window_active {
                            s.refresh_overview_history(REFRESH, cx);
                        }
                        s.fleet_changed(cx);
                        true
                    } else {
                        s.overview_clock = false;
                        false
                    }
                });
                if !matches!(running, Ok(true)) {
                    return;
                }
            }
        })
        .detach();
    }

    /// Read every host's saved sessions, so RECENT is not limited to the
    /// sessions a host reports live. Each host limits how often it rescans.
    pub(crate) fn load_overview_history(&mut self, cx: &mut gpui::Context<Self>) {
        for host in self.inventory.values() {
            host.update(cx, |inv, cx| inv.load_saved(cx));
        }
    }

    /// Rescan the saved history of each included, online host whose last
    /// scan is at least `every` old. Catalog events carry only the sessions a
    /// host owns, so a terminal session started or resumed meanwhile reaches
    /// RECENT only through a scan.
    pub(crate) fn refresh_overview_history(
        &mut self,
        every: std::time::Duration,
        cx: &mut gpui::Context<Self>,
    ) {
        let settings = cx.try_global::<Settings>().cloned().unwrap_or_default();
        for (id, host) in &self.inventory {
            let inv = host.read(cx);
            if history_due(
                settings.includes(id),
                inv.online,
                inv.scanning,
                inv.scan_started.map(|at| at.elapsed()),
                every,
            ) {
                host.update(cx, |inv, cx| inv.load_saved(cx));
            }
        }
    }

    /// While the overview is shown, ask once for the saved history of a host
    /// paired since it opened. An offline host scans when it connects, and a
    /// reconnecting host keeps its earlier request.
    pub(crate) fn load_new_overview_history(&mut self, cx: &mut gpui::Context<Self>) {
        for host in self.inventory.values() {
            if needs_history(host.read(cx)) {
                host.update(cx, |inv, cx| inv.load_saved(cx));
            }
        }
    }

    /// The overview's rows. The Host that is drawing passes its own sidebar
    /// state, as it cannot be read while it renders.
    pub(crate) fn overview_rows(
        &self,
        current: Option<(&Option<String>, &SidebarState)>,
        cx: &gpui::App,
    ) -> Vec<TreeRow> {
        let settings = cx.try_global::<Settings>().cloned().unwrap_or_default();
        let filter = self.overview_filter.read(cx).value().to_string();
        let inputs = self
            .inventory
            .iter()
            .map(|(id, entry)| {
                let inventory = entry.read(cx);
                let sidebar = match current {
                    Some((drawing, sidebar)) if drawing == id => sidebar,
                    _ => match id {
                        Some(id) => self.hosts.get(id),
                        None => self.local.as_ref(),
                    }
                    .map_or(&inventory.saved_sidebar, |view| {
                        view.read(cx).sidebar_state()
                    }),
                };
                Input {
                    id: id.clone(),
                    registration: entry.entity_id(),
                    name: self.host_name(id, cx),
                    inventory,
                    sidebar,
                }
            })
            .collect();
        rows(
            inputs,
            &settings,
            &self.overview_open,
            &filter,
            chrono::Local::now().timestamp(),
            Palette::get(cx),
        )
    }

    /// Enter in the overview's filter opens its first session.
    pub(crate) fn open_first_overview_row(
        &mut self,
        w: &mut gpui::Window,
        cx: &mut gpui::Context<Self>,
    ) {
        if let Some(target) = enter_target(&self.overview_rows(None, cx)) {
            self.open_overview_row(&target, w, cx);
        }
    }

    /// Open a session listed in the overview. The host it is on may have been
    /// left in a project hub, which would replace the overview in the
    /// sidebar; it returns to Home, so the overview, with its filter, scroll
    /// and expanded leads, stays in view. A host shown for the first time
    /// starts at Home.
    pub(crate) fn open_overview_row(
        &mut self,
        target: &Destination,
        w: &mut gpui::Window,
        cx: &mut gpui::Context<Self>,
    ) {
        if !self.reachable(target, cx) {
            return;
        }
        self.open_destination(target, w, cx);
        if self.active == target.host
            && let Some(view) = self.visible_host().cloned()
        {
            view.update(cx, |view, cx| view.leave_project_for_overview(w, cx));
        }
    }

    /// Show a host's ordinary Home and leave the All hosts scope.
    pub(crate) fn show_host_home(
        &mut self,
        host: &Option<String>,
        registration: EntityId,
        w: &mut gpui::Window,
        cx: &mut gpui::Context<Self>,
    ) {
        let Some(entry) = self
            .inventory
            .get(host)
            .filter(|entry| entry.entity_id() == registration)
            .cloned()
        else {
            return;
        };
        match entry.read(cx).link.remote().cloned() {
            Some(saved) => self.select(saved, w, cx),
            None if self.local.is_some() => {
                self.set_active(None);
                self.close_hosts(cx);
                self.page = None;
            }
            None => return,
        }
        // A host this window has not shown yet may first ask for a folder.
        // Until it is active, the overview stays as it was.
        if &self.active != host {
            cx.notify();
            return;
        }
        self.set_overview_scope(false, cx);
        if let Some(view) = self.visible_host().cloned() {
            view.update(cx, |view, cx| view.show_home(w, cx));
        }
        cx.notify();
    }
}

impl crate::app::Workspace {
    /// The hosts the overview can include, as Settings lists them: in the
    /// operator's order, and otherwise this computer first, then by name.
    pub(crate) fn overview_hosts(&self, cx: &gpui::App) -> Vec<(Option<String>, String)> {
        let mut hosts: Vec<_> = self
            .inventory
            .keys()
            .map(|id| (id.clone(), self.host_name(id, cx)))
            .collect();
        hosts.sort_by_cached_key(|(id, name)| (id.is_some(), name.to_lowercase(), id.clone()));
        crate::app::overview::ordered(cx, hosts, |(id, _)| id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::CatalogEvent;
    use ox_desk_core::{host_protocol::SessionView, runtime::Runtime, store::Route};

    const NOW: i64 = 1_800_000_000;
    const HOUR: i64 = 3600;

    fn scope() -> Scope {
        Scope {
            project: "/repo".into(),
            route: Route::CODEX_SUBSCRIPTION,
        }
    }

    fn view(id: &str, title: &str, status: &str, updated_at: i64) -> SessionView {
        SessionView {
            id: id.into(),
            title: title.into(),
            parent: None,
            status: status.into(),
            updated_at,
            capabilities: vec!["open".into()],
            detail: serde_json::json!({"row": {
                "id": id, "cwd": "/repo", "modelProvider": "fixture", "updatedAt": updated_at
            }}),
        }
    }

    /// A worker whose lead is `lead` on the host `host`, or on its own host.
    fn worker(id: &str, title: &str, status: &str, lead: &str, host: Option<&str>) -> SessionView {
        let mut view = view(id, title, status, NOW - 60);
        let mut origin = serde_json::to_value(crate::session_forest::worker_stamp(
            Runtime::Codex,
            Runtime::Codex,
        ))
        .unwrap();
        origin["parent"]["session"] = lead.into();
        origin["parent"]["scope"] = serde_json::to_value(scope()).unwrap();
        if let Some(host) = host {
            origin["linked"] = serde_json::json!({
                "host": host, "device": "phone", "request_id": "job",
                "parent": origin["parent"].clone(),
                "verified_level": "read", "link_ceiling": "read"
            });
        }
        view.parent = Some(lead.into());
        view.detail["origin"] = origin;
        view.detail["worker"] = true.into();
        view
    }

    fn host(views: Vec<SessionView>, waiting: &[&str]) -> Inventory {
        let mut inv = Inventory::default();
        inv.receive(CatalogEvent::Reset);
        inv.receive(CatalogEvent::Replace(scope(), views));
        inv.receive(CatalogEvent::Waiting(
            scope(),
            waiting.iter().map(|id| (*id).to_owned()).collect(),
        ));
        inv
    }

    struct Fixture {
        hosts: Vec<(Option<String>, Inventory)>,
        sidebar: SidebarState,
        settings: Settings,
        open: HashSet<Destination>,
    }

    impl Fixture {
        fn new(hosts: Vec<(&str, Inventory)>) -> Self {
            Self {
                hosts: hosts
                    .into_iter()
                    .map(|(name, inv)| (Some(name.to_owned()), inv))
                    .collect(),
                sidebar: SidebarState::default(),
                settings: Settings::default(),
                open: HashSet::new(),
            }
        }

        fn rows(&self, filter: &str) -> Vec<TreeRow> {
            let inputs = self
                .hosts
                .iter()
                .enumerate()
                .map(|(i, (id, inv))| Input {
                    id: id.clone(),
                    registration: (i as u64 + 1).into(),
                    name: id.clone().unwrap_or_else(|| "This computer".into()),
                    inventory: inv,
                    sidebar: &self.sidebar,
                })
                .collect();
            rows(
                inputs,
                &self.settings,
                &self.open,
                filter,
                NOW,
                Palette::house(false),
            )
        }

        fn shape(&self, filter: &str) -> Vec<String> {
            shape(&self.rows(filter))
        }
    }

    fn shape(rows: &[TreeRow]) -> Vec<String> {
        rows.iter()
            .map(|row| {
                let indent = "  ".repeat(row.depth);
                match &row.action {
                    Action::Band => format!("# {}", row.title),
                    Action::Session(_) => format!(
                        "{indent}{} [{}]",
                        row.title,
                        row.badge.as_ref().map_or("", |(badge, _)| badge.as_str())
                    ),
                    Action::Workers(_, open) => {
                        format!("{indent}{} {}", if *open { "▾" } else { "▸" }, row.title)
                    }
                    Action::HostHome => format!("> {} ({})", row.title, row.detail),
                    _ => format!("? {}", row.title),
                }
            })
            .collect()
    }

    #[test]
    fn identical_session_ids_on_two_hosts_stay_on_their_host() {
        let fixture = Fixture::new(vec![
            (
                "alpha",
                host(
                    vec![
                        view("same", "Alpha waits", "waiting", NOW),
                        view("twin", "Alpha runs", "running", NOW),
                    ],
                    &["same"],
                ),
            ),
            (
                "beta",
                host(
                    vec![
                        view("same", "Beta waits", "waiting", NOW),
                        view("twin", "Beta idles", "idle", NOW - 2 * HOUR),
                    ],
                    &["same"],
                ),
            ),
        ]);
        let rows = fixture.rows("");
        assert_eq!(
            shape(&rows),
            [
                "# Needs you · 2",
                "Alpha waits [alpha]",
                "Beta waits [beta]",
                "# alpha · online",
                "Alpha runs [LIVE]",
                "> All on alpha › ()",
                "# beta · online",
                "Beta idles [2h]",
                "> All on beta › ()",
            ]
        );
        let ids: HashSet<_> = rows.iter().map(TreeRow::id).collect();
        assert_eq!(ids.len(), rows.len(), "every row has its own cursor id");
        let Action::Session(first) = &rows[1].action else {
            panic!("a session row")
        };
        let Action::Session(second) = &rows[2].action else {
            panic!("a session row")
        };
        assert_eq!(first.scope, second.scope);
        assert_eq!(first.thread, second.thread);
        assert_eq!(first.host.as_deref(), Some("alpha"));
        assert_eq!(second.host.as_deref(), Some("beta"));
        assert_ne!(first.registration, second.registration);
    }

    #[test]
    fn a_waiting_worker_on_another_host_promotes_its_lead() {
        let fixture = Fixture::new(vec![
            (
                "alpha",
                host(
                    vec![view("lead", "Lead", "idle", NOW - 30 * 24 * HOUR)],
                    &[],
                ),
            ),
            (
                "beta",
                host(
                    vec![
                        worker("w1", "Review", "waiting", "lead", Some("alpha")),
                        worker("w2", "Tests", "idle", "lead", Some("alpha")),
                        view("own", "Own work", "idle", NOW - HOUR),
                    ],
                    &["w1"],
                ),
            ),
        ]);
        let rows = fixture.rows("");
        assert_eq!(
            shape(&rows),
            [
                "# Needs you · 1",
                "Lead [alpha]",
                "  Review [NEEDS YOU]",
                "  ▸ 1 worker",
                "# alpha · online",
                "> All on alpha › ()",
                "# beta · online",
                "Own work [1h]",
                "> All on beta › ()",
            ]
        );
        assert!(rows[1].detail.starts_with("Worker needs you · "));
        let Action::Session(worker) = &rows[2].action else {
            panic!("the waiting worker opens directly")
        };
        assert_eq!(worker.host.as_deref(), Some("beta"));
        // Enter in the filter opens the worker that needs you, not its lead.
        let target = enter_target(&rows).expect("a session to open");
        assert_eq!(target.thread.as_deref(), Some("w1"));
        assert_eq!(target.host.as_deref(), Some("beta"));
        // Without a waiting worker, Enter opens the first row.
        let plain = Fixture::new(vec![(
            "alpha",
            host(vec![view("own", "Own work", "running", NOW)], &[]),
        )]);
        assert_eq!(
            enter_target(&plain.rows("")).unwrap().thread.as_deref(),
            Some("own")
        );

        // Expanding the lead shows every worker under it, in place.
        let mut fixture = fixture;
        let Action::Workers(lead, false) = &rows[3].action else {
            panic!("a collapsed worker count")
        };
        fixture.open.insert(lead.clone());
        assert_eq!(
            fixture.shape("")[1..5],
            [
                "Lead [alpha]",
                "  ▾ 2 workers",
                "  Review [NEEDS YOU]",
                "  Tests [1m]"
            ]
        );
    }

    #[test]
    fn history_is_due_for_included_online_hosts_after_the_interval() {
        use std::time::Duration;
        let minute = Duration::from_secs(60);
        assert!(history_due(true, true, false, None, REFRESH));
        assert!(history_due(true, true, false, Some(REFRESH), REFRESH));
        assert!(!history_due(
            true,
            true,
            false,
            Some(REFRESH - minute),
            REFRESH
        ));
        assert!(history_due(true, true, false, Some(2 * minute), ON_RETURN));
        // Excluded, offline and already scanning hosts are left alone.
        assert!(!history_due(false, true, false, None, REFRESH));
        assert!(!history_due(true, false, false, None, REFRESH));
        assert!(!history_due(true, true, true, Some(10 * REFRESH), REFRESH));
    }

    #[test]
    fn only_a_host_that_has_not_asked_for_its_history_asks() {
        let mut fresh = Inventory::default();
        assert!(needs_history(&fresh));
        // An offline host records the request and scans when it connects.
        fresh.scan_requested = true;
        assert!(!needs_history(&fresh));
        // A host paired while the overview is shown is a new inventory.
        assert!(needs_history(&host(vec![], &[])));
    }

    #[test]
    fn a_nested_waiting_worker_keeps_its_chain_of_leads() {
        let fixture = Fixture::new(vec![(
            "alpha",
            host(
                vec![
                    view("a", "Lead A", "idle", NOW - HOUR),
                    worker("b", "Worker B", "idle", "a", None),
                    worker("c", "Worker C", "waiting", "b", None),
                    worker("d", "Worker D", "idle", "a", None),
                ],
                &["c"],
            ),
        )]);
        let rows = fixture.rows("");
        assert_eq!(
            shape(&rows),
            [
                "# Needs you · 1",
                "Lead A [alpha]",
                "  Worker B [1m]",
                "    Worker C [NEEDS YOU]",
                "  ▸ 1 worker",
                "# alpha · online",
                "> All on alpha › ()",
            ]
        );
        // Enter opens C, the worker that needs you, not its leads.
        assert_eq!(enter_target(&rows).unwrap().thread.as_deref(), Some("c"));
        // Expanded, every worker is listed once at its own depth.
        let mut fixture = fixture;
        let Action::Workers(lead, false) = &rows[4].action else {
            panic!("a collapsed worker count")
        };
        fixture.open.insert(lead.clone());
        assert_eq!(
            fixture.shape("")[1..6],
            [
                "Lead A [alpha]",
                "  ▾ 3 workers",
                "  Worker B [1m]",
                "    Worker C [NEEDS YOU]",
                "  Worker D [1m]",
            ]
        );
        // A filter for C reveals the same chain.
        assert_eq!(
            fixture.shape("worker c")[..4],
            [
                "# Needs you · 1",
                "Lead A [alpha]",
                "  Worker B [1m]",
                "    Worker C [NEEDS YOU]",
            ]
        );
    }

    #[test]
    fn a_worker_without_its_lead_is_listed_only_when_it_needs_you() {
        let fixture = Fixture::new(vec![(
            "alpha",
            host(
                vec![
                    worker("w1", "Waiting worker", "waiting", "gone", None),
                    worker("w2", "Running worker", "running", "gone", None),
                    worker("w3", "Idle worker", "idle", "gone", None),
                ],
                &["w1"],
            ),
        )]);
        let rows = fixture.rows("");
        assert_eq!(
            shape(&rows),
            [
                "# Needs you · 1",
                "Waiting worker [alpha]",
                "# alpha · online",
                "> All on alpha › (2 workers without a visible lead)",
            ]
        );
        assert!(rows[1].detail.starts_with("No visible lead · Worker · "));
    }

    #[test]
    fn an_offline_host_stays_listed_with_its_saved_rows() {
        let mut beta = host(
            vec![
                view("recent", "Saved work", "running", NOW - HOUR),
                view("stale", "Waited before", "waiting", NOW - 2 * HOUR),
            ],
            &["stale"],
        );
        beta.receive(CatalogEvent::Disconnected(
            std::io::ErrorKind::ConnectionReset,
        ));
        let gone = {
            let mut inv = Inventory::default();
            inv.receive(CatalogEvent::Disconnected(
                std::io::ErrorKind::ConnectionReset,
            ));
            inv
        };
        // A host whose catalog has not answered yet is connecting, not offline.
        let fixture = Fixture::new(vec![
            ("alpha", host(vec![], &[])),
            ("beta", beta),
            ("gamma", gone),
            ("delta", Inventory::default()),
        ]);
        let rows = fixture.rows("");
        assert_eq!(
            shape(&rows),
            [
                "# alpha · online",
                "# beta · offline",
                "Saved work [SAVED]",
                "Waited before [SAVED]",
                "> All on beta › ()",
                "# delta · connecting",
                "# gamma · offline",
            ]
        );
        assert!(!rows[2].enabled && rows[2].muted);
        assert!(rows[2].detail.ends_with("· 1h"));
    }

    #[test]
    fn excluded_hosts_are_left_out_and_hosts_keep_a_stable_order() {
        let mut fixture = Fixture::new(vec![
            (
                "gamma",
                host(vec![view("c", "On gamma", "running", NOW)], &[]),
            ),
            (
                "beta",
                host(vec![view("b", "On beta", "waiting", NOW)], &["b"]),
            ),
            (
                "alpha",
                host(vec![view("a", "On alpha", "running", NOW)], &[]),
            ),
        ]);
        // This computer comes first even though its name sorts last; the
        // rest follow by name. Which host is active plays no part.
        fixture.hosts.push((
            None,
            host(vec![view("l", "On this computer", "running", NOW)], &[]),
        ));
        assert_eq!(
            fixture.shape(""),
            [
                "# Needs you · 1",
                "On beta [beta]",
                "# This computer · online",
                "On this computer [LIVE]",
                "> All on This computer › ()",
                "# alpha · online",
                "On alpha [LIVE]",
                "> All on alpha › ()",
                "# beta · online",
                "> All on beta › ()",
                "# gamma · online",
                "On gamma [LIVE]",
                "> All on gamma › ()",
            ]
        );
        fixture.settings.excluded.insert("beta".into());
        fixture.settings.excluded.insert("local".into());
        assert_eq!(
            fixture.shape(""),
            [
                "# alpha · online",
                "On alpha [LIVE]",
                "> All on alpha › ()",
                "# gamma · online",
                "On gamma [LIVE]",
                "> All on gamma › ()",
            ]
        );
    }

    #[test]
    fn a_saved_order_places_host_groups_and_the_needs_you_band() {
        let mut fixture = Fixture::new(vec![
            (
                "gamma",
                host(vec![view("c", "On gamma", "waiting", NOW)], &["c"]),
            ),
            (
                "beta",
                host(vec![view("b", "On beta", "running", NOW)], &[]),
            ),
            (
                "alpha",
                host(vec![view("a", "On alpha", "waiting", NOW)], &["a"]),
            ),
        ]);
        fixture.hosts.push((
            None,
            host(vec![view("l", "On this computer", "running", NOW)], &[]),
        ));
        // gamma, then this computer; alpha and beta are not named and follow
        // in today's order. A name of a removed host leaves no gap.
        fixture.settings.order = vec!["gamma".into(), "removed".into(), "local".into()];
        let ordered = [
            "# Needs you · 2",
            "On gamma [gamma]",
            "On alpha [alpha]",
            "# gamma · online",
            "> All on gamma › ()",
            "# This computer · online",
            "On this computer [LIVE]",
            "> All on This computer › ()",
            "# alpha · online",
            "> All on alpha › ()",
            "# beta · online",
            "On beta [LIVE]",
            "> All on beta › ()",
        ];
        assert_eq!(fixture.shape(""), ordered);
        // The order the inventory gives the hosts in plays no part.
        fixture.hosts.reverse();
        assert_eq!(fixture.shape(""), ordered);
        // An excluded host stays out even when the order names it.
        fixture.settings.excluded.insert("gamma".into());
        assert_eq!(
            fixture.shape(""),
            [
                "# Needs you · 1",
                "On alpha [alpha]",
                "# This computer · online",
                "On this computer [LIVE]",
                "> All on This computer › ()",
                "# alpha · online",
                "> All on alpha › ()",
                "# beta · online",
                "On beta [LIVE]",
                "> All on beta › ()",
            ]
        );
    }

    #[test]
    fn rows_keep_their_place_when_sessions_update() {
        let views = |times: [i64; 3]| {
            vec![
                view("c", "Third", "running", times[0]),
                view("a", "First", "running", times[1]),
                view("b", "Second", "waiting", times[2]),
                view("d", "Fourth", "waiting", times[0]),
            ]
        };
        let before = Fixture::new(vec![(
            "alpha",
            host(views([NOW - 30, NOW - 20, NOW - 10]), &["b", "d"]),
        )]);
        let after = Fixture::new(vec![(
            "alpha",
            host(views([NOW, NOW - 500, NOW - 5]), &["b", "d"]),
        )]);
        assert_eq!(
            before.shape(""),
            [
                "# Needs you · 2",
                "Second [alpha]",
                "Fourth [alpha]",
                "# alpha · online",
                "First [LIVE]",
                "Third [LIVE]",
                "> All on alpha › ()",
            ]
        );
        assert_eq!(after.shape(""), before.shape(""));

        // Recent rows are newest first and capped per host; the rest are older.
        let mut idle = Fixture::new(vec![(
            "alpha",
            host(
                (0..5)
                    .map(|i| {
                        view(
                            &format!("s{i}"),
                            &format!("Idle {i}"),
                            "idle",
                            NOW - i * HOUR,
                        )
                    })
                    .chain([view("old", "Old", "idle", NOW - 48 * HOUR)])
                    .collect(),
                &[],
            ),
        )]);
        assert_eq!(
            idle.shape(""),
            [
                "# alpha · online",
                "Idle 0 [now]",
                "Idle 1 [1h]",
                "Idle 2 [2h]",
                "> All on alpha › (3 older)",
            ]
        );
        idle.settings.limits = ox_desk_core::overview::Limits::from_persisted(Some(3600), Some(0));
        // Nothing to show collapses the host to its header.
        assert_eq!(idle.shape(""), ["# alpha · online"]);
    }

    #[test]
    fn the_filter_narrows_rows_and_reveals_matching_workers() {
        let fixture = Fixture::new(vec![
            (
                "alpha",
                host(
                    vec![
                        view("lead", "Ship release", "running", NOW),
                        worker("w1", "Review diff", "idle", "lead", None),
                        worker("w2", "Run tests", "idle", "lead", None),
                        view("other", "Fix typo", "idle", NOW - HOUR),
                    ],
                    &[],
                ),
            ),
            ("beta", host(vec![view("b", "Fix build", "idle", NOW)], &[])),
        ]);
        assert_eq!(
            fixture.shape("review"),
            [
                "# alpha · online",
                "Ship release [LIVE]",
                "  Review diff [1m]",
                "> All on alpha › ()",
            ]
        );
        assert_eq!(
            fixture.shape("fix"),
            [
                "# alpha · online",
                "Fix typo [1h]",
                "> All on alpha › ()",
                "# beta · online",
                "Fix build [now]",
                "> All on beta › ()",
            ]
        );
        assert_eq!(
            fixture.shape("fix @beta"),
            ["# beta · online", "Fix build [now]", "> All on beta › ()",]
        );
        // Capitals match as the other session filters do.
        assert_eq!(fixture.shape("Fix @Beta"), fixture.shape("fix @beta"));
        assert_eq!(fixture.shape("Review"), fixture.shape("review"));
        assert_eq!(
            fixture.shape("is:running"),
            [
                "# alpha · online",
                "Ship release [LIVE]",
                "> All on alpha › ()",
            ]
        );
        assert!(fixture.shape("nothing like this").is_empty());
        // Without a filter the workers are counted under their lead.
        assert_eq!(
            fixture.shape("")[1..3],
            ["Ship release [LIVE]", "  ▸ 2 workers"]
        );
    }
}
