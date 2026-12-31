use super::*;
use crate::activity::cartridge_for_route;
use crate::appearance::Step;
use crate::kit::field;
use crate::views::worker_sheet::LaunchKind;
use gpui_component::input::{Input, InputEvent, InputState};
use ox_desk_core::cartridge::Cartridge;
use ox_desk_core::keys::Command;
use std::collections::{HashMap, HashSet};

mod search;

/// The arcade sections a palette result falls into, in draw order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Section {
    NeedsYou,
    Threads,
    Transcripts,
    Projects,
    Settings,
    Commands,
    Detached,
}

impl Section {
    const ALL: [Self; 7] = [
        Self::NeedsYou,
        Self::Threads,
        Self::Transcripts,
        Self::Projects,
        Self::Settings,
        Self::Commands,
        Self::Detached,
    ];

    fn rank(self) -> u8 {
        match self {
            Self::NeedsYou => 0,
            Self::Threads => 1,
            Self::Transcripts => 2,
            Self::Projects => 3,
            Self::Settings => 4,
            Self::Commands => 5,
            Self::Detached => 6,
        }
    }

    fn title(self) -> &'static str {
        match self {
            Self::NeedsYou => "NEEDS YOU",
            Self::Threads => "THREADS",
            Self::Transcripts => "TRANSCRIPTS",
            Self::Projects => "PROJECTS",
            Self::Settings => "SETTINGS",
            Self::Commands => "COMMANDS",
            Self::Detached => "WORKERS WITHOUT A VISIBLE LEAD",
        }
    }
}

#[derive(Clone, PartialEq, Eq, Hash)]
enum Target {
    Fleet(crate::app::fleet::Destination),
    Thread(usize, String),
    Saved(PathBuf, Scope, String),
    TypedLaunch {
        pane: usize,
        owner: String,
        text: String,
    },
    Refresh,
    /// A thread in the project shown now.
    NewThreadHere,
    /// A thread in a folder the host makes for it, outside every project.
    NewThread,
    /// A new thread on a route chosen here instead of the default.
    NewThreadOn(Route),
    NewProject,
    RepairProjects,
    LocalTerminal,
    Memory,
    Project(PathBuf, Route),
    Route(PathBuf, Route),
    Command {
        pane: usize,
        owner: Option<String>,
        text: String,
    },
    /// Open the "Continue in…" sheet for the selected session.
    Handoff {
        pane: usize,
        owner: String,
    },
    /// Open the "Start worker" sheet for the selected session.
    Worker {
        pane: usize,
        owner: String,
    },
    /// End the selected session's live process; the thread stays and resumes on select.
    EndSession {
        pane: usize,
        owner: String,
    },
    More,
    /// Open Settings on its first page.
    Settings,
    /// Open one Settings page directly.
    SettingsPage(crate::preferences::Page),
    /// Open Settings on one setting and mark it.
    Setting(crate::preferences::SearchField),
    CheckForUpdates,
    Shortcuts,
    Routines,
    Inbox,
    AllSessions,
    Usage,
    /// View and session actions.
    ToggleSidebar,
    ToggleChanges,
    FindInTranscript,
    ChooseModel,
    /// Thread actions for the open thread.
    RenameThread,
    ArchiveThread,
    /// Run a repository action declared in `[actions.<name>]`.
    ProjectAction {
        name: String,
    },
    /// Jump to a thread matched via host-side full-text transcript search.
    TranscriptHit {
        project: PathBuf,
        route: Route,
        thread_id: String,
        parent_thread_id: Option<String>,
        worker: bool,
        title: String,
        updated_at: i64,
        query: String,
    },
    /// A non-selectable arcade section header.
    Section(Section),
}

impl Target {
    fn section(&self) -> Section {
        match self {
            Self::Fleet(_) | Self::Thread(..) | Self::Saved(..) => Section::Threads,
            Self::TranscriptHit { .. } => Section::Transcripts,
            Self::Project(..) | Self::Route(..) | Self::NewProject => Section::Projects,
            Self::Settings | Self::SettingsPage(_) | Self::Setting(_) | Self::Memory => {
                Section::Settings
            }
            Self::Section(section) => *section,
            _ => Section::Commands,
        }
    }

    fn cartridge(&self) -> Option<Cartridge> {
        match self {
            Self::Project(_, route) | Self::Route(_, route) | Self::NewThreadOn(route) => {
                Some(cartridge_for_route(route))
            }
            Self::TranscriptHit {
                route,
                worker,
                parent_thread_id,
                ..
            } => Some(if *worker || parent_thread_id.is_some() {
                Cartridge::Worker
            } else {
                cartridge_for_route(route)
            }),
            Self::Fleet(destination) => destination
                .scope
                .as_ref()
                .map(|scope| cartridge_for_route(&scope.route)),
            _ => None,
        }
    }

    fn shortcut(&self) -> Option<Command> {
        match self {
            // The shortcut opens Settings; a page target is reached by moving inside
            // it, so the keycap is not repeated on every subpage.
            Self::Settings => Some(Command::Settings),
            Self::ToggleSidebar => Some(Command::Sidebar),
            Self::ToggleChanges => Some(Command::Changes),
            Self::FindInTranscript => Some(Command::Find),
            Self::NewThreadHere => Some(Command::New),
            Self::Shortcuts => Some(Command::Shortcuts),
            _ => None,
        }
    }

    fn selectable(&self) -> bool {
        !matches!(self, Self::Section(_))
    }
}

#[derive(Clone)]
struct Item {
    title: String,
    context: String,
    highlights: Vec<ox_desk_core::transcript_search::TranscriptHighlightSpan>,
    /// More words that find this row, which it does not show.
    keywords: &'static str,
    target: Target,
    online: bool,
    section: Section,
    icon: Option<Cartridge>,
    shortcut: Option<Command>,
    parent: Option<Target>,
    subordinate: bool,
    depth: usize,
    matched: bool,
}

fn palette_role(
    row: &ThreadRow,
    origin: Option<&ox_desk_core::origin::Origin>,
    has_parent: bool,
) -> Option<&'static str> {
    if let Some(origin) = origin {
        return (origin.relation != ox_desk_core::origin::Relation::Handoff
            && origin.handoff.is_none())
        .then_some("Worker");
    }
    if row.worker {
        Some("Worker")
    } else if has_parent {
        Some("Subagent")
    } else {
        None
    }
}

fn palette_parent(
    row: &ThreadRow,
    origin: Option<&ox_desk_core::origin::Origin>,
    indexed: Option<&ParentLink>,
) -> Option<ParentLink> {
    if let Some(origin) = origin {
        return ParentLink::from_origin(origin);
    }
    indexed.cloned().or_else(|| {
        Some(ParentLink {
            project: row.cwd.clone(),
            id: row.parent_thread_id.clone()?,
            title: None,
            route: None,
        })
    })
}

impl Item {
    fn new(title: String, context: String, target: Target, online: bool) -> Self {
        let section = target.section();
        let icon = target.cartridge();
        let shortcut = target.shortcut();
        Self {
            title,
            context,
            highlights: Vec::new(),
            keywords: "",
            target,
            online,
            section,
            icon,
            shortcut,
            parent: None,
            subordinate: false,
            depth: 0,
            matched: true,
        }
    }

    fn header(section: Section) -> Self {
        Self {
            title: section.title().into(),
            context: String::new(),
            highlights: Vec::new(),
            keywords: "",
            target: Target::Section(section),
            online: false,
            section,
            icon: None,
            shortcut: None,
            parent: None,
            subordinate: false,
            depth: 0,
            matched: false,
        }
    }

    fn selectable(&self) -> bool {
        self.online && self.target.selectable()
    }
}

/// The next selectable row in `direction` (`1` down, `-1` up), staying put at
/// either end. Section headers are skipped so the keyboard never lands on one.
fn step(rows: &[Item], cursor: usize, direction: i32) -> usize {
    if rows.is_empty() {
        return 0;
    }
    let mut at = cursor.min(rows.len() - 1);
    for _ in 0..rows.len() {
        let next = at as i64 + direction as i64;
        if next < 0 || next >= rows.len() as i64 {
            return cursor.min(rows.len() - 1);
        }
        at = next as usize;
        if rows[at].selectable() {
            return at;
        }
    }
    cursor
}

fn first_selectable(rows: &[Item]) -> usize {
    rows.iter()
        .position(|item| item.matched && item.selectable())
        .or_else(|| rows.iter().position(Item::selectable))
        .unwrap_or_default()
}

/// Rows per section when the palette opens with no query. Every cabinet stays
/// visible in the modal instead of one list pushing the rest out of reach.
const EMPTY_SECTION_CAP: usize = 4;

/// Insert an arcade section header before the first row of every group.
///
/// While searching, sections are ordered by their best match so an exact
/// `Settings` or command beats a weak fuzzy thread hit. Without a query, or
/// with `is:waiting`, the fixed order keeps NEEDS YOU first.
fn grouped(
    matches: Vec<(i64, Item)>,
    mut context: Vec<Item>,
    searched: bool,
    needs_you_first: bool,
) -> Vec<Item> {
    let mut matches = matches;
    let mut best: HashMap<Section, i64> = HashMap::new();
    if searched && !needs_you_first {
        for (score, item) in &matches {
            if item.target.selectable() {
                best.entry(item.section)
                    .and_modify(|best| *best = (*best).max(*score))
                    .or_insert(*score);
            }
        }
    }
    matches.sort_by(|a, b| {
        let by_section = if searched && !needs_you_first {
            best.get(&b.1.section)
                .copied()
                .unwrap_or(i64::MIN)
                .cmp(&best.get(&a.1.section).copied().unwrap_or(i64::MIN))
                .then_with(|| a.1.section.rank().cmp(&b.1.section.rank()))
        } else {
            a.1.section.rank().cmp(&b.1.section.rank())
        };
        by_section.then_with(|| b.0.cmp(&a.0))
    });
    if !searched {
        let mut seen: HashMap<Section, usize> = HashMap::new();
        matches.retain(|(_, item)| {
            let count = seen.entry(item.section).or_default();
            *count += 1;
            if *count <= EMPTY_SECTION_CAP {
                true
            } else {
                context.push(item.clone());
                false
            }
        });
    }
    let matched = matches.len();
    let mut items: Vec<_> = matches
        .into_iter()
        .map(|(_, item)| item)
        .chain(context)
        .collect();
    let forest: Vec<_> = items
        .iter()
        .enumerate()
        .map(|(i, item)| {
            (
                &item.target,
                item.parent.as_ref(),
                item.subordinate,
                i < matched,
            )
        })
        .collect();
    let projection = crate::session_forest::project(&forest);
    let sections: Vec<_> = items.iter().map(|item| item.section).collect();
    let mut items: Vec<_> = items.drain(..).map(Some).collect();
    let mut rows = Vec::with_capacity(projection.len() + Section::ALL.len());
    let mut current = None;
    for row in projection {
        let mut item = items[row.index].take().expect("forest rows are unique");
        item.depth = row.depth;
        item.matched = row.index < matched;
        item.section = if row.detached {
            Section::Detached
        } else {
            sections[row.first_match]
        };
        if current != Some(item.section) {
            rows.push(Item::header(item.section));
            current = Some(item.section);
        }
        rows.push(item);
    }
    rows
}

