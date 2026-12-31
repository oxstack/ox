//! Home's All hosts scope: the overview across every included paired host,
//! the live session-list watch it keeps on each other host while it is on
//! screen, and its Settings screen.
//!
//! The rows come from `crate::all_hosts`, which calls the shared
//! `ox_desk_core::overview` selector. The current host reads from the
//! existing `Catalog` and history; every other included host follows one
//! `WatchCatalog` link of its own, and shows the copy Home saved at its last
//! visit until that list arrives. Watches run only while the overview is on
//! screen and the window is active, like the fleet's polls on the Hosts tab.
use super::{
    Mobile, Screen, button, column, fleet, remote, scroll,
    scroll_rows::{ScrollRows, mobile_list},
};
use crate::{
    all_hosts::{
        self as pure, Connection, Edges, HostInput, Preferences, Row, RowKey, ScopeChoice,
    },
    arcade::{self, Palette, Tone},
    catalog,
    defined_projects::{self as defined, Recent, Status},
    launch_cache::LaunchCache,
    preferences, settings_ui,
};
use gpui::{
    App, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, StatefulInteractiveElement as _, Styled as _, Task, Window, div,
    prelude::FluentBuilder, px, rgb,
};
use gpui_component::{ActiveTheme as _, Disableable as _, button::ButtonVariants as _};
use ox_desk_core::{
    home_scene::Fleet,
    host_protocol::{Project, Scope},
    live_catalog::ActivityCounts,
    overview::{IDLE_ROWS, IDLE_WINDOWS},
};
use std::{
    collections::{HashMap, HashSet},
    io,
    time::{Duration, Instant},
};

/// How long an unreachable or outdated host waits before it is asked again,
/// the fleet's poll interval.
const RETRY: Duration = Duration::from_secs(30);
/// How long a host whose list stopped waits before it is followed again.
const RECONNECT: Duration = Duration::from_secs(5);

pub(super) struct Overview {
    pub(super) prefs: Preferences,
    pub(super) hunt: ox_desk_core::home_scene::Hunt,
    feeds: HashMap<String, Feed>,
    host_ids: crate::linked_worker_open::HostIds,
    order: pure::Order,
    /// One-line hosts whose explanation is shown, by pairing.
    notes_open: HashSet<String>,
    /// Whether the Home toolbar is expanded.
    pub(super) more_open: bool,
    /// The screen showing the host order editor (Hosts or Settings › All
    /// hosts overview), if any. Another screen shows its ordinary list.
    pub(super) reorder: Option<Screen>,
    /// Bumped whenever a watch starts or stops, so a completion from a
    /// stopped watch finds a different generation and is dropped.
    generation: u64,
    /// Bumped whenever anything the rows are built from changes.
    revision: u64,
    built: Option<Built>,
    list: ScrollRows<RowKey>,
    hosts_read: Option<Task<()>>,
    /// Whether the paired host list has been read since launch. Until it
    /// has, a saved All hosts scope shows the overview rather than one
    /// host's Home that would be replaced a moment later.
    hosts_known: bool,
    /// The simulator fixture: nothing is read or watched.
    pub(super) fixture: bool,
}

impl Default for Overview {
    fn default() -> Self {
        Self {
            prefs: preferences::load_all_hosts(),
            hunt: Default::default(),
            feeds: HashMap::new(),
            host_ids: Default::default(),
            order: pure::Order::default(),
            notes_open: HashSet::new(),
            more_open: false,
            reorder: None,
            generation: 0,
            revision: 0,
            built: None,
            list: ScrollRows::new(None),
            hosts_read: None,
            hosts_known: false,
            fixture: false,
        }
    }
}

struct Built {
    key: BuildKey,
    hosts: Vec<HostInput>,
    rows: Vec<Row>,
}

/// Everything the rows are selected from. A change of any of it selects
/// them again; so does a new minute, as threads age out of the window.
#[derive(PartialEq)]
struct BuildKey {
    activity: u64,
    revision: u64,
    query: gpui::SharedString,
    minute: i64,
    pairing: Option<String>,
    host_name: Option<String>,
    catalog: (bool, bool, bool),
    hosts: Vec<(String, Option<String>, bool)>,
}

/// One other host's part of the overview.
#[derive(Default)]
struct Feed {
    generation: u64,
    connection: Option<Connection>,
    /// Its list: live, the last one seen live, or a saved copy.
    sessions: pure::HostSessions,
    /// The saved copy's project names, for the rows' subtitles.
    projects: Vec<Project>,
    saved_read: bool,
    counts: Option<ActivityCounts>,
    note: Option<String>,
    /// When the overview last stopped following it.
    paused_at: Option<Instant>,
    task: Option<Task<()>>,
}

impl Feed {
    /// Stop following the host. What it showed live stays, with its state,
    /// until the next snapshot replaces it.
    fn pause(&mut self, now_ms: i64) {
        self.task = None;
        self.sessions.pause(now_ms);
        self.connection = None;
        self.paused_at = Some(Instant::now());
    }
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_millis() as i64)
}

enum Started {
    Watch(remote::CatalogWatch),
    Outdated(String, Option<ActivityCounts>),
}

impl Mobile {
    pub(crate) fn remember_catalog_host(&mut self, id: Option<&str>) {
        if let Some(pairing) = self.pairing.as_deref() {
            self.overview.host_ids.observe(pairing, id);
        }
    }

    pub(super) fn linked_lead_label(
        &self,
        parent: Option<&crate::session_tree::ParentLookup>,
    ) -> Option<String> {
        let crate::session_tree::ParentLookup::LinkedHost { host } = parent? else {
            return None;
        };
        let paired = self
            .hosts
            .iter()
            .filter(|h| !h.legacy)
            .filter_map(|h| Some((h.pairing.as_str(), h.name.as_deref()?)));
        self.overview
            .host_ids
            .name(host, paired)
            .map(|name| format!("Lead on {name}"))
    }

    fn openable_hosts(&self) -> usize {
        self.hosts.iter().filter(|host| !host.legacy).count()
    }

    /// Whether the Hosts tab can offer the combined view.
    pub(super) fn all_hosts_offered(&self) -> bool {
        pure::scope_offered(self.overview.prefs.scope(), self.known_hosts())
    }

    /// How many paired hosts can be opened, once the list has been read.
    fn known_hosts(&self) -> Option<usize> {
        self.overview.hosts_known.then(|| self.openable_hosts())
    }

    /// The paired host list was read, here or by the Hosts tab.
    pub(super) fn overview_hosts_read(&mut self) {
        self.overview
            .host_ids
            .retain(|key| self.hosts.iter().any(|h| h.pairing == key));
        if !self.overview.hosts_known {
            self.overview.hosts_known = true;
            self.overview.revision += 1;
        }
    }

    /// Whether Home shows the All hosts overview instead of the host's Home.
    pub(super) fn all_hosts_selected(&self) -> bool {
        pure::shows_overview(self.overview.prefs.scope(), self.known_hosts())
    }

    /// Whether the Home list in front already shows its first row.
    pub(super) fn home_at_top(&self) -> bool {
        let list = if self.all_hosts_selected() {
            &self.overview.list.list
        } else {
            self.projects_ui.home_scroll()
        };
        let top = list.logical_scroll_top();
        top.item_ix == 0 && top.offset_in_item <= px(1.)
    }

    pub(super) fn reveal_home_header(&mut self) {
        if self.all_hosts_selected() {
            self.overview.list.scroll_to_start();
        } else {
            self.scroll_home_to_start();
        }
    }

    pub(super) fn toggle_home_scene(&mut self, cx: &mut Context<Self>) {
        self.overview.prefs.toggle_scene();
        self.save_all_hosts_preferences();
        if self.overview.prefs.scene() {
            self.reveal_home_header();
        }
        cx.notify();
    }

    /// The threads the Home scene lights a screen for, on the hosts this Home lists. A host
    /// that is offline adds nothing: its last answer may no longer be true.
    fn scene_fleet(&self) -> Fleet {
        let count =
            |rows: &[Recent], status| rows.iter().filter(|row| row.status == status).count();
        if !self.all_hosts_selected() {
            if !self.catalog.is_ready() {
                return Fleet::default();
            }
            return Fleet {
                live: count(self.projects_ui.activity(), Status::Live),
                waiting: self.current_host_waiting(),
            };
        }
        let mut fleet = Fleet::default();
        let hosts = self.overview.built.iter().flat_map(|built| &built.hosts);
        for host in hosts.filter(|host| host.connection == Connection::Online) {
            fleet.live += count(&host.rows, Status::Live);
            fleet.waiting += count(&host.rows, Status::NeedsApproval) + host.drafts;
        }
        fleet
    }