/// Settings, its pages and, while searching, the single settings on them. The rail
/// names them, so the palette and Settings agree. The legacy provider page exists
/// only for a file Settings has to have read first, so it is left out.
fn settings_items(searching: bool) -> Vec<Item> {
    use crate::preferences::{Page, RAIL_GROUPS, SearchField, page_title};
    let mut open = Item::new(
        "Open Settings".into(),
        "Every setting, by page".into(),
        Target::Settings,
        true,
    );
    open.keywords = "preferences options configuration";
    let mut items = vec![open];
    for (group, entries) in RAIL_GROUPS {
        for entry in entries.iter().filter(|entry| entry.page != Page::Legacy) {
            let mut item = Item::new(
                entry.title.into(),
                format!("Settings page · {group}"),
                Target::SettingsPage(entry.page),
                true,
            );
            item.keywords = entry.keywords;
            items.push(item);
        }
    }
    if searching {
        items.extend(
            SearchField::ALL
                .into_iter()
                .filter(|field| field.offered())
                .map(|field| {
                    let mut item = Item::new(
                        field.label().into(),
                        format!("Setting · {}", page_title(field.page())),
                        Target::Setting(field),
                        true,
                    );
                    item.keywords = field.keywords();
                    item
                }),
        );
    }
    items
}
#[derive(Default, PartialEq)]
struct Sources {
    query: String,
    catalogs: Vec<Option<(u64, usize, bool)>>,
    commands: Vec<String>,
    owner: Option<String>,
    routes: Vec<String>,
    provider: Option<String>,
    discovery_revision: usize,
    fleet_revision: u64,
    discovering: bool,
    transcript_gen: u64,
    repo_actions_count: usize,
}
pub(super) struct State {
    sources: Option<Sources>,
    requested: Option<String>,
    input: Entity<InputState>,
    rows: Vec<Item>,
    cursor: usize,
    scroll: UniformListScrollHandle,
    debounce: Option<Task<()>>,
    transcript_task: Option<Task<()>>,
    transcript_query: String,
    transcript_hits: Vec<ox_desk_core::transcript_search::TranscriptSearchHit>,
    transcript_error: Option<String>,
    transcript_gen: u64,
    dismissed_error: Option<String>,
    _input_events: Subscription,
    _command_updates: Subscription,
}