    pub(super) fn home_scene(
        &self,
        entity: &Entity<Self>,
        window: &Window,
        cx: &App,
    ) -> Option<gpui::Div> {
        if !self.overview.prefs.scene() {
            return None;
        }
        let view = entity.downgrade();
        // Past a phone's width the picture stops growing instead of stretching.
        let height = (window.viewport_size().width * 0.34).clamp(px(92.), px(140.));
        Some(
            arcade::home_scene::postcard(
                Palette::get(cx),
                self.overview.hunt,
                self.scene_fleet(),
                move |zone, _, cx| {
                    let _ = view.update(cx, |app, cx| {
                        if app.overview.hunt.tap(zone) {
                            arcade::haptics::trigger(if app.overview.hunt.target().is_none() {
                                arcade::haptics::Haptic::Success
                            } else {
                                arcade::haptics::Haptic::Light
                            });
                            cx.notify();
                        }
                    });
                },
            )
            .h(height)
            .max_w(height * 3.2)
            .mx_auto(),
        )
    }

    pub(super) fn save_all_hosts_preferences(&mut self) {
        if self.overview.fixture {
            return;
        }
        self.error = preferences::save_all_hosts(&self.overview.prefs)
            .err()
            .map(|_| "Could not save the All hosts choice for the next launch.".into());
    }

    pub(super) fn peer_mission_sources(
        &self,
    ) -> Vec<crate::mission_control_model::MissionHostSource<'_>> {
        let mut out = Vec::new();
        for host in self.ordered_hosts() {
            if host.legacy
                || Some(host.pairing.as_str()) == self.pairing.as_deref()
                || !self.overview.prefs.includes(&host.pairing)
            {
                continue;
            }
            if let Some(feed) = self.overview.feeds.get(&host.pairing)
                && (matches!(
                    feed.connection,
                    Some(Connection::Online | Connection::Connecting)
                ) || (feed.connection.is_none() && feed.paused_at.is_some()))
                && let Some(live) = feed.sessions.live()
            {
                let name = host.name.clone().unwrap_or_else(|| host.pairing.clone());
                out.push(crate::mission_control_model::MissionHostSource {
                    pairing: Some(host.pairing.clone()),
                    host_name: name,
                    live,
                    saved_history: feed.sessions.saved_history(),
                });
            }
        }
        out
    }

    /// Resolve a remote `PlanOption` host (`host_id` UUID or unique paired display name)
    /// to an openable paired host on this device.
    pub(super) fn resolve_paired_host_for_plan(
        &self,
        option: &ox_desk_core::planner::PlanOption,
    ) -> Option<String> {
        let eligible = || {
            self.hosts
                .iter()
                .filter(|h| !h.legacy && Some(h.pairing.as_str()) != self.pairing.as_deref())
        };
        if let Some(host_id) = option.host_id.as_deref()
            && let Some(pairing) = self
                .overview
                .host_ids
                .pairing(host_id, eligible().map(|h| h.pairing.as_str()))
        {
            return Some(pairing.to_owned());
        }
        let target_name = option.host.trim();
        if target_name.is_empty() {
            return None;
        }
        let mut by_name = eligible().filter(|h| {
            h.name
                .as_deref()
                .is_some_and(|n| n.trim().eq_ignore_ascii_case(target_name))
        });
        let first = by_name.next()?;
        by_name.next().is_none().then(|| first.pairing.clone())
    }

    pub(super) fn set_home_scope(
        &mut self,
        scope: ScopeChoice,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.overview.prefs.scope() == scope {
            return;
        }
        self.overview.prefs.set_scope(scope);
        self.overview.more_open = false;
        self.scroll_home_to_start();
        self.save_all_hosts_preferences();
        self.overview.revision += 1;
        self.overview.list.scroll_to_start();
        self.projects_ui.invalidate_lists();
        self.sync_overview(window, cx);
        cx.notify();
    }

    /// Read the saved hosts to determine the Home view. Reads this phone's
    /// storage only.
    pub(super) fn read_overview_hosts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.overview.fixture {
            return;
        }
        let task = cx.background_spawn(async move { remote::hosts() });
        self.overview.hosts_read = Some(cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |app, window, cx| {
                let known = app.overview.hosts_known;
                app.overview_hosts_read();
                match result {
                    Ok(hosts) if app.hosts != hosts => {
                        app.hosts = hosts;
                        app.settle_host_list_extras();
                        if app.screen == Screen::Hosts {
                            app.watch_fleet(window, cx);
                        }
                        app.overview.revision += 1;
                    }
                    // Nothing changed, unless this was the first read.
                    _ if known => return,
                    _ => {}
                }
                app.sync_overview(window, cx);
                cx.notify();
            });
        }));
    }

    /// Stop every watch: the overview left the screen, the app went to the
    /// background or the current host is being replaced.
    pub(super) fn pause_overview(&mut self) {
        // Backgrounded or switching host: Home's More sheet and any host
        // order editor close, so neither is found open on return.
        self.overview.more_open = false;
        self.overview.reorder = None;
        if self.overview.fixture {
            return;
        }
        let now = now_ms();
        let mut paused = false;
        for feed in self.overview.feeds.values_mut() {
            if feed.task.is_some() {
                feed.pause(now);
                paused = true;
            }
        }
        if paused {
            self.overview.generation += 1;
            self.overview.revision += 1;
        }
    }

    /// The current host is being replaced. Its list, as the catalog last
    /// saw it, and the history Home read for it become its part of the
    /// overview, so it neither empties nor falls back to an older saved
    /// copy. Call before the catalog and Home forget them.
    pub(super) fn keep_departing_host(&mut self) {
        if self.overview.fixture {
            return;
        }
        let Some(pairing) = self.pairing.clone() else {
            return;
        };
        let live = self.catalog.take_live();
        let history = self.projects_ui.history().to_vec();
        if live.is_none() && history.is_empty() {
            return;
        }
        let projects = self.defined().to_vec();
        let feed = self.overview.feeds.entry(pairing).or_default();
        feed.task = None;
        feed.connection = None;
        feed.sessions.seed_departing(live, history, now_ms());
        if !projects.is_empty() {
            feed.projects = projects;
        }
        self.overview.revision += 1;
    }

    /// Start or stop the other hosts' watches to match what is on screen.
    pub(super) fn sync_overview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.overview.fixture {
            return;
        }
        let live_activity_fleet = {
            #[cfg(all(target_os = "ios", feature = "live-activity"))]
            {
                self.screen == Screen::Conversation && self.preview.is_some()
            }
            #[cfg(not(all(target_os = "ios", feature = "live-activity")))]
            {
                false
            }
        };
        let shown = (self.screen == Screen::Projects || live_activity_fleet)
            && self.all_hosts_selected()
            && window.is_window_active();
        let current = self.pairing.clone();
        let wanted: Vec<String> = if shown {
            self.hosts
                .iter()
                .filter(|host| {
                    !host.legacy
                        && current.as_deref() != Some(host.pairing.as_str())
                        && self.overview.prefs.includes(&host.pairing)
                })
                .map(|host| host.pairing.clone())
                .collect()
        } else {
            Vec::new()
        };
        // A host that is no longer paired leaves with everything it showed.
        let gone: Vec<String> = self
            .overview
            .feeds
            .keys()
            .filter(|pairing| !self.hosts.iter().any(|host| host.pairing == **pairing))
            .cloned()
            .collect();
        let mut changed = !gone.is_empty();
        // The current host reads through Activity's catalog. If it becomes
        // another host again, its feed starts from the copy Home saved.
        if let Some(current) = &current
            && self.overview.feeds.remove(current).is_some()
        {
            changed = true;
        }
        for pairing in gone {
            self.overview.feeds.remove(&pairing);
            self.overview.order.forget_host(&pairing);
            self.overview.notes_open.remove(&pairing);
        }
        let now = now_ms();
        let mut paused = false;
        for (pairing, feed) in &mut self.overview.feeds {
            if !wanted.contains(pairing) && feed.task.is_some() {
                feed.pause(now);
                paused = true;
            }
        }
        if paused {
            changed = true;
            self.overview.generation += 1;
            if self.screen != Screen::Hosts {
                // Only the current host's reads go on; the others' links close.
                remote::close_read_links(self.client.as_ref().map(|c| c.local_pairing_id()));
            }
        }
        for pairing in wanted {
            let running = self
                .overview
                .feeds
                .get(&pairing)
                .is_some_and(|feed| feed.task.is_some());
            if !running {
                self.start_feed(pairing, window, cx);
                changed = true;
            }
        }
        if changed {
            self.overview.revision += 1;
            cx.notify();
        }
    }

    /// Ask unreachable hosts again now, from Refresh.
    fn retry_overview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let offline: Vec<String> = self
            .overview
            .feeds
            .iter()
            .filter(|(_, feed)| {
                feed.task.is_some()
                    && matches!(
                        feed.connection,
                        Some(Connection::Offline | Connection::Outdated)
                    )
            })
            .map(|(pairing, _)| pairing.clone())
            .collect();
        for pairing in offline {
            self.start_feed(pairing, window, cx);
        }
    }

    fn start_feed(&mut self, pairing: String, window: &mut Window, cx: &mut Context<Self>) {
        self.overview.generation += 1;
        let generation = self.overview.generation;
        let epoch = self.pairing_epoch;
        let feed = self.overview.feeds.entry(pairing.clone()).or_default();
        feed.generation = generation;
        feed.connection = Some(Connection::Connecting);
        let read_saved = !std::mem::replace(&mut feed.saved_read, true);
        let executor = cx.background_executor().clone();
        // Every completion checks that this is still the feed's watch and
        // that the current host has not changed under it.
        let current = move |app: &mut Mobile, pairing: &str| -> bool {
            app.pairing_epoch == epoch
                && app
                    .overview
                    .feeds
                    .get(pairing)
                    .is_some_and(|feed| feed.generation == generation)
        };
        let key = pairing.clone();
        let task = cx.spawn_in(window, async move |view, cx| {
            let pairing = key;
            if read_saved {
                let key = pairing.clone();
                let saved = executor
                    .spawn(async move {
                        let client = remote::paired_read_client(&key).ok()?;
                        LaunchCache::load(&key, client.local_pairing_id(), client.origin())
                    })
                    .await;
                let Ok(()) = view.update(cx, |app, cx| {
                    if !current(app, &pairing) {
                        return;
                    }
                    if let Some(saved) = saved
                        && let Some(feed) = app.overview.feeds.get_mut(&pairing)
                    {
                        if feed.projects.is_empty() {
                            feed.projects = saved.directory.defined.unwrap_or_default();
                        }
                        feed.sessions.seed_saved(saved.saved_at, saved.activity);
                        app.overview.revision += 1;
                        cx.notify();
                    }
                }) else {
                    return;
                };
            }
            loop {
                let key = pairing.clone();
                let started = executor
                    .spawn(async move {
                        let client = remote::paired_read_client(&key)?;
                        match remote::watch_catalog(client.clone()) {
                            Ok(watch) => Ok(Started::Watch(watch)),
                            Err(error) if error.kind() == io::ErrorKind::Unsupported => {
                                // An older host still reports its counts. A read
                                // link closed under it is opened once more.
                                let counts = remote::fleet_summary(&client)
                                    .or_else(|_| remote::fleet_summary(&client))
                                    .ok()
                                    .map(|s| s.activity);
                                Ok(Started::Outdated(error.to_string(), counts))
                            }
                            Err(error) => Err(error),
                        }
                    })
                    .await;
                let wait = match started {
                    Ok(Started::Watch(watch)) => {
                        let mut hello = Some(watch.host_id.as_deref());
                        let incoming = watch.events();
                        while let Ok(first) = incoming.recv_async().await {
                            let mut batch = vec![first];
                            batch.extend(incoming.try_iter().take(255));
                            let Ok(more) = view.update(cx, |app, cx| {
                                if !current(app, &pairing) {
                                    return false;
                                }
                                let Some(feed) = app.overview.feeds.get_mut(&pairing) else {
                                    return false;
                                };
                                if let Some(id) = hello.take() {
                                    app.overview.host_ids.observe(&pairing, id);
                                }
                                let mut open = true;
                                for event in batch {
                                    match event {
                                        remote::CatalogEvent::Live(event) => {
                                            feed.sessions.apply(*event)
                                        }
                                        // A snapshot is shown whole, never
                                        // half read.
                                        remote::CatalogEvent::SnapshotComplete => {
                                            feed.sessions.settle()
                                        }
                                        remote::CatalogEvent::RequestsChanged => {}
                                        remote::CatalogEvent::Disconnected(_) => open = false,
                                    }
                                }
                                if open {
                                    feed.connection = Some(Connection::Online);
                                    feed.note = None;
                                    feed.counts = None;
                                }
                                app.overview.revision += 1;
                                #[cfg(all(target_os = "ios", feature = "live-activity"))]
                                app.sync_live_activity(cx);
                                cx.notify();
                                open
                            }) else {
                                return;
                            };
                            if !more {
                                break;
                            }
                        }
                        // The list stopped: keep what it showed as saved,
                        // without state, and follow it again shortly.
                        drop(watch);
                        let Ok(()) = view.update(cx, |app, cx| {
                            if current(app, &pairing)
                                && let Some(feed) = app.overview.feeds.get_mut(&pairing)
                            {
                                feed.sessions.lose(now_ms());
                                feed.connection = Some(Connection::Offline);
                                app.overview.revision += 1;
                                #[cfg(all(target_os = "ios", feature = "live-activity"))]
                                app.sync_live_activity(cx);
                                cx.notify();
                            }
                        }) else {
                            return;
                        };
                        RECONNECT
                    }
                    Ok(Started::Outdated(reason, counts)) => {
                        let Ok(()) = view.update(cx, |app, cx| {
                            if current(app, &pairing)
                                && let Some(feed) = app.overview.feeds.get_mut(&pairing)
                            {
                                feed.connection = Some(Connection::Outdated);
                                feed.note = Some(reason);
                                feed.counts = counts;
                                app.overview.revision += 1;
                                cx.notify();
                            }
                        }) else {
                            return;
                        };
                        RETRY
                    }
                    Err(error) => {
                        let outdated = crate::host_status::needs_update(&error);
                        let Ok(()) = view.update(cx, |app, cx| {
                            if current(app, &pairing)
                                && let Some(feed) = app.overview.feeds.get_mut(&pairing)
                            {
                                feed.connection = Some(if outdated.is_some() {
                                    Connection::Outdated
                                } else {
                                    Connection::Offline
                                });
                                feed.note = outdated;
                                app.overview.revision += 1;
                                cx.notify();
                            }
                        }) else {
                            return;
                        };
                        RETRY
                    }
                };
                executor.timer(wait).await;
            }
        });
        if let Some(feed) = self.overview.feeds.get_mut(&pairing) {
            feed.task = Some(task);
        }
    }

    /// Both launch actions use the current host, independent of the scope
    /// or which host happens to have the first approval.
    pub(super) fn home_host_name(&self) -> String {
        if let Some(pairing) = &self.pairing {
            return self.host_name(pairing);
        }
        self.directory
            .host_name
            .clone()
            .filter(|name| !name.trim().is_empty())
            .unwrap_or_else(|| ox_host_web::short_address(&self.origin))
    }

    fn host_name(&self, pairing: &str) -> String {
        let current = self.pairing.as_deref() == Some(pairing);
        let reported = current
            .then(|| self.directory.host_name.clone())
            .flatten()
            .filter(|name| !name.trim().is_empty());
        let host = self.hosts.iter().find(|host| host.pairing == pairing);
        reported
            .or_else(|| host.and_then(|host| host.name.clone()))
            .filter(|name| !name.trim().is_empty())
            .unwrap_or_else(|| {
                ox_host_web::short_address(host.map_or(self.origin.as_str(), |h| &h.origin))
            })
    }

    /// The name a host's group is ordered by: its saved name or address,
    /// which do not change when it becomes the current host.
    fn host_order_name(&self, pairing: &str) -> String {
        let host = self.hosts.iter().find(|host| host.pairing == pairing);
        host.and_then(|host| host.name.clone())
            .filter(|name| !name.trim().is_empty())
            .unwrap_or_else(|| {
                ox_host_web::short_address(host.map_or(self.origin.as_str(), |h| &h.origin))
            })
    }

    /// Each included host's sessions, in the overview's fixed host order.
    fn overview_inputs(&self) -> Vec<HostInput> {
        let mut inputs = Vec::new();
        let current = self.pairing.clone();
        let latency = |origin: &str| ox_host_web::iroh_link::reach(origin).map(|r| r.millis());
        if let Some(pairing) = current.clone()
            && self.overview.prefs.includes(&pairing)
        {
            let connection = if self.catalog.is_ready() {
                Connection::Online
            } else if self.catalog.needs_host_update() {
                Connection::Outdated
            } else if self.catalog.disconnected() || self.catalog.refused() {
                Connection::Offline
            } else {
                Connection::Connecting
            };
            inputs.push(HostInput {
                name: self.host_name(&pairing),
                order_name: self.host_order_name(&pairing),
                drafts: self.catalog.draft_waiting_count(),
                pairing,
                connection,
                latency_ms: latency(&self.origin),
                rows: self.projects_ui.activity().to_vec(),
                saved_at: self.projects_ui.saved_at(),
                counts: None,
                note: (connection == Connection::Outdated)
                    .then(|| "Update OX on the host to list sessions across projects.".into()),
            });
        }
        for host in self.hosts.iter().filter(|host| {
            !host.legacy
                && current.as_deref() != Some(host.pairing.as_str())
                && self.overview.prefs.includes(&host.pairing)
        }) {
            let feed = self.overview.feeds.get(&host.pairing);
            let connection = feed
                .and_then(|feed| feed.connection)
                .unwrap_or(Connection::Connecting);
            let (rows, saved_at) =
                feed.map_or((Vec::new(), None), |feed| feed.sessions.rows(connection));
            inputs.push(HostInput {
                pairing: host.pairing.clone(),
                name: self.host_name(&host.pairing),
                order_name: self.host_order_name(&host.pairing),
                drafts: feed.map_or(0, |feed| feed.sessions.drafts(connection)),
                connection,
                latency_ms: latency(&host.origin),
                rows,
                saved_at,
                counts: feed.and_then(|feed| feed.counts),
                note: feed.and_then(|feed| feed.note.clone()),
            });
        }
        pure::order_hosts(inputs, &self.overview.prefs)
    }

    fn sync_overview_rows(&mut self) {
        self.sync_recent_activity();
        let now = now_ms();
        let key = BuildKey {
            activity: self.projects_ui.activity_generation(),
            revision: self.overview.revision,
            query: self.catalog.query.clone(),
            minute: now / 60_000,
            pairing: self.pairing.clone(),
            host_name: self.directory.host_name.clone(),
            catalog: (
                self.catalog.is_ready(),
                self.catalog.disconnected() || self.catalog.refused(),
                self.catalog.needs_host_update(),
            ),
            hosts: self
                .hosts
                .iter()
                .map(|host| (host.pairing.clone(), host.name.clone(), host.legacy))
                .collect(),
        };
        if self
            .overview
            .built
            .as_ref()
            .is_some_and(|built| built.key == key)
        {
            return;
        }
        let hosts = self.overview_inputs();
        let changed_query = self
            .overview
            .built
            .as_ref()
            .is_some_and(|built| built.key.query != key.query);
        let rows = if key.query.trim().is_empty() {
            pure::build(
                &hosts,
                &mut self.overview.order,
                now,
                self.overview.prefs.limits(),
            )
        } else {
            let projects: Vec<_> = hosts
                .iter()
                .map(|host| self.host_projects(&host.pairing))
                .collect();
            pure::search(&hosts, &projects, &key.query, now)
        };
        let keys = rows.iter().map(|row| row.key(&hosts)).collect();
        self.overview.list.replace(keys);
        if changed_query {
            self.overview.list.scroll_to_start();
        }
        self.overview.built = Some(Built { key, hosts, rows });
    }

    /// The projects a host defines, as far as this phone knows them.
    fn host_projects(&self, pairing: &str) -> &[Project] {
        if self.pairing.as_deref() == Some(pairing) {
            return self.defined();
        }
        self.overview
            .feeds
            .get(pairing)
            .map_or(&[], |feed| feed.projects.as_slice())
    }

    /// What the Home tab's badge counts: the NEEDS YOU band while the overview
    /// shows it. Elsewhere, the current host's live count and, with All hosts
    /// selected, what the other included hosts last reported.
    pub(super) fn home_badge(&self) -> usize {
        if !self.all_hosts_selected() {
            return self.current_host_waiting();
        }
        if self.screen == Screen::Projects
            && let Some(built) = &self.overview.built
            && built.key.query.trim().is_empty()
        {
            return match built.rows.first() {
                Some(Row::NeedsYou(count)) => *count,
                _ => 0,
            };
        }
        let current = self
            .pairing
            .as_deref()
            .filter(|pairing| self.overview.prefs.includes(pairing))
            .map_or(0, |_| self.current_host_waiting());
        self.hosts
            .iter()
            .filter(|host| {
                !host.legacy
                    && self.pairing.as_deref() != Some(host.pairing.as_str())
                    && self.overview.prefs.includes(&host.pairing)
            })
            .map(|host| {
                let listed = self.overview.feeds.get(&host.pairing).and_then(|feed| {
                    let age = match (&feed.task, feed.paused_at) {
                        (Some(_), _) => Duration::ZERO,
                        (None, paused) => paused?.elapsed(),
                    };
                    Some((feed.sessions.waiting()?, age))
                });
                pure::badge_count(self.fleet_approvals(&host.pairing), listed)
            })
            .fold(current, |total, count| total + count)
    }

    fn current_host_waiting(&self) -> usize {
        self.catalog
            .approval_count()
            .max(self.store().map_or(0, |store| store.asks().len()))
    }

    /// Home supplies the same launch controls below either list.
    pub(super) fn all_hosts_list(&mut self, cx: &Context<Self>) -> gpui::List {
        self.sync_overview_rows();
        let view = cx.weak_entity();
        mobile_list(self.overview.list.list.clone(), move |index, window, cx| {
            let Some(entity) = view.upgrade() else {
                return div().into_any_element();
            };
            entity.read(cx).overview_row(index, &entity, window, cx)
        })
    }

    fn overview_row(
        &self,
        index: usize,
        entity: &Entity<Self>,
        window: &Window,
        cx: &App,
    ) -> gpui::AnyElement {
        if index == 0 {
            let tools = self.home_tools(entity, window, cx);
            let scene = self.home_scene(entity, window, cx);
            let searching = !self.catalog.query.trim().is_empty();
            return column()
                .pb_2()
                .children(scene)
                .children(tools)
                .child(self.catalog.search_bar(entity, window, cx))
                .when(!searching, |c| {
                    c.child(self.home_mission_bar(entity, window, cx))
                })
                .into_any_element();
        }
        let Some(built) = &self.overview.built else {
            return div().into_any_element();
        };
        let Some(row) = built.rows.get(index - 1) else {
            return div().h(px(8.)).into_any_element();
        };
        let palette = Palette::get(cx);
        let hosts = &built.hosts;
        match row {
            Row::NeedsYou(count) => arcade::section_rule(palette, format!("NEEDS YOU · {count}"), cx)
                .pb(px(4.))
                .into_any_element(),
            Row::Drafts { host, count, edges } => {
                self.overview_drafts(&hosts[*host], *count, *edges, entity, window, cx)
            }
            Row::Search(found) => column()
                .pb_2()
                .child(note(pure::search_note(*found).to_owned(), palette))
                .into_any_element(),
            Row::OtherWorkers { count, waiting, edges, .. } => card_row(
                palette,
                *edges,
                palette.line,
                small(
                    crate::session_tree::other_workers_label(*count, *waiting),
                    palette,
                )
                .px(px(12.))
                .py(px(8.)),
            ),
            Row::Empty => column()
                .pb_2()
                .child(note(
                    "No paired host is included. Choose hosts in Settings under All hosts overview.",
                    palette,
                ))
                .into_any_element(),
            Row::Host { host, status, counts } | Row::Line { host, status, counts, .. } => {
                let line = if let Row::Line { action, note, .. } = row {
                    Some((*action, note.as_deref()))
                } else {
                    None
                };
                self.overview_header(&hosts[*host], status, *counts, line, entity, window, cx)
            }
            Row::Thread(row) => self.overview_thread(row, hosts, entity, window, cx),
        }
    }

    /// One header for cards and quiet hosts. Keep the workers disclosure a
    /// sibling of the host link, so tapping it never changes the active host.
    #[allow(clippy::too_many_arguments)]
    fn overview_header(
        &self,
        host: &HostInput,
        status: &str,
        counts: pure::Counts,
        standalone: Option<(pure::LineAction, Option<&str>)>,
        entity: &Entity<Self>,
        window: &Window,
        cx: &App,
    ) -> gpui::AnyElement {
        let (action, text) = standalone.unwrap_or((pure::LineAction::OpenHome, None));
        let older = pure::left_out(counts.older, 0);
        let left_out = older.as_deref();
        let palette = Palette::get(cx);
        let pairing = host.pairing.clone();
        let open = self.overview.notes_open.contains(&pairing);
        let busy = self.busy;
        let trailing = match action {
            // A standalone chevron beside the workers arrow looks like
            // another disclosure.
            pure::LineAction::OpenHome if counts.other_workers > 0 => older.clone(),
            pure::LineAction::OpenHome => Some(pure::header_trailing(left_out)),
            pure::LineAction::ToggleNote => {
                let chevron = crate::session_tree::chevron(open);
                Some(match left_out {
                    Some(text) => format!("{text} {chevron}"),
                    None => chevron.to_owned(),
                })
            }
            pure::LineAction::None => left_out.map(str::to_owned),
        };
        let line = div()
            .id(gpui::ElementId::from(gpui::SharedString::from(format!(
                "all-hosts-line:{pairing}"
            ))))
            .flex()
            .flex_1()
            .items_center()
            .gap_x(px(8.))
            .min_h(px(arcade::TOUCH_TARGET))
            .px(px(12.))
            .py(px(4.))
            .min_w_0()
            .rounded(px(arcade::CONTROL_RADIUS))
            .aria_label(pure::host_accessibility(
                &host.name, status, left_out, action, open,
            ))
            .when(action != pure::LineAction::None, |line| {
                line.active(move |style| style.bg(rgb(arcade::pressed_card_bg(palette))))
                    .on_click(window.listener_for(entity, move |app, _, window, cx| {
                        match action {
                            pure::LineAction::OpenHome if !busy => {
                                arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                                app.open_host_home(pairing.clone(), window, cx);
                            }
                            pure::LineAction::ToggleNote => {
                                arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                                // Shown at once, with no animation, so it is
                                // the same with reduced motion.
                                if !app.overview.notes_open.remove(&pairing) {
                                    app.overview.notes_open.insert(pairing.clone());
                                }
                                cx.notify();
                            }
                            _ => {}
                        }
                    }))
            })
            // A long status goes under the name. The trailing text keeps its
            // place at the edge instead of wrapping onto a line of its own.
            .child(
                div()
                    .flex()
                    .flex_1()
                    .flex_wrap()
                    .items_center()
                    .gap_x(px(8.))
                    .min_w_0()
                    .child(host_name(&host.name, palette, cx))
                    .child(small(status.to_owned(), palette)),
            )
            .children(trailing.map(|text| {
                small(text, palette)
                    .flex_shrink_0()
                    .font_family(cx.theme().mono_font_family.clone())
            }));
        let workers = pure::left_out(0, counts.other_workers).map(|label| {
            let pairing = host.pairing.clone();
            let revealed = self.overview.order.shows_other_workers(&pairing);
            let chevron = crate::session_tree::chevron(revealed);
            let verb = if revealed { "Hide" } else { "Show" };
            div()
                .id(gpui::SharedString::from(format!(
                    "all-hosts-other-workers:{pairing}"
                )))
                .flex()
                .items_center()
                .justify_center()
                .min_h(px(arcade::TOUCH_TARGET))
                .min_w(px(arcade::TOUCH_TARGET))
                .px(px(10.))
                .text_xs()
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(rgb(palette.accent))
                .active(move |style| style.bg(rgb(arcade::pressed_card_bg(palette))))
                .aria_label(format!("{verb} {label} on {}", host.name))
                .on_click(window.listener_for(entity, move |app, _, _, cx| {
                    arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                    app.overview.order.toggle_other_workers(&pairing);
                    app.overview.revision += 1;
                    cx.notify();
                }))
                .child(format!("{label} {chevron}"))
        });
        let bar = div().flex().items_center().child(line).children(workers);
        if standalone.is_none() {
            return segment(
                palette,
                Edges {
                    top: true,
                    bottom: false,
                },
                palette.line,
            )
            .child(bar)
            .into_any_element();
        }
        column()
            .gap(px(0.))
            .pb(px(4.))
            .child(bar)
            .when_some(text.filter(|_| open), |column, text| {
                column.child(note(text.to_owned(), palette).px(px(12.)).pb(px(8.)))
            })
            .into_any_element()
    }

    fn overview_thread(
        &self,
        row: &pure::ThreadRow,
        hosts: &[HostInput],
        entity: &Entity<Self>,
        window: &Window,
        cx: &App,
    ) -> gpui::AnyElement {
        let palette = Palette::get(cx);
        let host = &hosts[row.host];
        let recent: &Recent = &row.recent;
        let disabled = self.busy || self.catalog.pending().is_some();
        let opened = (
            host.pairing.clone(),
            recent.scope.clone(),
            recent.id.clone(),
        );
        // Two hosts can list the same scope and session id: every id names
        // the host.
        let thread_key = format!(
            "{}:{}:{}:{}:{}",
            if row.nested { "child" } else { "session" },
            host.pairing,
            recent.scope.route.label(),
            recent.scope.project.display(),
            recent.id
        );
        let searching = !self.catalog.query.trim().is_empty();
        let badge = catalog::status_badge(row.status);
        let friendly = self.linked_lead_label(recent.parent.as_ref());
        let parent_label = friendly.as_deref().or(row.parent_label.as_deref());
        let detail = if !row.band && row.depth == 0 && recent.role.is_subordinate() {
            let parent = parent_label
                .map(str::to_owned)
                .unwrap_or_else(|| defined::compact_path(&recent.scope.project));
            Some(match recent.role.eyebrow() {
                Some(role) => format!("{role} · {parent}"),
                None => parent,
            })
        } else {
            (row.band || searching).then(|| {
                let projects = self.host_projects(&host.pairing);
                let folder = defined::compact_path(&recent.scope.project);
                let place = defined::owner_name(projects, &recent.scope.project)
                    .map_or(folder.clone(), |name| format!("{name} · {folder}"));
                if !row.band {
                    return place;
                }
                pure::band_detail(&host.name, row.lead.as_deref(), parent_label, &place)
            })
        };
        // The worker toggle keeps its own 44pt target even when there is
        // only room for a count and a chevron.
        // A search holds every family open, so there is nothing to toggle.
        let disclosure = (row.workers > 0 && !searching).then(|| {
            let (pairing, scope, id) = opened.clone();
            let chevron = crate::session_tree::chevron(row.expanded);
            let label = pure::worker_count(
                row.workers,
                &recent.title,
                pure::row_room(
                    window.viewport_size().width.as_f32() - arcade::TOUCH_TARGET,
                    cx.theme().font_size.as_f32(),
                    badge.map(|(_, text)| text),
                ),
            )
            .unwrap_or_else(|| row.workers.to_string());
            let action = if row.expanded { "Hide" } else { "Show" };
            let noun = if row.workers == 1 {
                "worker"
            } else {
                "workers"
            };
            button(
                gpui::SharedString::from(format!("all-hosts-workers:{thread_key}")),
                format!("{label} {chevron}"),
            )
            .ghost()
            .px_1()
            .min_w(px(arcade::TOUCH_TARGET))
            .accessibility_label(format!(
                "{action} {} {noun} under {}",
                row.workers, recent.title
            ))
            .on_click(window.listener_for(entity, move |app, _, _, cx| {
                arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                app.overview
                    .order
                    .toggle_workers(&pairing, (scope.clone(), id.clone()));
                app.overview.revision += 1;
                cx.notify();
            }))
        });
        let trailing = catalog::status_or_age(palette, row.status, recent.updated_at, cx);
        let title = div()
            .flex_1()
            .min_w_0()
            .truncate()
            .font_weight(if row.depth > 0 {
                gpui::FontWeight::MEDIUM
            } else {
                gpui::FontWeight::SEMIBOLD
            })
            .text_color(rgb(palette.fg))
            .child(recent.title.clone());
        let first_line = div()
            .flex()
            .items_center()
            .gap(px(8.))
            .min_w_0()
            .child(arcade::cartridge(palette, recent.cartridge(), true))
            .child(title)
            .children(trailing);
        let open = div()
            .id(gpui::ElementId::from(gpui::SharedString::from(format!(
                "all-hosts-open:{thread_key}"
            ))))
            .flex()
            .flex_col()
            .justify_center()
            .gap(px(2.))
            .min_h(px(arcade::TOUCH_TARGET))
            .flex_1()
            .px(px(12.))
            .when(row.nested, |open| {
                open.pl(px(12. + 16. * row.depth.min(4) as f32))
            })
            .when(detail.is_some(), |open| open.py(px(6.)))
            .min_w_0()
            .active(move |style| style.bg(rgb(arcade::pressed_card_bg(palette))))
            .aria_label(pure::thread_accessibility(
                &recent.title,
                badge.map(|(_, text)| text),
                if row.band { 0 } else { row.workers },
                detail.as_deref(),
            ))
            .on_click(window.listener_for(entity, move |app, _, window, cx| {
                if !disabled {
                    arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                    let (pairing, scope, id) = opened.clone();
                    app.open_overview_row(pairing, scope, id, window, cx);
                }
            }))
            .child(first_line)
            .children(detail.map(|detail| {
                small(detail, palette)
                    .pl(px(22.))
                    .min_w_0()
                    .truncate()
                    .font_family(cx.theme().mono_font_family.clone())
            }));
        let border = if row.band {
            catalog::status_border(palette, catalog::ProjectStatus::NeedsApproval)
        } else {
            palette.line
        };
        card_row(
            palette,
            row.edges,
            border,
            div().flex().items_center().child(open).children(disclosure),
        )
    }

    /// Open a thread from the overview. A thread on another host switches to
    /// that host first, as the Hosts tab does, and then opens it there.
    pub(super) fn open_overview_row(
        &mut self,
        pairing: String,
        scope: Scope,
        id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy || self.catalog.pending().is_some() {
            return;
        }
        self.open_paired_host(pairing, fleet::Destination::Session(scope, id), window, cx);
    }

    /// A host's header or line: that host's own Home, with the host scope
    /// selected.
    fn open_host_home(&mut self, pairing: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        // The scope changes only once that host is current: a failed switch
        // leaves the overview as it was.
        let query = self.catalog.query.clone();
        let destination = if query.trim().is_empty() {
            fleet::Destination::HostHome
        } else {
            fleet::Destination::HostSearch(query)
        };
        self.open_paired_host(pairing, destination, window, cx);
    }

    /// Approvals waiting on new threads, on one host: Activity's Needs
    /// you list there, as Home's "N conversations need you" opens it.
    fn overview_drafts(
        &self,
        host: &HostInput,
        count: usize,
        edges: Edges,
        entity: &Entity<Self>,
        window: &Window,
        cx: &App,
    ) -> gpui::AnyElement {
        let palette = Palette::get(cx);
        let label = pure::drafts_label(count);
        let pairing = host.pairing.clone();
        let disabled = self.busy || self.catalog.pending().is_some();
        let open = div()
            .id(gpui::ElementId::from(gpui::SharedString::from(format!(
                "all-hosts-drafts:{pairing}"
            ))))
            .flex()
            .flex_col()
            .justify_center()
            .gap(px(2.))
            .min_h(px(arcade::TOUCH_TARGET))
            .px(px(12.))
            .py(px(6.))
            .min_w_0()
            .active(move |style| style.bg(rgb(arcade::pressed_card_bg(palette))))
            .aria_label(format!(
                "{label} on {}. Open the conversations that need you.",
                host.name
            ))
            .on_click(window.listener_for(entity, move |app, _, window, cx| {
                if !disabled {
                    arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                    app.open_overview_drafts(pairing.clone(), window, cx);
                }
            }))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .min_w_0()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(rgb(palette.fg))
                            .child(label.clone()),
                    )
                    .when_some(
                        catalog::status_badge(catalog::ProjectStatus::NeedsApproval),
                        |row, (tone, text)| row.child(arcade::status_pill(palette, tone, text, cx)),
                    ),
            )
            .child(
                small(host.name.clone(), palette)
                    .min_w_0()
                    .truncate()
                    .font_family(cx.theme().mono_font_family.clone()),
            );
        card_row(
            palette,
            edges,
            catalog::status_border(palette, catalog::ProjectStatus::NeedsApproval),
            open,
        )
    }

    fn open_overview_drafts(
        &mut self,
        pairing: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy || self.catalog.pending().is_some() {
            return;
        }
        if self.pairing.as_deref() == Some(pairing.as_str()) && self.client.is_some() {
            self.open_needs_approval(window, cx);
        } else {
            self.open_paired_host(pairing, fleet::Destination::NeedsYou, window, cx);
        }
    }

    /// The overview's destination once the thread's host is current.
    pub(super) fn open_overview_session(
        &mut self,
        scope: Scope,
        id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy || self.catalog.pending().is_some() || self.client.is_none() {
            // Something else holds the screen; say so instead of leaving the
            // person on this host's Home wondering what happened.
            self.failure(
                io::Error::other(
                    "That conversation did not open. Open it again from Home once this host has loaded.",
                ),
                cx,
            );
            return;
        }
        self.open_catalog_row(scope, id, window, cx);
    }

    /// Ask a host that stopped sending its live list again now. The search,
    /// the filter and the folds stay, as when the list returns by itself.
    pub(super) fn ask_live_list_again(&mut self) {
        if self.catalog.disconnected() {
            self.catalog.activated();
        }
    }

    /// Refresh in either Home scope: the current host's projects and history,
    /// its live list if that stopped, and in All hosts the other hosts that
    /// could not be read.
    pub(super) fn refresh_all_hosts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.refresh_projects(window, cx);
        self.ask_live_list_again();
        if self.all_hosts_selected() {
            self.retry_overview(window, cx);
        }
    }

    pub(super) fn open_all_hosts_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.navigate(Screen::AllHosts, window, cx);
        self.read_overview_hosts(window, cx);
    }

    /// The Settings row's live summary.
    pub(super) fn all_hosts_summary(&self) -> String {
        let paired: Vec<_> = self.hosts.iter().filter(|host| !host.legacy).collect();
        let included = paired
            .iter()
            .filter(|host| self.overview.prefs.includes(&host.pairing))
            .count();
        settings_ui::all_hosts_summary(included, paired.len(), self.overview.prefs.limits())
    }

    fn change_all_hosts(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        change: impl FnOnce(&mut Preferences),
    ) {
        let before = self.overview.prefs.excluded().clone();
        change(&mut self.overview.prefs);
        for pairing in self.overview.prefs.excluded().difference(&before) {
            // A host left out starts afresh if it is included again.
            self.overview.order.forget_host(pairing);
        }
        self.save_all_hosts_preferences();
        self.overview.revision += 1;
        self.sync_overview(window, cx);
        cx.notify();
    }

    /// The paired hosts as every list of them on this phone shows them: the
    /// operator's saved order, then by name; pairings that can no longer be
    /// opened last, as stored.
    pub(super) fn ordered_hosts(&self) -> Vec<&remote::PairedHost> {
        let (open, legacy): (Vec<_>, Vec<_>) = self.hosts.iter().partition(|host| !host.legacy);
        let mut hosts = self.arrange_by_host(open, |host| host.pairing.as_str());
        hosts.extend(legacy);
        hosts
    }

    /// The host order editor is open on `screen`, which is on screen, and
    /// there are hosts to order.
    pub(super) fn reordering(&self, screen: Screen) -> bool {
        self.overview.reorder == Some(screen) && self.screen == screen && self.openable_hosts() >= 2
    }

    /// Leaving `from`: its host order editor and Home's More sheet close.
    pub(super) fn leave_host_list_extras(&mut self, from: Screen) {
        if self.overview.reorder == Some(from) {
            self.overview.reorder = None;
        }
        if from == Screen::Projects {
            self.overview.more_open = false;
        }
    }

    /// A host order editor needs at least two hosts.
    pub(super) fn settle_host_list_extras(&mut self) {
        if self.openable_hosts() < 2 {
            self.overview.reorder = None;
        }
    }

    /// `items` in host order, as every list of paired hosts shows them:
    /// the saved order, then by name. Items of one host keep their order.
    pub(super) fn arrange_by_host<T>(&self, items: Vec<T>, pairing: impl Fn(&T) -> &str) -> Vec<T> {
        let named = items
            .into_iter()
            .map(|item| (self.host_order_name(pairing(&item)), item))
            .collect();
        pure::arranged(named, &self.overview.prefs, |(name, item)| {
            (name.as_str(), pairing(item))
        })
        .into_iter()
        .map(|(_, item)| item)
        .collect()
    }

    /// Move one paired host a place up or down. It applies and is saved at
    /// once; every host list, the overview included, follows.
    fn move_paired_host(&mut self, pairing: &str, up: bool, cx: &mut Context<Self>) {
        let shown: Vec<String> = self
            .ordered_hosts()
            .into_iter()
            .filter(|host| !host.legacy)
            .map(|host| host.pairing.clone())
            .collect();
        self.overview.prefs.move_host(&shown, pairing, up);
        self.save_all_hosts_preferences();
        self.overview.revision += 1;
        cx.notify();
    }

    /// A host list's section heading, with `Reorder` (or `Done`) once two
    /// hosts can be ordered. `screen` is the screen it is drawn on: the
    /// editor is open on one screen at a time.
    pub(super) fn host_list_heading(
        &self,
        title: &'static str,
        screen: Screen,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let palette = Palette::get(cx);
        let editing = self.reordering(screen);
        div()
            .flex()
            .items_center()
            .gap_2()
            .min_w_0()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(arcade::section_rule(palette, title, cx)),
            )
            // Done whenever the editor is open; Reorder once two hosts can
            // be ordered.
            .when(editing || self.openable_hosts() >= 2, |row| {
                row.child(
                    button(
                        if screen == Screen::Hosts {
                            "host-order-hosts"
                        } else {
                            "host-order-settings"
                        },
                        if editing { "Done" } else { "Reorder" },
                    )
                    .ghost()
                    .accessibility_label(if editing {
                        "Finish ordering hosts"
                    } else {
                        "Choose the order of your hosts on this phone"
                    })
                    .on_click(cx.listener(move |app, _, _, cx| {
                        arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                        app.overview.reorder = (!editing).then_some(screen);
                        cx.notify();
                    })),
                )
            })
    }

    /// The host order editor: each host a compact row with Up and Down.
    /// Hosts and Settings › All hosts overview show this same control.
    pub(super) fn host_order_editor(&self, cx: &mut Context<Self>) -> gpui::Div {
        let palette = Palette::get(cx);
        let hosts: Vec<_> = self
            .ordered_hosts()
            .into_iter()
            .filter(|host| !host.legacy)
            .collect();
        let total = hosts.len();
        let mut editor = column().gap(px(0.)).pb_2();
        for (index, host) in hosts.into_iter().enumerate() {
            let name = self.host_order_name(&host.pairing);
            let state = self.host_order_state(&host.pairing);
            let edges = Edges {
                top: index == 0,
                bottom: index + 1 == total,
            };
            let control = |up: bool| {
                let pairing = host.pairing.clone();
                let enabled = if up { index > 0 } else { index + 1 < total };
                button(
                    (
                        if up {
                            "host-order-up"
                        } else {
                            "host-order-down"
                        },
                        index,
                    ),
                    if up { "Up" } else { "Down" },
                )
                .disabled(!enabled || self.busy)
                .accessibility_label(settings_ui::move_host_label(&name, up, index + 1, total))
                .on_click(cx.listener(move |app, _, _, cx| {
                    arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                    app.move_paired_host(&pairing, up, cx);
                }))
            };
            editor = editor.child(
                segment(palette, edges, palette.line)
                    .when(!edges.top, |segment| {
                        segment.child(div().h(px(1.)).ml(px(12.)).bg(rgb(palette.line)))
                    })
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap_2()
                            .px(px(12.))
                            .py(px(4.))
                            .min_w_0()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(120.))
                                    .flex()
                                    .flex_col()
                                    .child(
                                        div()
                                            .truncate()
                                            .font_weight(gpui::FontWeight::SEMIBOLD)
                                            .text_color(rgb(palette.fg))
                                            .child(name.clone()),
                                    )
                                    .child(small(state, palette).truncate()),
                            )
                            .child(control(true))
                            .child(control(false)),
                    ),
            );
        }
        #[cfg(all(target_os = "ios", target_abi = "sim"))]
        let editor = super::alignment_test::observe_host_order(editor);
        editor
    }

    /// Settings › All hosts overview.
    pub(super) fn all_hosts_screen(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = Palette::get(cx);
        let prefs = &self.overview.prefs;
        let choice = |id: gpui::ElementId,
                      label: String,
                      selected: bool,
                      pill: Option<(Tone, &'static str)>,
                      cx: &App| {
            arcade::tappable_card(id, palette, selected).child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(rgb(palette.fg))
                            .child(label),
                    )
                    .when_some(pill, |row, (tone, text)| {
                        row.child(arcade::status_pill(palette, tone, text, cx))
                    }),
            )
        };
        let hosts: Vec<_> = self
            .ordered_hosts()
            .into_iter()
            .filter(|host| !host.legacy)
            .map(|host| {
                let included = prefs.includes(&host.pairing);
                let pairing = host.pairing.clone();
                let name = self.host_name(&host.pairing);
                let pill = if included {
                    (Tone::Accent, "INCLUDED")
                } else {
                    (Tone::Muted, "LEFT OUT")
                };
                choice(
                    format!("all-hosts-include:{pairing}").into(),
                    name.clone(),
                    included,
                    Some(pill),
                    cx,
                )
                .aria_label(if included {
                    format!("{name}, included. Tap to leave it out.")
                } else {
                    format!("{name}, left out. Tap to include it.")
                })
                .on_click(cx.listener(move |app, _, window, cx| {
                    arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                    app.change_all_hosts(window, cx, |prefs| {
                        prefs.set_included(&pairing, !included)
                    });
                }))
            })
            .collect();
        let windows: Vec<_> = IDLE_WINDOWS
            .iter()
            .enumerate()
            .map(|(index, (secs, label))| {
                let secs = *secs;
                let selected = prefs.limits().idle_window_secs == secs;
                choice(
                    ("all-hosts-window", index).into(),
                    (*label).to_owned(),
                    selected,
                    selected.then_some((Tone::Accent, "CURRENT")),
                    cx,
                )
                .on_click(cx.listener(move |app, _, window, cx| {
                    arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                    app.change_all_hosts(window, cx, |prefs| prefs.set_idle_window(secs));
                }))
            })
            .collect();
        let rows: Vec<_> = IDLE_ROWS
            .iter()
            .enumerate()
            .map(|(index, rows)| {
                let rows = *rows;
                let selected = prefs.limits().idle_per_host == rows;
                choice(
                    ("all-hosts-rows", index).into(),
                    settings_ui::idle_rows_label(rows),
                    selected,
                    selected.then_some((Tone::Accent, "CURRENT")),
                    cx,
                )
                .on_click(cx.listener(move |app, _, window, cx| {
                    arcade::haptics::trigger(arcade::haptics::Haptic::Light);
                    app.change_all_hosts(window, cx, |prefs| prefs.set_idle_rows(rows));
                }))
            })
            .collect();
        scroll("all-hosts-settings")
            .child(note(
                "Home's All hosts scope lists every thread that needs you, then each host's live and recently idle threads. These choices stay on this phone.",
                palette,
            ))
            .child(self.host_list_heading("HOSTS", Screen::AllHosts, cx))
            .when(self.reordering(Screen::AllHosts), |view| {
                view.child(self.host_order_editor(cx))
            })
            .when(!self.reordering(Screen::AllHosts), |view| {
                view.children(hosts)
            })
            .when(!self.all_hosts_offered(), |view| {
                view.child(note(
                    "Home offers All hosts once this phone has two paired hosts.",
                    palette,
                ))
            })
            .child(arcade::section_rule(palette, "IDLE WINDOW", cx))
            .child(note(
                "Idle threads updated within this window are listed under their host.",
                palette,
            ))
            .children(windows)
            .child(arcade::section_rule(palette, "IDLE ROWS PER HOST", cx))
            .children(rows)
    }

    /// The simulator's All hosts Home across five paired hosts in a saved
    /// order: a waiting lead and a waiting worker in the band, n0rpan's card
    /// (a live lead with workers, and the waiting worker's lead), an
    /// outdated, an offline and a worker-only host on one line each, and the
    /// current host's card last.
    #[cfg(any(all(target_os = "ios", target_abi = "sim"), debug_assertions))]
    #[cfg_attr(not(all(target_os = "ios", target_abi = "sim")), allow(dead_code))]
    pub(super) fn show_all_hosts_fixture(&mut self, cx: &mut Context<Self>) {
        use ox_desk_core::{host_protocol::SessionView, live_catalog::LiveCatalogEvent};
        let now = now_ms();
        let secs = now / 1000;
        self.show_hosts_fixture();
        let lead_id = "ee93549c-9f90-4133-9593-826f33e56e14";
        self.overview
            .host_ids
            .observe("fixture-n0rpan", Some(lead_id));
        self.overview.prefs.set_scope(ScopeChoice::All);
        let scope = |project: &str| Scope {
            project: project.into(),
            route: ox_desk_core::runtime::Route::CODEX_SUBSCRIPTION,
        };
        let view = |id: &str, title: &str, status: &str, updated_at: i64| SessionView {
            id: id.into(),
            title: title.into(),
            parent: None,
            status: status.into(),
            updated_at,
            capabilities: Vec::new(),
            detail: serde_json::Value::Null,
        };
        let worker = |id: &str, lead: &str, status: &str| SessionView {
            parent: Some(lead.into()),
            detail: serde_json::json!({ "worker": true }),
            ..view(id, &format!("Worker {id}"), status, secs - 60)
        };
        self.catalog.receive_fixture_event(
            LiveCatalogEvent::Replace(
                scope("/work/ox"),
                vec![
                    view(
                        "studio-live",
                        "Accelerate Qwen4 decoding on the studio GPU",
                        "running",
                        secs - 30,
                    ),
                    view(
                        "studio-lead",
                        "Mobile multi-host thread switching",
                        "idle",
                        secs - 300,
                    ),
                    worker("studio-w1", "studio-lead", "running"),
                    worker("studio-w2", "studio-lead", "idle"),
                    worker("studio-w3", "studio-lead", "idle"),
                    view(
                        "studio-idle",
                        "Fix job id precision in the worker list",
                        "idle",
                        secs - 2 * 3600,
                    ),
                ],
            ),
            cx,
        );
        let mut n0rpan = pure::HostSessions::default();
        n0rpan.apply(LiveCatalogEvent::Reset);
        n0rpan.apply(LiveCatalogEvent::Replace(
            scope("/srv/gateway"),
            vec![
                view(
                    "n0rpan-ask",
                    "Implement oxstack/ox all hosts overview with a long title",
                    "running",
                    secs - 10,
                ),
                view(
                    "n0rpan-live",
                    "LLM Gateway performance optimisation",
                    "running",
                    secs - 90,
                ),
                worker("n0rpan-w1", "n0rpan-live", "running"),
                worker("n0rpan-w2", "n0rpan-live", "idle"),
                SessionView {
                    title: "Check streaming on iPhone".into(),
                    ..worker("n0rpan-other", "missing-lead", "running")
                },
                view(
                    "n0rpan-review",
                    "Review the gateway patch",
                    "idle",
                    secs - 600,
                ),
                SessionView {
                    title: "Run the load test".into(),
                    ..worker("n0rpan-load", "n0rpan-review", "running")
                },
            ],
        ));
        n0rpan.apply(LiveCatalogEvent::Waiting(
            scope("/srv/gateway"),
            std::collections::HashSet::from(["n0rpan-ask".to_owned(), "n0rpan-load".to_owned()]),
        ));
        n0rpan.settle();
        // Yoga's saved copy is older than the idle window: one line.
        let mut yoga = pure::HostSessions::default();
        yoga.seed_saved(
            now - 3 * 3_600_000,
            vec![(
                scope("/home/yoga/notes"),
                view(
                    "yoga-1",
                    "Draft the release notes",
                    "idle",
                    secs - 3 * 86_400,
                ),
            )],
        );
        let mut air = pure::HostSessions::default();
        air.apply(LiveCatalogEvent::Reset);
        air.apply(LiveCatalogEvent::Replace(
            scope("/srv/work"),
            vec![
                SessionView {
                    detail: pure::linked_fixture(
                        lead_id,
                        &scope("/work/ox"),
                        &scope("/srv/work").route,
                        42,
                    ),
                    ..view("release", "Check the build artifacts", "idle", secs - 900)
                },
                SessionView {
                    detail: pure::linked_fixture(
                        lead_id,
                        &scope("/work/ox"),
                        &scope("/srv/work").route,
                        43,
                    ),
                    ..view("test", "Run the mobile test suite", "running", secs - 60)
                },
                view("older", "Previous release", "idle", secs - 3 * 86_400),
            ],
        ));
        air.settle();
        let feed = |connection, sessions| Feed {
            connection: Some(connection),
            sessions,
            saved_read: true,
            ..Feed::default()
        };
        self.overview.feeds = HashMap::from([
            (
                "fixture-n0rpan".to_owned(),
                feed(Connection::Online, n0rpan),
            ),
            (
                "fixture-j2".to_owned(),
                Feed {
                    note: Some(
                        "This host runs an older OX. Update OX on the host, then reconnect.".into(),
                    ),
                    counts: Some(ActivityCounts {
                        approvals: 1,
                        running: 2,
                    }),
                    ..feed(Connection::Outdated, pure::HostSessions::default())
                },
            ),
            ("fixture-yoga".to_owned(), feed(Connection::Offline, yoga)),
            ("fixture-air".to_owned(), feed(Connection::Online, air)),
        ]);
        self.overview.revision += 1;
        cx.notify();
    }

    #[cfg(all(target_os = "ios", target_abi = "sim"))]
    pub(super) fn expand_fixture_workers(&mut self) {
        let scope = Scope {
            project: "/srv/gateway".into(),
            route: ox_desk_core::runtime::Route::CODEX_SUBSCRIPTION,
        };
        self.overview.order.toggle_other_workers("fixture-n0rpan");
        self.overview
            .order
            .toggle_workers("fixture-n0rpan", (scope, "n0rpan-live".into()));
        self.overview.revision += 1;
    }

    /// The simulator's paired hosts, in a saved order that differs from
    /// their names. Nothing is read or watched.
    #[cfg(any(all(target_os = "ios", target_abi = "sim"), debug_assertions))]
    #[cfg_attr(not(all(target_os = "ios", target_abi = "sim")), allow(dead_code))]
    pub(super) fn show_hosts_fixture(&mut self) {
        let host = |pairing: &str, name: &str| remote::PairedHost {
            pairing: pairing.into(),
            origin: format!("https://{}.fixture.invalid", name.to_lowercase()),
            name: Some(name.into()),
            legacy: false,
        };
        self.pairing = Some("fixture-studio".into());
        self.hosts = vec![
            host("fixture-studio", "Studio"),
            host("fixture-n0rpan", "n0rpan"),
            host("fixture-j2", "J2GDHHGP9T"),
            host("fixture-yoga", "Yoga"),
            host("fixture-air", "Air"),
        ];
        self.overview.fixture = true;
        self.overview.hosts_known = true;
        self.overview.prefs = Preferences::parse(
            r#"{"order":["fixture-n0rpan","fixture-j2","fixture-yoga","fixture-air","fixture-studio"]}"#,
        );
    }
}