impl Host {
    pub(super) fn palette_keys(window: &Window, cx: &mut Context<Self>) -> Subscription {
        let id = window.window_handle().window_id();
        let view = cx.weak_entity();
        let bindings = crate::keymap::bindings(cx);
        cx.intercept_keystrokes(move |event, window, cx| {
            if window.window_handle().window_id() != id || window.default_prevented() {
                return;
            }
            let key = &event.keystroke;
            let binding = bindings
                .iter()
                .find(|(k, _)| k.modifiers == key.modifiers && k.key == key.key)
                .map(|(_, action)| *action);
            let toggle = binding == Some(ox_desk_core::keys::Command::Palette);
            let reverse_tab = key.modifiers == Modifiers::shift() && key.key == "tab";
            let composer_shortcut = match (
                key.modifiers.platform || key.modifiers.control,
                key.modifiers.alt,
                key.modifiers.shift,
                key.key.as_str(),
            ) {
                (true, false, false, "s") => Some("stash"),
                (true, false, true, "v") => Some("raw"),
                _ => None,
            };
            if binding.is_none()
                && composer_shortcut.is_none()
                && !reverse_tab
                && (key.modifiers != Modifiers::default()
                    || !matches!(key.key.as_str(), "enter" | "escape" | "up" | "down" | "tab"))
            {
                return;
            }
            let _ = view.update(cx, |host, cx| {
                if let Some(workspace) = host.workspace.as_ref().and_then(WeakEntity::upgrade)
                    && workspace.read(cx).visible_host().map(Entity::entity_id)
                        != Some(cx.entity_id())
                {
                    return;
                }
                let plain = key.modifiers == Modifiers::default();
                let escape = plain && key.key == "escape";
                // What covers the conversation takes its own keys.
                let conversation =
                    host.palette.is_none() && host.preferences.is_none() && !host.covered();
                let pane = host.panes[host.active].clone();
                // Every Escape counts, whoever takes it, so that the next one does not stop
                // a turn by accident.
                let escape_on_its_own = escape && pane.update(cx, |pane, _| pane.escape_pressed());
                if conversation
                    && (crate::keymap::program_keeps(key, cfg!(target_os = "macos"))
                        && pane.read(cx).inline_screen_focused(window, cx)
                        || escape && pane.read(cx).escape_is_taken(window))
                {
                    return;
                }
                if let Some(shortcut) = composer_shortcut {
                    if conversation
                        && !host.drawer_open
                        && pane.update(cx, |pane, cx| pane.composer_key(shortcut, window, cx))
                    {
                        cx.stop_propagation();
                        return;
                    }
                    if binding.is_none() {
                        return;
                    }
                }
                if toggle {
                    host.toggle_palette(window, cx);
                } else if let Some(state) = &mut host.palette {
                    if state.input.update(cx, |field, cx| {
                        field.marked_text_range(window, cx).is_some()
                    }) {
                        return;
                    }
                    if binding.is_some() {
                        cx.stop_propagation();
                        return;
                    }
                    match key.key.as_str() {
                        "escape" => host.close_palette(window, cx),
                        "enter" => host.choose_palette(window, cx),
                        _ => {
                            let backwards = key.key == "up" || reverse_tab;
                            state.cursor =
                                step(&state.rows, state.cursor, if backwards { -1 } else { 1 });
                            state
                                .scroll
                                .scroll_to_item(state.cursor, ScrollStrategy::Center);
                            cx.notify();
                        }
                    }
                } else if host.shortcut_list.is_some()
                    && (key.key == "escape" || binding == Some(Command::Shortcuts))
                {
                    host.toggle_shortcut_list(window, cx);
                } else if host.pending_worktree_start.is_some() && escape {
                    host.cancel_pending_worktree_start(window, cx);
                } else if host.covered() && host.preferences.is_some() && escape {
                    // Settings underneath listens for Esc as well, so close the
                    // top layer here.
                    host.close_top_overlay(window, cx);
                } else if host.covered() && binding.is_none() {
                    // A picker or a game takes its own keys.
                    return;
                } else if escape && conversation && host.usage_open {
                    // Before anything under the popover.
                    host.usage_open = false;
                    cx.notify();
                } else if escape && pane.update(cx, |pane, cx| pane.close_find(window, cx)) {
                    // Esc closed the transcript Find bar and returned focus.
                } else if host.sidebar_edit.is_some() && escape {
                    host.cancel_sidebar_edit(window, cx);
                } else if host.drawer_open && escape {
                    host.close_drawer(window, cx);
                } else if escape
                    && conversation
                    && pane.update(cx, |pane, cx| pane.escape(escape_on_its_own, window, cx))
                {
                    // The conversation closed something, or stopped the running turn.
                } else if !escape
                    && plain
                    && binding.is_none()
                    && conversation
                    && !host.drawer_open
                    && pane.update(cx, |pane, cx| pane.composer_key(&key.key, window, cx))
                {
                    // The composer's list or its prompt history used the key.
                } else if let Some(action) = binding {
                    if !host.shortcut(action, window, cx) {
                        return;
                    }
                } else {
                    return;
                }
                window.prevent_default();
                cx.stop_propagation();
            });
        })
    }
    /// Note an Escape that closed something over this view, so that the next one does not
    /// stop a turn by accident.
    pub(crate) fn escape_pressed(&self, cx: &mut Context<Self>) {
        self.panes[self.active].update(cx, |pane, _| pane.escape_pressed());
    }
    pub(super) fn palette_button(&self, cx: &mut Context<Self>) -> gpui_component::button::Button {
        let shortcut = crate::keymap::label(Command::Palette);
        let p = Palette::get(cx);
        crate::kit::icon_button(
            p,
            "command-palette",
            ">_",
            format!("Commands · {shortcut}"),
            cx.listener(|s, _, window, cx| s.show_palette(window, cx)),
        )
        .text_color(rgb(p.fg))
        .font_family(crate::appearance::LABEL_FONT)
    }
    pub(super) fn toggle_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.palette.is_some() {
            self.close_palette(window, cx);
        } else {
            self.show_palette(window, cx);
        }
    }
    fn show_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.close_drawer(window, cx);
        if self.palette.is_some() {
            return;
        }
        self.panes[self.active].update(cx, |pane, _| pane.focus_editor_for = None);
        self.begin_overlay(window, cx);
        let input = field(
            "",
            "Find threads, projects, routes or commands · @host",
            false,
            window,
            cx,
        );
        let events = cx.subscribe(&input, |s, input, event: &InputEvent, cx| {
            if !matches!(event, InputEvent::Change) {
                return;
            }
            let query = input.read(cx).value().trim().to_owned();
            s.reset_palette_search(cx);
            let Some(state) = s.palette.as_mut() else {
                return;
            };
            state.cursor = 0;
            state.scroll.scroll_to_item(0, ScrollStrategy::Top);
            let scoped = crate::app::fleet::Query::parse(&query.to_lowercase()).scoped();
            if !query.is_empty() && !query.starts_with('/') {
                cx.emit(crate::app::fleet::EnsureInventory {
                    query: query.to_lowercase(),
                });
            }
            if !scoped && !query.is_empty() && !query.starts_with('/') {
                state.debounce = Some(cx.spawn(async move |this, cx| {
                    cx.background_executor()
                        .timer(std::time::Duration::from_millis(140))
                        .await;
                    let _ = this.update(cx, |s, cx| s.start_palette_search(&query, cx));
                }));
            }
            cx.notify();
        });
        let pane = self.panes[self.active].clone();
        let updates = cx.observe(&pane, |s, _, cx| {
            if s.palette.is_some() {
                cx.notify();
            }
        });
        input.read(cx).focus_handle(cx).focus(window, cx);
        let focus = input.read(cx).focus_handle(cx);
        let view = cx.weak_entity();
        window.on_next_frame(move |w, cx| {
            if view.upgrade().is_some_and(|h| h.read(cx).palette.is_some()) {
                focus.focus(w, cx);
            }
        });
        self.palette = Some(State {
            input,
            sources: None,
            requested: None,
            rows: vec![],
            cursor: 0,
            scroll: Default::default(),
            debounce: None,
            transcript_task: None,
            transcript_query: String::new(),
            transcript_hits: Vec::new(),
            transcript_error: None,
            transcript_gen: 0,
            dismissed_error: None,
            _input_events: events,
            _command_updates: updates,
        });
        cx.notify();
    }
    fn reset_palette_search(&mut self, cx: &mut Context<Self>) {
        if let Some(state) = &mut self.palette {
            state.debounce = None;
            state.transcript_task = None;
            state.transcript_query.clear();
            state.transcript_hits.clear();
            state.transcript_error = None;
            state.transcript_gen = state.transcript_gen.wrapping_add(1);
            state.requested = None;
        }
        for pane in &self.panes {
            pane.update(cx, |p, _| {
                if let Some(store) = &mut p.store {
                    let _ = store.palette_search("");
                }
            });
        }
    }
    pub(super) fn refresh_palette_search(&mut self, cx: &mut Context<Self>) {
        if let Some(query) = self
            .palette
            .as_ref()
            .and_then(|state| state.requested.clone())
        {
            self.start_palette_search(&query, cx);
        }
    }
    fn start_palette_search(&mut self, query: &str, cx: &mut Context<Self>) {
        if self
            .palette
            .as_ref()
            .is_none_or(|s| s.input.read(cx).value().trim() != query)
        {
            return;
        }
        self.palette.as_mut().unwrap().requested = Some(query.into());
        let search_link = self.link.clone();
        let search_text = query.to_owned();
        let bg = cx.background_spawn(async move {
            search_link.search_transcripts(ox_desk_core::transcript_search::TranscriptSearchQuery {
                query: search_text,
                project: None,
                scope: None,
                include_all_projects: true,
                limit: Some(16),
            })
        });
        let expected_query = query.to_owned();
        self.palette.as_mut().unwrap().transcript_task = Some(cx.spawn(async move |this, cx| {
            let result = bg.await;
            let _ = this.update(cx, |s, cx| {
                let Some(state) = s.palette.as_mut() else {
                    return;
                };
                if state.input.read(cx).value().trim() != expected_query {
                    return;
                }
                state.transcript_query = expected_query;
                match result {
                    Ok(hits) => {
                        state.transcript_error = None;
                        state.transcript_hits = hits;
                    }
                    Err(err) => {
                        state.transcript_hits.clear();
                        state.transcript_error = Some(err.to_string());
                    }
                }
                state.transcript_gen = state.transcript_gen.wrapping_add(1);
                cx.notify();
            });
        }));
        let mut profiles = HashSet::new();
        for pane in &self.panes {
            let p = pane.read(cx);
            let Some(store) = &p.store else {
                continue;
            };
            if !matches!(
                store.state(),
                Connection::Ready | Connection::SignInRequired
            ) || !profiles.insert((p.project.clone(), p.route.runtime, p.route.is_api()))
            {
                continue;
            }
            if store.palette_query() == query {
                continue;
            }
            pane.update(cx, |p, _| {
                if let Err(e) = p.store.as_mut().unwrap().palette_search(query) {
                    self.message = Some(e.to_string());
                }
                let _ = p.wake.try_send(());
            });
        }
        cx.notify();
    }
    pub(crate) fn hide_palette(&mut self, cx: &mut Context<Self>) {
        if self.palette.take().is_some() {
            self.reset_palette_search(cx);
            cx.notify();
        }
    }
    fn close_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.palette.take().is_none() {
            return;
        }
        self.reset_palette_search(cx);
        self.end_overlay(window, cx);
    }
    fn open_launch_sheet(
        &mut self,
        pane: usize,
        owner: String,
        kind: LaunchKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.active == pane {
            self.switch(pane, window, cx);
            self.panes[pane].update(cx, |p, cx| {
                if p.store.as_ref().and_then(|s| s.selected()) == Some(owner.as_str()) {
                    p.request_launch(kind, cx);
                }
            });
        }
    }
    fn palette_items(&self, query: &str, cx: &App) -> Vec<Item> {
        let active = self.panes[self.active].read(cx);
        let project = &active.project;
        let mut items = settings_items(!query.is_empty());
        let mut add = |title: String, context: String, target: Target| {
            items.push(Item::new(title, context, target, true));
            items.len() - 1
        };
        let mut overrides = Vec::new();
        let mut identities = HashMap::new();
        let mut by_route = HashMap::new();
        let mut by_runtime = HashMap::new();
        let mut by_project = HashMap::new();
        add(
            "Open project terminal".into(),
            format!("Local shell · {}", project.display()),
            Target::LocalTerminal,
        );
        if self.link.remote().is_none() {
            add(
                "Open OX Memory".into(),
                "Review saved project preferences and memories on this computer".into(),
                Target::Memory,
            );
        }
        if active
            .store
            .as_ref()
            .is_some_and(|store| store.state() == &Connection::Ready)
        {
            add(
                format!("New thread in {}", project_label(project)),
                format!("In {} · {}", project.display(), active.route.label()),
                Target::NewThreadHere,
            );
        }
        if let Some(defined) = &self.discovery.defined {
            if defined.scratch {
                add(
                    "New thread".into(),
                    "Start a session without a project or folder".into(),
                    Target::NewThread,
                );
                for (route, default) in crate::defined::thread_routes(defined) {
                    add(
                        format!("New thread with {}", route.label()),
                        if default {
                            "The default for new threads".into()
                        } else {
                            "Start a session without a project, on this route".into()
                        },
                        Target::NewThreadOn(route),
                    );
                }
            }
            add(
                "New project".into(),
                "Define a project: a name, a repository and its folders".into(),
                Target::NewProject,
            );
            if defined.error.is_some() && defined.repair {
                add(
                    "Repair projects file".into(),
                    crate::defined::REPAIR_COPY.into(),
                    Target::RepairProjects,
                );
            }
        }
        for act in &active.repo_actions {
            let desc = match &act.description {
                Some(d) if !d.trim().is_empty() => format!("Repository action · {d}"),
                _ => format!("Repository action · {}", act.command_display),
            };
            add(
                format!("Run action: {}", act.label),
                desc,
                Target::ProjectAction {
                    name: act.name.clone(),
                },
            );
        }
        add(
            "Toggle sidebar".into(),
            "View · Show or hide the project sidebar".into(),
            Target::ToggleSidebar,
        );
        add(
            "Toggle Changes & plan".into(),
            "View · Show or hide the current thread's changes and plan".into(),
            Target::ToggleChanges,
        );
        add(
            "Find in transcript".into(),
            "View · Find text in the current transcript".into(),
            Target::FindInTranscript,
        );
        add(
            "Choose model / harness".into(),
            "View · Pick the agent, model or billing route for the composer".into(),
            Target::ChooseModel,
        );
        add(
            "Keyboard shortcuts".into(),
            "View · Every shortcut and what it does".into(),
            Target::Shortcuts,
        );
        add(
            "Usage".into(),
            "View · Subscription limits and this session’s use".into(),
            Target::Usage,
        );
        add(
            "Routines".into(),
            "Scheduled runs on this host".into(),
            Target::Routines,
        );
        if self.workspace.is_some() {
            add(
                "Inbox".into(),
                "Sessions on every host that need an answer".into(),
                Target::Inbox,
            );
            add(
                "Browse all sessions".into(),
                "Every saved session on every host".into(),
                Target::AllSessions,
            );
        }
        if crate::updates::supported(cx) {
            add(
                "Check for updates".into(),
                format!("OX {} on this computer", crate::version::VERSION),
                Target::CheckForUpdates,
            );
        }
        if self.discovery.pending == 0 {
            add(
                "Refresh sessions".into(),
                "Find saved sessions from the native CLIs".into(),
                Target::Refresh,
            );
        }
        if let Some(store) = &active.store
            && let Some(owner) = store.selected()
            && store.state() == &Connection::Ready
            && !store.in_terminal(owner)
        {
            if let Some(result) =
                crate::views::compose::typed_launch(owner, query, active.route.runtime)
            {
                let pane = self.active;
                let target = match query {
                    "/worker" => Target::Worker {
                        pane,
                        owner: owner.into(),
                    },
                    "/handoff" => Target::Handoff {
                        pane,
                        owner: owner.into(),
                    },
                    _ => Target::TypedLaunch {
                        pane,
                        owner: owner.into(),
                        text: query.to_owned(),
                    },
                };
                let (title, context, online) = match target {
                    Target::Worker { .. } => (
                        "Start worker…".into(),
                        active.route.label().to_string(),
                        true,
                    ),
                    Target::Handoff { .. } => (
                        "Continue in…".into(),
                        active.route.label().to_string(),
                        true,
                    ),
                    _ => match result {
                        Ok(_) => (
                            query.to_owned(),
                            format!("Run from {} · {}", project.display(), active.route.label()),
                            true,
                        ),
                        Err(e) => (query.to_owned(), e, false),
                    },
                };
                return vec![Item::new(title, context, target, online)];
            }
            if active.route.runtime.supports_workers() {
                add(
                    "Start worker…".into(),
                    "Run a task in a worker under this session · /worker [@host] codex[:<model>] [--mode <mode>] [--goal] <task>".into(),
                    Target::Worker {
                        pane: self.active,
                        owner: owner.to_owned(),
                    },
                );
            }
            add(
                "Continue in…".into(),
                "Hand off this conversation to another runtime, billing route or model · /handoff <codex|claude|antigravity> [--mode <mode>] <request>".into(),
                Target::Handoff {
                    pane: self.active,
                    owner: owner.to_owned(),
                },
            );
        }
        if let Some(store) = &active.store
            && let Some(owner) = store.selected()
            && store.can_end_session(owner)
        {
            add(
                "End session".into(),
                "Stop this thread's live process. It stays in the list and resumes when selected"
                    .into(),
                Target::EndSession {
                    pane: self.active,
                    owner: owner.to_owned(),
                },
            );
        }
        if let Some(store) = &active.store
            && store.selected().is_some()
            && store.can_edit_thread_metadata()
        {
            add(
                "Rename thread".into(),
                "Name this thread across every client".into(),
                Target::RenameThread,
            );
            add(
                "Archive thread".into(),
                "Archive this thread once it is safe to".into(),
                Target::ArchiveThread,
            );
        }
        if let Some(store) = &active.store
            && store.state() == &Connection::Ready
            && !store.selected().is_some_and(|id| store.in_terminal(id))
        {
            for (cmd, hint) in palette_command_choices(store) {
                let text = if query.split_whitespace().next() == Some(cmd.as_str()) {
                    query
                } else {
                    cmd.as_str()
                };
                add(
                    text.into(),
                    format!(
                        "{} command · {} · {hint}",
                        store.runtime_name(),
                        active.route.label()
                    ),
                    Target::Command {
                        pane: self.active,
                        owner: store.selected().map(str::to_owned),
                        text: text.into(),
                    },
                );
            }
        }
        let search_query = query;
        let query = query.to_lowercase();
        let selection = crate::app::fleet::Query::parse(&query);
        let scoped = !query.starts_with('/') && selection.scoped();
        let fleet: Vec<_> = if !query.is_empty() && !query.starts_with('/') {
            self.workspace
                .as_ref()
                .and_then(WeakEntity::upgrade)
                .map(|w| {
                    w.read(cx).palette_rows(
                        &selection,
                        Some((self.link.remote().map(|h| h.id.as_str()), &self.sidebar)),
                        cx,
                    )
                })
                .unwrap_or_default()
                .into_iter()
                .map(|r| {
                    let context = r
                        .role
                        .map_or(r.context.clone(), |role| format!("{role} · {}", r.context));
                    let mut item = Item::new(r.title, context, Target::Fleet(r.target), r.online);
                    item.subordinate = r.role.is_some();
                    item.parent = r.parent.map(Target::Fleet);
                    // Both live tokens may be in the query; each row keeps the
                    // section its own state earns.
                    item.section = if r.needs_you {
                        Section::NeedsYou
                    } else {
                        Section::Threads
                    };
                    let score = r
                        .eligible
                        .then(|| search::rank(&selection.text, &item.title, &item.context))
                        .flatten();
                    (score, item)
                })
                .collect()
        } else {
            vec![]
        };
        let (mut matches, mut context) = (Vec::new(), Vec::new());
        for (score, item) in fleet {
            if let Some(score) = score {
                matches.push((score, item));
            } else {
                context.push(item);
            }
        }
        if scoped {
            return grouped(matches, context, true, selection.waiting);
        }
        let mut preview_matches = HashMap::new();
        let mut threads = HashSet::new();
        let mut projects = HashSet::new();
        for (i, pane) in self.panes.iter().enumerate() {
            let p = pane.read(cx);
            if projects.insert(p.project.clone()) {
                let route = self.recent.route(&p.project);
                let label = p
                    .project
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned();
                add(
                    label,
                    format!("Project · {} · {}", p.project.display(), route.label()),
                    Target::Project(p.project.clone(), route),
                );
            }
            if let Some(store) = &p.store {
                for r in store.threads().iter().chain(store.palette_rows()) {
                    let scope = Scope {
                        runtime: p.route.runtime,
                        api: r.saved_claude_api().unwrap_or(p.route.is_api()),
                    };
                    let mkey = crate::sidebar_state::ThreadMetaKey::new(
                        p.project.clone(),
                        scope.runtime,
                        r.id.clone(),
                    );
                    let meta = self.sidebar.thread(&mkey);
                    if meta.is_some_and(|m| m.hidden) {
                        continue;
                    }
                    if self.archived(&p.project, scope, &r.id, cx)
                        || !threads.insert((&p.project, scope, &r.id))
                    {
                        continue;
                    }
                    let target = Target::Thread(i, r.id.clone());
                    if let Some(score) = search::preview_rank(&query, &r.preview) {
                        preview_matches.insert(target.clone(), score);
                    }
                    if let Some(score) = search::preview_rank(&query, r.title()) {
                        preview_matches
                            .entry(target.clone())
                            .and_modify(|s| *s = (*s).max(score))
                            .or_insert(score);
                    }
                    let (owner_route, status) = self.project_row_state(&p.project, r, scope, cx);
                    let route = owner_route.as_ref().map(Route::label).unwrap_or_else(|| {
                        format!(
                            "{} · {}",
                            r.model_provider,
                            r.model.as_deref().unwrap_or("Choose model")
                        )
                    });
                    let title = meta
                        .and_then(|m| m.custom_title.clone())
                        .unwrap_or_else(|| r.title().to_owned());
                    let identity = (p.project.clone(), scope, r.id.clone());
                    let workers = self.workers.read(cx);
                    let origin = store
                        .origin(&r.id)
                        .or_else(|| workers.origins.get(&identity));
                    let parent = palette_parent(r, origin, workers.parents.get(&identity));
                    let role = palette_role(r, origin, parent.is_some());
                    identities.insert((p.project.clone(), scope, r.id.clone()), target.clone());
                    for runtime in [Some(scope.runtime), None] {
                        crate::session_forest::record_candidate(
                            &mut by_project,
                            (identity.0.clone(), identity.2.clone(), runtime),
                            target.clone(),
                        );
                    }
                    crate::session_forest::record_candidate(
                        &mut by_runtime,
                        (scope.runtime, r.id.clone()),
                        target.clone(),
                    );
                    if let Some(route) = owner_route.as_ref() {
                        by_route.insert(
                            (p.project.clone(), route.clone(), r.id.clone()),
                            target.clone(),
                        );
                    }
                    let label = role.unwrap_or("Lead");
                    let index = add(
                        title,
                        format!("{label} · {} · {route}", p.project.display()),
                        target,
                    );
                    overrides.push((
                        index,
                        status,
                        owner_route,
                        role.is_some(),
                        parent,
                        origin.is_none().then_some(scope),
                        origin.and_then(|o| o.parent.runtime),
                    ));
                }
            }
        }
        for saved in self.discovery.all() {
            let r = &saved.row;
            let mkey = crate::sidebar_state::ThreadMetaKey::new(
                r.cwd.clone(),
                saved.scope.runtime,
                r.id.clone(),
            );
            let meta = self.sidebar.thread(&mkey);
            if meta.is_some_and(|m| m.hidden) {
                continue;
            }
            if self.archived(&r.cwd, saved.scope, &r.id, cx)
                || !threads.insert((&r.cwd, saved.scope, &r.id))
            {
                continue;
            }
            let target = Target::Saved(r.cwd.clone(), saved.scope, r.id.clone());
            if let Some(score) = search::preview_rank(&query, &r.preview) {
                preview_matches.insert(target.clone(), score);
            }
            if let Some(score) = search::preview_rank(&query, r.title()) {
                preview_matches
                    .entry(target.clone())
                    .and_modify(|s| *s = (*s).max(score))
                    .or_insert(score);
            }
            let (owner_route, status) = self.project_row_state(&r.cwd, r, saved.scope, cx);
            let route = owner_route;
            let label = route
                .as_ref()
                .map(Route::label)
                .unwrap_or_else(|| r.model_provider.clone());
            let title = meta
                .and_then(|m| m.custom_title.clone())
                .unwrap_or_else(|| r.title().to_owned());
            let identity = (r.cwd.clone(), saved.scope, r.id.clone());
            let workers = self.workers.read(cx);
            let origin = workers.origins.get(&identity);
            let parent = palette_parent(r, origin, workers.parents.get(&identity));
            let role = palette_role(r, origin, parent.is_some());
            identities.insert((r.cwd.clone(), saved.scope, r.id.clone()), target.clone());
            for runtime in [Some(saved.scope.runtime), None] {
                crate::session_forest::record_candidate(
                    &mut by_project,
                    (identity.0.clone(), identity.2.clone(), runtime),
                    target.clone(),
                );
            }
            crate::session_forest::record_candidate(
                &mut by_runtime,
                (saved.scope.runtime, r.id.clone()),
                target.clone(),
            );
            if let Some(route) = route.as_ref() {
                by_route.insert((r.cwd.clone(), route.clone(), r.id.clone()), target.clone());
            }
            let role_label = role.unwrap_or("Lead");
            let index = add(
                title,
                format!("{role_label} · {} · {label}", r.cwd.display()),
                target,
            );
            overrides.push((
                index,
                status,
                route.clone(),
                role.is_some(),
                parent,
                origin.is_none().then_some(saved.scope),
                origin.and_then(|o| o.parent.runtime),
            ));
            if let Some(route) = route
                && projects.insert(r.cwd.clone())
            {
                add(
                    r.cwd
                        .file_name()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .into_owned(),
                    format!("Project · {} · {label}", r.cwd.display()),
                    Target::Project(r.cwd.clone(), route),
                );
            }
        }
        for recent in &self.recent.recent {
            if projects.insert(recent.project.clone()) {
                let route = self.recent.route(&recent.project);
                let label = recent
                    .project
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned();
                add(
                    label,
                    format!("Project · {} · {}", recent.project.display(), route.label()),
                    Target::Project(recent.project.clone(), route),
                );
            }
        }
        for route in ox_desk_core::runtime::Runtime::routes(self.models.read(cx)) {
            add(
                route.label(),
                format!("Billing route · {}", project.display()),
                Target::Route(project.clone(), route),
            );
        }
        for (index, status, route, subordinate, parent, native_scope, origin_runtime) in overrides {
            if let Some(item) = items.get_mut(index) {
                item.section = if status == Some("Needs you") {
                    Section::NeedsYou
                } else {
                    Section::Threads
                };
                item.icon = route.as_ref().map(cartridge_for_route);
                item.subordinate = subordinate;
                item.parent = parent.and_then(|parent| {
                    let exact = parent.route.as_ref().and_then(|route| {
                        by_route.get(&(parent.project.clone(), route.clone(), parent.id.clone()))
                    });
                    exact
                        .or_else(|| {
                            if let Some(scope) = native_scope {
                                identities
                                    .get(&(parent.project, scope, parent.id.clone()))
                                    .or_else(|| {
                                        by_runtime.get(&(scope.runtime, parent.id))?.as_ref()
                                    })
                            } else if parent.route.is_none() {
                                by_project
                                    .get(&(parent.project, parent.id, origin_runtime))?
                                    .as_ref()
                            } else {
                                None
                            }
                        })
                        .cloned()
                });
            }
        }
        // A fleet edge can point at the active host. Use its native palette
        // item when available so linked workers share the same visible lead.
        let active_host = self.link.remote().map(|host| host.id.as_str());
        let local_fleet: HashMap<_, _> = context
            .iter()
            .filter_map(|item| {
                let Target::Fleet(target) = &item.target else {
                    return None;
                };
                if target.host.as_deref() != active_host {
                    return None;
                }
                let scope = target.scope.as_ref()?;
                let identity = (
                    scope.project.clone(),
                    Scope {
                        runtime: scope.route.runtime,
                        api: scope.route.is_api(),
                    },
                    target.thread.clone()?,
                );
                Some((
                    item.target.clone(),
                    (identities.get(&identity)?.clone(), item.parent.clone()),
                ))
            })
            .collect();
        let cross_host_parents: HashMap<_, _> = local_fleet
            .values()
            .filter_map(|(target, parent)| Some((target.clone(), parent.clone()?)))
            .collect();
        context.retain(|item| !local_fleet.contains_key(&item.target));
        for item in context
            .iter_mut()
            .chain(matches.iter_mut().map(|(_, item)| item))
            .chain(items.iter_mut())
        {
            if item.subordinate && item.parent.is_none() {
                item.parent = cross_host_parents.get(&item.target).cloned();
            }
            if let Some((target, _)) = item
                .parent
                .as_ref()
                .and_then(|parent| local_fleet.get(parent))
            {
                item.parent = Some(target.clone());
            }
        }
        for item in items {
            let score = search::rank(&query, &item.title, &item.context)
                .max(search::keyword_rank(&query, &item.title, item.keywords))
                .max(preview_matches.get(&item.target).copied())
                .or_else(|| {
                    let Target::Thread(pane, ref id) = item.target else {
                        return None;
                    };
                    let project = &self.panes[pane].read(cx).project;
                    self.panes
                        .iter()
                        .any(|pane| {
                            let p = pane.read(cx);
                            p.project == *project
                                && p.store.as_ref().is_some_and(|s| s.palette_contains(id))
                        })
                        .then_some(-1000)
                });
            if let Some(score) = score {
                matches.push((score, item));
            } else if matches!(item.target, Target::Thread(..) | Target::Saved(..)) {
                context.push(item);
            }
        }
        if self.panes.iter().any(|pane| {
            pane.read(cx)
                .store
                .as_ref()
                .is_some_and(|store| store.palette_has_more_for(search_query))
        }) {
            let mut more = Item::new(
                "More matching threads".into(),
                "Search older sessions".into(),
                Target::More,
                true,
            );
            more.section = Section::Threads;
            matches.push((-5000, more));
        }
        if let Some(state) = &self.palette
            && !query.is_empty()
            && state.transcript_query == query
        {
            let workers = self.workers.read(cx);
            let mut transcript_identities: HashMap<(PathBuf, Scope, String), Target> =
                HashMap::new();
            let mut transcript_by_route: HashMap<(PathBuf, Route, String), Target> = HashMap::new();
            let mut transcript_by_project: HashMap<
                (PathBuf, String, Option<Runtime>),
                Option<Target>,
            > = HashMap::new();
            let mut transcript_by_runtime: HashMap<(Runtime, String), Option<Target>> =
                HashMap::new();

            let mut prepared_hits = Vec::with_capacity(state.transcript_hits.len());
            for hit in &state.transcript_hits {
                let hit_scope = Scope {
                    runtime: hit.scope.route.runtime,
                    api: hit.scope.route.is_api(),
                };
                if self.archived(&hit.scope.project, hit_scope, &hit.thread_id, cx) {
                    continue;
                }
                let mkey = crate::sidebar_state::ThreadMetaKey::new(
                    hit.scope.project.clone(),
                    hit_scope.runtime,
                    hit.thread_id.clone(),
                );
                if self.sidebar.thread(&mkey).is_some_and(|m| m.hidden) {
                    continue;
                }
                let identity = (hit.scope.project.clone(), hit_scope, hit.thread_id.clone());
                let live_origin = self.panes.iter().find_map(|p| {
                    let pane = p.read(cx);
                    if pane.project == hit.scope.project
                        && pane.route.runtime == hit_scope.runtime
                        && pane.route.is_api() == hit_scope.api
                    {
                        pane.store.as_ref()?.origin(&hit.thread_id).cloned()
                    } else {
                        None
                    }
                });
                let origin = live_origin
                    .as_ref()
                    .or_else(|| workers.origins.get(&identity));
                let discovered_row = self
                    .discovery
                    .all()
                    .find(|s| {
                        s.scope == hit_scope
                            && s.row.cwd == hit.scope.project
                            && s.row.id == hit.thread_id
                    })
                    .map(|s| &s.row);
                let live_row = self.panes.iter().find_map(|p| {
                    let pane = p.read(cx);
                    if pane.project == hit.scope.project
                        && pane.route.runtime == hit_scope.runtime
                        && pane.route.is_api() == hit_scope.api
                    {
                        pane.store
                            .as_ref()
                            .and_then(|s| s.catalog_row(&hit.thread_id).cloned())
                    } else {
                        None
                    }
                });
                let effective_parent_id = hit
                    .parent_thread_id
                    .clone()
                    .or_else(|| live_row.as_ref().and_then(|r| r.parent_thread_id.clone()))
                    .or_else(|| discovered_row.and_then(|r| r.parent_thread_id.clone()));
                let effective_worker = hit.worker
                    || live_row.as_ref().is_some_and(|r| r.worker)
                    || discovered_row.is_some_and(|r| r.worker)
                    || origin.is_some_and(|o| {
                        o.relation != ox_desk_core::origin::Relation::Handoff && o.handoff.is_none()
                    });
                let parent_link = if let Some(o) = origin {
                    ParentLink::from_origin(o)
                } else {
                    workers.parents.get(&identity).cloned().or_else(|| {
                        Some(ParentLink {
                            project: hit.scope.project.clone(),
                            id: effective_parent_id.clone()?,
                            title: None,
                            route: None,
                        })
                    })
                };
                let subordinate = if let Some(o) = origin {
                    o.relation != ox_desk_core::origin::Relation::Handoff && o.handoff.is_none()
                } else {
                    effective_worker || parent_link.is_some()
                };
                let role_label = if effective_worker {
                    "Worker"
                } else if subordinate {
                    "Subagent"
                } else {
                    "Lead"
                };
                let target = Target::TranscriptHit {
                    project: hit.scope.project.clone(),
                    route: hit.scope.route.clone(),
                    thread_id: hit.thread_id.clone(),
                    parent_thread_id: effective_parent_id,
                    worker: effective_worker,
                    title: hit.title.clone(),
                    updated_at: hit.updated_at,
                    query: query.to_owned(),
                };
                transcript_identities.insert(identity.clone(), target.clone());
                transcript_by_route.insert(
                    (
                        hit.scope.project.clone(),
                        hit.scope.route.clone(),
                        hit.thread_id.clone(),
                    ),
                    target.clone(),
                );
                for runtime in [Some(hit_scope.runtime), None] {
                    crate::session_forest::record_candidate(
                        &mut transcript_by_project,
                        (identity.0.clone(), identity.2.clone(), runtime),
                        target.clone(),
                    );
                }
                crate::session_forest::record_candidate(
                    &mut transcript_by_runtime,
                    (hit_scope.runtime, hit.thread_id.clone()),
                    target.clone(),
                );
                prepared_hits.push((
                    hit,
                    hit_scope,
                    target,
                    subordinate,
                    role_label,
                    parent_link,
                    origin.is_none().then_some(hit_scope),
                    origin.and_then(|o| o.parent.runtime),
                ));
            }

            for (
                hit,
                _hit_scope,
                target,
                subordinate,
                role_label,
                parent_link,
                native_scope,
                origin_runtime,
            ) in prepared_hits
            {
                let proj_name = project_label(&hit.scope.project);
                let context_str = if hit.snippet.trim().is_empty() {
                    format!("{role_label} · {proj_name} · {}", hit.scope.route.label())
                } else {
                    hit.snippet.clone()
                };
                let display_title = if subordinate {
                    format!("{} · {role_label} · {proj_name}", hit.title)
                } else {
                    format!("{} · {proj_name}", hit.title)
                };
                let mut item = Item::new(display_title, context_str, target, true);
                if !hit.snippet.trim().is_empty() {
                    item.highlights.clone_from(&hit.highlights);
                }
                item.section = Section::Transcripts;
                item.subordinate = subordinate;
                item.parent = parent_link.and_then(|parent| {
                    let in_transcripts = parent
                        .route
                        .as_ref()
                        .and_then(|r| {
                            transcript_by_route.get(&(
                                parent.project.clone(),
                                r.clone(),
                                parent.id.clone(),
                            ))
                        })
                        .or_else(|| {
                            if let Some(scope) = native_scope {
                                transcript_identities
                                    .get(&(parent.project.clone(), scope, parent.id.clone()))
                                    .or_else(|| {
                                        transcript_by_runtime
                                            .get(&(scope.runtime, parent.id.clone()))?
                                            .as_ref()
                                    })
                            } else if parent.route.is_none() {
                                transcript_by_project
                                    .get(&(
                                        parent.project.clone(),
                                        parent.id.clone(),
                                        origin_runtime,
                                    ))?
                                    .as_ref()
                            } else {
                                None
                            }
                        })
                        .cloned();
                    in_transcripts.or_else(|| {
                        let exact = parent.route.as_ref().and_then(|r| {
                            by_route.get(&(parent.project.clone(), r.clone(), parent.id.clone()))
                        });
                        exact
                            .or_else(|| {
                                if let Some(scope) = native_scope {
                                    identities
                                        .get(&(parent.project, scope, parent.id.clone()))
                                        .or_else(|| {
                                            by_runtime.get(&(scope.runtime, parent.id))?.as_ref()
                                        })
                                } else if parent.route.is_none() {
                                    by_project
                                        .get(&(parent.project, parent.id, origin_runtime))?
                                        .as_ref()
                                } else {
                                    None
                                }
                            })
                            .cloned()
                    })
                });
                let score = 120 + (hit.score_millis as i64) / 25;
                matches.push((score, item));
            }
        }
        let needs_you_first = query.is_empty() || selection.waiting;
        grouped(matches, context, !query.is_empty(), needs_you_first)
    }
    fn choose_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(state) = &self.palette else {
            return;
        };
        let input = state.input.read(cx).value();
        let query = input.trim();
        let target = if state.sources.as_ref().is_some_and(|s| s.query == query) {
            state
                .rows
                .get(state.cursor)
                .filter(|row| row.selectable())
                .map(|row| row.target.clone())
        } else {
            let rows = self.palette_items(query, cx);
            rows.get(first_selectable(&rows))
                .filter(|row| row.selectable())
                .map(|row| row.target.clone())
        };
        let Some(target) = target else { return };
        match target {
            Target::Fleet(destination) => {
                let online = self
                    .workspace
                    .as_ref()
                    .and_then(WeakEntity::upgrade)
                    .is_some_and(|w| w.read(cx).reachable(&destination, cx));
                if online {
                    self.close_palette(window, cx);
                    cx.emit(destination);
                }
            }
            Target::More => {
                for pane in &self.panes {
                    pane.update(cx, |p, _| {
                        if let Some(store) = &mut p.store
                            && store.palette_has_more_for(query)
                        {
                            if let Err(e) = store.palette_more() {
                                self.message = Some(e.to_string());
                            }
                            let _ = p.wake.try_send(());
                        }
                    });
                }
                cx.notify();
            }
            Target::Section(_) => {}
            Target::Settings => {
                self.close_palette(window, cx);
                // Settings stays open when it is already up; ⌘K is a way to
                // reach it, not a toggle that closes it.
                if self.preferences.is_some() {
                    if let Some(view) = &self.preferences {
                        view.update(cx, |view, cx| view.focus_window(window, cx));
                    }
                    cx.notify();
                } else {
                    self.show_settings(window, cx);
                }
            }
            Target::SettingsPage(page) => {
                self.close_palette(window, cx);
                self.show_settings_page(page, window, cx);
            }
            Target::Setting(field) => {
                self.close_palette(window, cx);
                if self.preferences.is_none() {
                    self.show_settings(window, cx);
                }
                if let Some(view) = &self.preferences {
                    view.update(cx, |view, cx| view.open_search_field(field, window, cx));
                }
            }
            Target::CheckForUpdates => {
                self.close_palette(window, cx);
                crate::updates::check_now(cx);
                self.show_settings_page(crate::preferences::Page::About, window, cx);
            }
            Target::Shortcuts => {
                self.close_palette(window, cx);
                self.shortcut(Command::Shortcuts, window, cx);
            }
            Target::Routines => {
                self.close_palette(window, cx);
                self.open_routines(None, window, cx);
            }
            Target::Usage => {
                self.close_palette(window, cx);
                self.reveal_sidebar(window, cx);
                self.usage_open = true;
                cx.notify();
            }
            Target::Inbox | Target::AllSessions => {
                let inbox = matches!(target, Target::Inbox);
                self.close_palette(window, cx);
                if let Some(workspace) = self.workspace.clone() {
                    // The page covers this view, so it opens after this update.
                    window.defer(cx, move |window, cx| {
                        let _ = workspace.update(cx, |ws, cx| {
                            if inbox {
                                ws.show_inbox(window, cx);
                            } else {
                                ws.browse_from_navigator(false, window, cx);
                            }
                        });
                    });
                }
            }
            Target::NewThreadHere => {
                self.close_palette(window, cx);
                self.request_active_draft(window, cx);
            }
            Target::ToggleSidebar => {
                self.close_palette(window, cx);
                self.shortcut(Command::Sidebar, window, cx);
            }
            Target::ToggleChanges => {
                self.close_palette(window, cx);
                self.shortcut(Command::Changes, window, cx);
            }
            Target::FindInTranscript => {
                self.close_palette(window, cx);
                self.shortcut(Command::Find, window, cx);
            }
            Target::ChooseModel => {
                self.close_palette(window, cx);
                self.open_agent_picker(window, cx);
            }
            Target::RenameThread => {
                let details = self.panes[self.active]
                    .read(cx)
                    .store
                    .as_ref()
                    .and_then(|s| {
                        let id = s.selected()?;
                        let row = s.catalog_row(id)?.clone();
                        Some((id.to_owned(), row))
                    });
                self.close_palette(window, cx);
                if let Some((id, row)) = details {
                    let project = self.panes[self.active].read(cx).project.clone();
                    let route = self.panes[self.active].read(cx).route.clone();
                    let scope = Scope {
                        runtime: route.runtime,
                        api: row.saved_claude_api().unwrap_or_else(|| route.is_api()),
                    };
                    let key = crate::sidebar_state::ThreadMetaKey::new(project, scope.runtime, id);
                    // The inline rename field lives in the sidebar row; reveal
                    // it (and the drawer on a compact window) first.
                    self.reveal_sidebar(window, cx);
                    self.begin_row_rename(key, scope, row, window, cx);
                }
            }
            Target::ArchiveThread => {
                let id = self.panes[self.active]
                    .read(cx)
                    .store
                    .as_ref()
                    .and_then(|s| s.selected())
                    .map(str::to_owned);
                self.close_palette(window, cx);
                if let Some(id) = id {
                    self.panes[self.active].update(cx, |pane, cx| pane.request_archive(id, cx));
                }
            }
            Target::ProjectAction { name } => {
                self.close_palette(window, cx);
                self.panes[self.active]
                    .update(cx, |pane, cx| pane.trigger_project_action(name, None, cx));
            }
            Target::TranscriptHit {
                project,
                route,
                thread_id,
                parent_thread_id,
                worker,
                title,
                updated_at,
                query,
            } => {
                self.close_palette(window, cx);
                let scope = Scope {
                    runtime: route.runtime,
                    api: route.is_api(),
                };
                let existing = self
                    .discovery
                    .all()
                    .find(|s| s.scope == scope && s.row.cwd == project && s.row.id == thread_id)
                    .map(|s| s.row.clone())
                    .unwrap_or(ox_desk_core::store::ThreadRow {
                        id: thread_id,
                        preview: title,
                        name: None,
                        parent_thread_id,
                        agent_nickname: None,
                        model_provider: String::new(),
                        model: None,
                        generated_title: None,
                        worker,
                        updated_at,
                        cwd: project.clone(),
                        status: None,
                        unread: false,
                        activity_order: 0,
                    });
                self.activate_row(project, scope, existing, window, cx);
                if !query.is_empty() {
                    let active_idx = self.active;
                    self.panes[active_idx].update(cx, |pane, cx| {
                        pane.find_in_transcript_with_query(&query, window, cx);
                    });
                }
            }
            Target::Thread(i, id) => {
                let row = self.panes[i]
                    .read(cx)
                    .store
                    .as_ref()
                    .and_then(|s| {
                        s.catalog_row(&id)
                            .or_else(|| s.palette_rows().iter().find(|r| r.id == id))
                    })
                    .cloned();
                self.close_palette(window, cx);
                if let Some(row) = row {
                    let p = self.panes[i].read(cx);
                    let project = p.project.clone();
                    let scope = Scope {
                        runtime: p.route.runtime,
                        api: row.saved_claude_api().unwrap_or(p.route.is_api()),
                    };
                    self.activate_row(project, scope, row, window, cx);
                }
            }
            Target::LocalTerminal => {
                let project = self.panes[self.active].read(cx).project.clone();
                self.close_palette(window, cx);
                if let Err(error) = self.link.open_shell(project, cx) {
                    self.message = Some(error);
                    cx.notify();
                }
            }
            Target::Memory => {
                self.close_palette(window, cx);
                self.show_memory_settings(window, cx);
            }
            Target::Refresh => {
                self.close_palette(window, cx);
                self.start_discovery(cx);
            }
            Target::NewThread => {
                self.close_palette(window, cx);
                self.new_thread(window, cx);
            }
            Target::NewThreadOn(route) => {
                self.close_palette(window, cx);
                self.new_thread_in(None, Some(route), window, cx);
            }
            Target::NewProject => {
                self.close_palette(window, cx);
                self.open_project_editor(None, Vec::new(), cx);
            }
            Target::RepairProjects => {
                self.close_palette(window, cx);
                self.repair_projects(cx);
            }
            Target::Saved(project, scope, id) => {
                self.close_palette(window, cx);
                let saved = self
                    .discovery
                    .all()
                    .find(|s| s.scope == scope && s.row.cwd == project && s.row.id == id)
                    .map(|s| s.row.clone());
                if let Some(row) = saved {
                    self.activate_row(project, scope, row, window, cx);
                }
            }
            Target::Project(project, route) | Target::Route(project, route) => {
                self.close_palette(window, cx);
                self.with_project_dir(project, true, window, cx, move |s, path, window, cx| {
                    s.open(path, route, window, cx)
                });
            }
            Target::TypedLaunch { pane, owner, text } => {
                if let Some(store) = self.panes.get(pane).and_then(|p| p.read(cx).store.as_ref())
                    && store.selected() == Some(&owner)
                    && !store.in_terminal(&owner)
                    && store.state() == &Connection::Ready
                    && let Some(Ok(action)) = crate::views::compose::typed_launch(
                        &owner,
                        &text,
                        store.profile().route.runtime,
                    )
                {
                    self.close_palette(window, cx);
                    self.panes[pane].update(cx, |p, cx| p.action(cx, action));
                }
            }
            Target::Handoff { pane, owner } => {
                self.close_palette(window, cx);
                self.open_launch_sheet(pane, owner, LaunchKind::Handoff, window, cx);
            }
            Target::Worker { pane, owner } => {
                self.close_palette(window, cx);
                self.open_launch_sheet(pane, owner, LaunchKind::Worker, window, cx);
            }
            Target::EndSession { pane, owner } => {
                self.close_palette(window, cx);
                self.panes[pane].update(cx, |p, cx| p.request_end(owner, cx));
            }
            Target::Command { pane, owner, text } => {
                if text == "/rename" {
                    state
                        .input
                        .update(cx, |s, cx| s.set_value("/rename ", window, cx));
                    return;
                }
                self.close_palette(window, cx);
                if self.active == pane {
                    self.switch(pane, window, cx);
                    self.panes[pane].update(cx, |p, cx| {
                        p.action(cx, DeskAction::PaletteCommand(owner, text))
                    });
                }
            }
        }
    }
    pub(super) fn palette_overlay(&mut self, cx: &mut Context<Self>) -> Option<Div> {
        let state = self.palette.as_ref()?;
        let query = state.input.read(cx).value().trim().to_owned();
        let pane = self.panes[self.active].read(cx);
        let store = pane.store.as_ref();
        let sources = Sources {
            query: query.clone(),
            commands: store
                .map(|s| {
                    s.command_caps(s.selected())
                        .choices()
                        .into_iter()
                        .map(|(name, _)| name)
                        .collect()
                })
                .unwrap_or_default(),
            owner: store.and_then(|s| s.selected().map(str::to_owned)),
            catalogs: self
                .panes
                .iter()
                .map(|p| {
                    p.read(cx).store.as_ref().map(|s| {
                        (
                            s.catalog_revision(),
                            s.palette_rows().len(),
                            s.palette_has_more_for(&query),
                        )
                    })
                })
                .collect(),
            routes: self.models.read(cx).clone(),
            provider: self.api_provider.clone(),
            discovery_revision: self.discovery.revision,
            fleet_revision: if query.is_empty() || query.starts_with('/') {
                0
            } else {
                self.workspace
                    .as_ref()
                    .and_then(WeakEntity::upgrade)
                    .map_or(0, |w| w.read(cx).navigation_revision())
            },
            discovering: self.discovery.pending > 0,
            transcript_gen: state.transcript_gen,
            repo_actions_count: self.panes[self.active].read(cx).repo_actions.len(),
        };
        if state.sources.as_ref() != Some(&sources) {
            let rows = self.palette_items(&query, cx);
            let state = self.palette.as_mut().unwrap();
            let keep = state.sources.as_ref().is_some_and(|old| old.query == query);
            state.cursor = if keep {
                state
                    .rows
                    .get(state.cursor)
                    .and_then(|old| rows.iter().position(|new| new.target == old.target))
                    .filter(|index| rows.get(*index).is_some_and(Item::selectable))
                    .unwrap_or_else(|| first_selectable(&rows))
            } else {
                first_selectable(&rows)
            };
            state.rows = rows;
            state.sources = Some(sources);
        }
        let p = Palette::get(cx);
        let state = self.palette.as_ref().unwrap();
        let count = state.rows.len();
        let lower = query.to_lowercase();
        let loading = count == 0
            && !query.starts_with('/')
            && self
                .workspace
                .as_ref()
                .and_then(WeakEntity::upgrade)
                .is_some_and(|w| {
                    w.read(cx)
                        .loading_results(&crate::app::fleet::Query::parse(&lower), cx)
                });
        let errors = self
            .panes
            .iter()
            .filter_map(|p| p.read(cx).store.as_ref()?.palette_search_error())
            .chain(state.transcript_error.as_deref())
            .collect::<Vec<_>>()
            .join(" · ");
        let shown_errors = (!errors.is_empty()
            && state.dismissed_error.as_deref() != Some(errors.as_str()))
        .then_some(errors);
        Some(
            div()
                .absolute()
                .inset_0()
                .occlude()
                .bg(gpui::black().opacity(0.58))
                .flex()
                .justify_center()
                .items_start()
                .pt(px(32.))
                .px_2()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|s, _, window, cx| s.close_palette(window, cx)),
                )
                .child(
                    col()
                        .w_full()
                        .max_w(px(600.))
                        .p_3()
                        .gap_2()
                        .bg(rgb(p.panel))
                        .border_1()
                        .border_color(rgb(p.line_strong))
                        .rounded(px(crate::kit::OVERLAY_RADIUS))
                        .shadow_lg()
                        // The card itself must not dismiss the palette when clicked.
                        .occlude()
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .child(
                            row()
                                .items_center()
                                .justify_between()
                                .flex_wrap()
                                .child(crate::kit::micro_label(p, "COMMAND CABINET"))
                                .child(small(p, "↑ ↓   Select     Enter   Open     Esc   Close")),
                        )
                        .child(Input::new(&state.input))
                        .when_some(shown_errors, |d, errors| {
                            let dismissed = errors.clone();
                            d.child(crate::kit::banner_tone_dismiss(
                                p,
                                "palette-search-error",
                                "palette-search-error-dismiss",
                                p.error,
                                errors,
                                cx.listener(move |s, _, _, cx| {
                                    if let Some(state) = s.palette.as_mut() {
                                        state.dismissed_error = Some(dismissed.clone());
                                        cx.notify();
                                    }
                                }),
                            ))
                        })
                        .when(count == 0, |d| {
                            d.child(small(
                                p,
                                if loading {
                                    "Loading sessions…"
                                } else {
                                    "No matches"
                                },
                            ))
                        })
                        .when(count > 0, |d| {
                            d.child(
                                uniform_list(
                                    "palette-results",
                                    count,
                                    cx.processor(move |s, range: Range<usize>, _, cx| {
                                        let Some(state) = &s.palette else {
                                            return vec![];
                                        };
                                        range
                                            .filter_map(|i| {
                                                let item = state.rows.get(i)?;
                                                if let Target::Section(section) = &item.target {
                                                    return Some(
                                                        div()
                                                            .id(("palette-section", i))
                                                            .w_full()
                                                            .h(px(44.))
                                                            .px_2()
                                                            .pt(px(14.))
                                                            .flex()
                                                            .items_center()
                                                            .gap_2()
                                                            .child(
                                                                div()
                                                                    .w(px(12.))
                                                                    .h(px(2.))
                                                                    .rounded_full()
                                                                    .bg(rgb(p.accent)),
                                                            )
                                                            .child(crate::kit::micro_label(
                                                                p,
                                                                section.title(),
                                                            ))
                                                            .child(
                                                                div()
                                                                    .flex_1()
                                                                    .h(px(1.))
                                                                    .bg(rgb(p.line_strong)),
                                                            )
                                                            .into_any_element(),
                                                    );
                                                }
                                                let mut line = row()
                                                    .id(("palette-result", i))
                                                    .w_full()
                                                    .h(px(44.))
                                                    .px_2()
                                                    .pl(px(8. + 12. * item.depth.min(8) as f32))
                                                    .gap_2()
                                                    .items_center()
                                                    .rounded_sm()
                                                    .when(item.online, |d| d.cursor_pointer())
                                                    .when(!item.online, |d| d.opacity(0.55))
                                                    // The keyboard row carries the accent edge; the
                                                    // pointer moves it, so one row is marked at a time.
                                                    .border_l_2()
                                                    .border_color(if state.cursor == i {
                                                        rgb(p.accent).into()
                                                    } else {
                                                        gpui::transparent_black()
                                                    })
                                                    .when(state.cursor == i, |d| d.bg(rgb(p.hover)))
                                                    .on_mouse_move(cx.listener(
                                                        move |s, _, _, cx| {
                                                            if let Some(state) = &mut s.palette
                                                                && state.cursor != i
                                                                && state
                                                                    .rows
                                                                    .get(i)
                                                                    .is_some_and(Item::selectable)
                                                            {
                                                                state.cursor = i;
                                                                cx.notify();
                                                            }
                                                        },
                                                    ));
                                                if let Some(icon) = item.icon {
                                                    line = line.child(crate::activity::cartridge(
                                                        p, icon, true,
                                                    ));
                                                }
                                                let shortcut = item.shortcut;
                                                let context_el = if item.highlights.is_empty() {
                                                    small(p, item.context.clone())
                                                        .truncate()
                                                        .into_any_element()
                                                } else {
                                                    let hl: Vec<_> = item
                                                        .highlights
                                                        .iter()
                                                        .filter(|sp| {
                                                            sp.start < sp.end
                                                                && sp.end <= item.context.len()
                                                                && item
                                                                    .context
                                                                    .is_char_boundary(sp.start)
                                                                && item
                                                                    .context
                                                                    .is_char_boundary(sp.end)
                                                        })
                                                        .map(|sp| {
                                                            (
                                                                sp.start..sp.end,
                                                                HighlightStyle {
                                                                    color: Some(
                                                                        rgb(p.accent).into(),
                                                                    ),
                                                                    font_weight: Some(
                                                                        FontWeight::SEMIBOLD,
                                                                    ),
                                                                    ..Default::default()
                                                                },
                                                            )
                                                        })
                                                        .collect();
                                                    div()
                                                        .text_size(p.text(Step::Meta))
                                                        .text_color(rgb(p.muted))
                                                        .truncate()
                                                        .child(
                                                            StyledText::new(item.context.clone())
                                                                .with_highlights(hl),
                                                        )
                                                        .into_any_element()
                                                };
                                                Some(
                                                    line.child(
                                                        col()
                                                            .flex_1()
                                                            .min_w_0()
                                                            .child(
                                                                div()
                                                                    .text_size(p.text(Step::Ui))
                                                                    .truncate()
                                                                    .child(item.title.clone()),
                                                            )
                                                            .child(context_el),
                                                    )
                                                    .when_some(shortcut, |row, key| {
                                                        row.child(crate::kit::keycap(
                                                            p,
                                                            crate::keymap::label(key),
                                                        ))
                                                    })
                                                    .on_click(cx.listener(move |s, _, w, cx| {
                                                        if let Some(state) = &mut s.palette {
                                                            state.cursor = i;
                                                        }
                                                        s.choose_palette(w, cx);
                                                    }))
                                                    .into_any_element(),
                                                )
                                            })
                                            .collect()
                                    }),
                                )
                                .track_scroll(&state.scroll)
                                .h(px((count.min(7) * 44) as f32)),
                            )
                        }),
                ),
        )
    }
}