fn note(text: impl Into<gpui::SharedString>, palette: Palette) -> gpui::Div {
    div()
        .text_sm()
        .text_color(rgb(palette.muted))
        .child(text.into())
}

fn small(text: impl Into<gpui::SharedString>, palette: Palette) -> gpui::Div {
    div()
        .text_xs()
        .text_color(rgb(palette.muted))
        .child(text.into())
}

/// A host's name in its header or line: short, uppercase and monospaced.
fn host_name(name: &str, palette: Palette, cx: &App) -> gpui::Div {
    div()
        .min_w_0()
        .truncate()
        .font_family(cx.theme().mono_font_family.clone())
        .text_sm()
        .font_weight(gpui::FontWeight::BOLD)
        .text_color(rgb(palette.fg))
        .child(name.to_uppercase())
}

/// One row's slice of a card: the card's side borders, and its top or
/// bottom border and corners when the row starts or ends it. A card drawn
/// this way stays one surface in a virtual list whose rows measure alone.
fn segment(palette: Palette, edges: Edges, border: u32) -> gpui::Div {
    let radius = px(arcade::CARD_RADIUS);
    div()
        .flex()
        .flex_col()
        .w_full()
        .min_w_0()
        .overflow_hidden()
        .bg(rgb(palette.panel))
        .border_l_1()
        .border_r_1()
        .border_color(rgb(border))
        .when(edges.top, |segment| {
            segment.border_t_1().rounded_tl(radius).rounded_tr(radius)
        })
        .when(edges.bottom, |segment| {
            segment.border_b_1().rounded_bl(radius).rounded_br(radius)
        })
}

/// A row inside a card: a hairline above it unless it starts the card, and
/// the gap after the card when it ends it.
fn card_row(
    palette: Palette,
    edges: Edges,
    border: u32,
    content: impl IntoElement,
) -> gpui::AnyElement {
    column()
        .gap(px(0.))
        .when(edges.bottom, |column| column.pb_2())
        .child(
            segment(palette, edges, border)
                .when(!edges.top, |segment| {
                    segment.child(div().h(px(1.)).ml(px(12.)).bg(rgb(palette.line)))
                })
                .child(content),
        )
        .into_any_element()
}