fn project_label(project: &std::path::Path) -> String {
    project.file_name().map_or_else(
        || project.display().to_string(),
        |name| name.to_string_lossy().into_owned(),
    )
}

fn palette_command_choices(store: &ox_desk_core::store::Store) -> Vec<(String, String)> {
    store
        .command_caps(store.selected())
        .choices()
        .into_iter()
        .filter(|(cmd, _)| store.parse_command(store.selected(), cmd).is_some())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::{EMPTY_SECTION_CAP, Item, Section, Target, grouped};

    fn thread_item(title: &str) -> Item {
        Item::new(
            title.into(),
            "Thread".into(),
            Target::Thread(0, title.into()),
            true,
        )
    }

    fn needs_you(title: &str) -> Item {
        let mut item = thread_item(title);
        item.section = Section::NeedsYou;
        item
    }

    #[test]
    fn an_empty_query_caps_each_section_so_every_cabinet_is_visible() {
        let mut matches: Vec<_> = (0..10)
            .map(|i| (0, thread_item(&format!("thread {i}"))))
            .collect();
        matches.push((0, needs_you("approval")));
        matches.push((
            0,
            Item::new("Settings".into(), "Settings".into(), Target::Settings, true),
        ));
        matches.push((
            0,
            Item::new(
                "New project".into(),
                "Project".into(),
                Target::NewProject,
                true,
            ),
        ));
        matches.push((
            0,
            Item::new(
                "command".into(),
                "Command".into(),
                Target::Command {
                    pane: 0,
                    owner: None,
                    text: "/help".into(),
                },
                true,
            ),
        ));
        let rows = grouped(matches, Vec::new(), false, true);
        let titles: Vec<_> = rows
            .iter()
            .filter(|item| item.selectable())
            .map(|item| item.title.as_str())
            .collect();
        assert_eq!(
            titles
                .iter()
                .filter(|title| title.starts_with("thread"))
                .count(),
            EMPTY_SECTION_CAP,
            "one long section cannot push the rest out of reach"
        );
        for title in ["approval", "Settings", "command"] {
            assert!(titles.contains(&title), "{title} stays discoverable");
        }
        let sections: Vec<_> = rows
            .iter()
            .filter_map(|item| match item.target {
                Target::Section(section) => Some(section),
                _ => None,
            })
            .collect();
        for section in [
            Section::NeedsYou,
            Section::Threads,
            Section::Projects,
            Section::Settings,
            Section::Commands,
        ] {
            assert!(sections.contains(&section), "{section:?} has a header");
        }
    }

    #[test]
    fn the_palette_offers_every_settings_page_and_finds_single_settings() {
        use super::settings_items;
        use crate::preferences::{Page, RAIL_GROUPS, SearchField};
        let pages: Vec<_> = settings_items(false)
            .into_iter()
            .filter_map(|item| match item.target {
                Target::SettingsPage(page) => Some(page),
                _ => None,
            })
            .collect();
        for (_, entries) in RAIL_GROUPS {
            for entry in *entries {
                assert_eq!(
                    pages.contains(&entry.page),
                    entry.page != Page::Legacy,
                    "{}",
                    entry.title
                );
            }
        }
        // A setting is found by its name and by words the page does not show.
        let found = |query: &str| -> Vec<Target> {
            settings_items(true)
                .into_iter()
                .filter(|item| {
                    super::search::rank(query, &item.title, &item.context)
                        .max(super::search::keyword_rank(
                            query,
                            &item.title,
                            item.keywords,
                        ))
                        .is_some_and(|score| score > 0)
                })
                .map(|item| item.target)
                .collect()
        };
        assert!(found("theme").contains(&Target::Setting(SearchField::Theme)));
        assert!(found("yolo").contains(&Target::Setting(SearchField::StartingMode)));
        assert!(found("updates").contains(&Target::SettingsPage(Page::About)));
    }

    #[test]
    fn a_strong_settings_match_leads_a_weak_thread_hit() {
        let settings = Item::new(
            "Settings · Memory".into(),
            "Settings".into(),
            Target::SettingsPage(crate::preferences::Page::Memory),
            true,
        );
        let rows = grouped(
            vec![(10, thread_item("seamstress")), (700, settings)],
            Vec::new(),
            true,
            false,
        );
        assert!(matches!(
            rows.iter().find(|item| item.selectable()).unwrap().target,
            Target::SettingsPage(_)
        ));
    }

    #[test]
    fn search_retains_worker_ancestors_and_files_missing_leads_separately() {
        let lead = thread_item("idle lead");
        let mut worker = needs_you("matching worker");
        worker.parent = Some(lead.target.clone());
        worker.subordinate = true;
        let mut orphan = thread_item("matching orphan");
        orphan.parent = Some(Target::Thread(0, "missing".into()));
        orphan.subordinate = true;
        let rows = grouped(vec![(1, worker), (10, orphan)], vec![lead], true, true);
        assert_eq!(
            rows[super::first_selectable(&rows)].title,
            "matching worker"
        );
        let entries: Vec<_> = rows
            .into_iter()
            .filter(Item::selectable)
            .map(|item| (item.title, item.depth, item.section))
            .collect();
        assert_eq!(
            entries,
            [
                ("idle lead".into(), 0, Section::NeedsYou),
                ("matching worker".into(), 1, Section::NeedsYou),
                ("matching orphan".into(), 1, Section::Detached),
            ]
        );
    }

    #[test]
    fn is_waiting_keeps_needs_you_on_top() {
        let rows = grouped(
            vec![
                (900, thread_item("running now")),
                (100, needs_you("approve me")),
            ],
            Vec::new(),
            true,
            true,
        );
        assert!(matches!(
            rows.iter().find(|item| item.selectable()).unwrap().target,
            Target::Thread(..)
        ));
        assert_eq!(
            rows.iter().find(|item| item.selectable()).unwrap().section,
            Section::NeedsYou
        );
    }

    #[test]
    fn palette_command_choices_match_antigravity_and_opencode_capabilities() {
        use ox_desk_core::{
            runtime::Runtime,
            store::{Profile, Store},
        };
        let dir = tempfile::tempdir().unwrap();
        let agy = Store::open_antigravity(
            Profile {
                project: dir.path().to_path_buf(),
                route: Runtime::Antigravity.route(None),
                provider: "antigravity".into(),
            },
            std::ffi::OsString::new(),
            std::path::PathBuf::new(),
            dir.path().join("agy.json"),
            None,
            |_| {},
        )
        .unwrap();
        let agy_cmds: Vec<String> = super::palette_command_choices(&agy)
            .into_iter()
            .map(|(c, _)| c)
            .collect();
        for expected in ["/new", "/clear", "/resume", "/status", "/terminal"] {
            assert!(
                agy_cmds.iter().any(|c| c == expected),
                "Antigravity palette missing {expected}: {agy_cmds:?}"
            );
        }
        assert!(!agy.can_edit_thread_metadata());

        let (tx, _rx) = std::sync::mpsc::sync_channel(4);
        let oc = Store::open_opencode(
            Profile {
                project: dir.path().to_path_buf(),
                route: Runtime::OpenCode.route(Some("openrouter/fast".into())),
                provider: ox_desk_core::store::opencode::PROVIDER.into(),
            },
            tx,
        );
        let oc_cmds: Vec<String> = super::palette_command_choices(&oc)
            .into_iter()
            .map(|(c, _)| c)
            .collect();
        assert_eq!(oc_cmds, ["/new", "/clear", "/resume", "/status"]);
        assert!(!oc_cmds.iter().any(|c| c == "/terminal"));
        assert!(!oc.can_edit_thread_metadata());
    }

    #[test]
    fn transcript_worker_hits_nest_under_lead_and_orphan_workers_detach() {
        use ox_desk_core::{cartridge::Cartridge, runtime::Route};
        use std::path::PathBuf;

        let proj = PathBuf::from("/tmp/proj");
        let route = Route::CODEX_SUBSCRIPTION;

        let lead_target = Target::TranscriptHit {
            project: proj.clone(),
            route: route.clone(),
            thread_id: "lead-1".into(),
            parent_thread_id: None,
            worker: false,
            title: "Lead Architecture".into(),
            updated_at: 100,
            query: "trigram".into(),
        };
        let mut lead_item = Item::new(
            "Lead Architecture · proj".into(),
            "…trigram index…".into(),
            lead_target.clone(),
            true,
        );
        lead_item.section = Section::Transcripts;

        let worker_target = Target::TranscriptHit {
            project: proj.clone(),
            route: route.clone(),
            thread_id: "worker-1".into(),
            parent_thread_id: Some("lead-1".into()),
            worker: true,
            title: "Worker Task".into(),
            updated_at: 110,
            query: "trigram".into(),
        };
        let mut worker_item = Item::new(
            "Worker Task · Worker · proj".into(),
            "…trigram postings…".into(),
            worker_target.clone(),
            true,
        );
        worker_item.section = Section::Transcripts;
        worker_item.subordinate = true;
        worker_item.parent = Some(lead_target);
        assert!(matches!(worker_target.cartridge(), Some(Cartridge::Worker)));

        // Second worker whose lead is only in `context` (lead didn't match query)
        let context_lead = thread_item("context-lead");
        let mut worker_under_context = Item::new(
            "Saved Worker · Worker · proj".into(),
            "…only worker matched…".into(),
            Target::TranscriptHit {
                project: proj.clone(),
                route: route.clone(),
                thread_id: "worker-2".into(),
                parent_thread_id: Some("context-lead".into()),
                worker: true,
                title: "Saved Worker".into(),
                updated_at: 120,
                query: "trigram".into(),
            },
            true,
        );
        worker_under_context.section = Section::Transcripts;
        worker_under_context.subordinate = true;
        worker_under_context.parent = Some(context_lead.target.clone());

        // Third worker whose lead is missing/unknown -> detaches into WORKERS WITHOUT A VISIBLE LEAD
        let mut orphan_worker = Item::new(
            "Orphan Worker · Worker · proj".into(),
            "…orphan transcript hit…".into(),
            Target::TranscriptHit {
                project: proj,
                route,
                thread_id: "worker-orphan".into(),
                parent_thread_id: Some("deleted-lead".into()),
                worker: true,
                title: "Orphan Worker".into(),
                updated_at: 130,
                query: "trigram".into(),
            },
            true,
        );
        orphan_worker.section = Section::Transcripts;
        orphan_worker.subordinate = true;
        orphan_worker.parent = None;

        let rows = grouped(
            vec![
                (500, worker_item),
                (450, lead_item),
                (400, worker_under_context),
                (300, orphan_worker),
            ],
            vec![context_lead],
            true,
            false,
        );
        let entries: Vec<_> = rows
            .into_iter()
            .filter(Item::selectable)
            .map(|item| (item.title, item.depth, item.section))
            .collect();
        assert_eq!(
            entries,
            [
                ("Lead Architecture · proj".into(), 0, Section::Transcripts),
                (
                    "Worker Task · Worker · proj".into(),
                    1,
                    Section::Transcripts
                ),
                ("context-lead".into(), 0, Section::Transcripts),
                (
                    "Saved Worker · Worker · proj".into(),
                    1,
                    Section::Transcripts
                ),
                ("Orphan Worker · Worker · proj".into(), 1, Section::Detached),
            ]
        );
    }
}
