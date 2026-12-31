//! Native OX settings and first-run account connection.
use crate::appearance::Step;
mod about;
mod advanced;
pub mod behavior;
mod forms;
mod hosts;
pub(crate) use hosts::update_command;
mod key_field;
pub(crate) mod layout;
mod memory;
mod new_threads;
mod notices;
mod weather;
pub(crate) use hosts::{HostDirectory, Hosts, ShowHostOrder, host_renamed};
mod rail;
mod remote;
mod sessions;
use crate::{
    appearance::Palette,
    platform,
    settings::{
        Credential, Settings,
        model::{self, Cell, Edit, Key, Values},
        protocol::{Request, endpoint},
    },
};
use forms::{CONNECTION, Fields, LEGACY, MODEL, Provider, Registry, SEARCH};
use gpui::{prelude::*, *};
use gpui_component::WindowExt as _;
use gpui_component::input::InputState;
use gpui_component::scroll::ScrollableElement as _;
use rail::{
    Activity, rail_heading, settings_loading_text, settings_pill, settings_status_pill,
    visible_rail,
};
pub(crate) use rail::{RAIL_GROUPS, SearchField, page_title};
use std::collections::HashMap;
use std::path::PathBuf;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Page {
    Hosts,
    Remote,
    Accounts,
    Advanced,
    About,
    Behavior,
    Notifications,
    Providers,
    Search,
    Favorites,
    Credentials,
    Legacy,
    Sessions,
    Memory,
    NewThreads,
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum Section {
    Connection,
    Options,
    Models,
}

/// How much of the open Settings a fresh read replaces.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Refresh {
    /// Everything, drafts included: the first read.
    All,
    /// The page that was saved or whose draft was discarded. For Advanced,
    /// whose text can change several forms, also every form without edits.
    Page(Page),
    /// Every form without edits.
    KeepDrafts,
}

enum DiscoveredCatalog {
    Loading,
    Loaded {
        revision: String,
        models: Vec<String>,
    },
    Error {
        revision: String,
        message: String,
    },
}

struct KeyField {
    credential: Credential,
    input: Entity<key_field::KeyField>,
}
struct Legacy {
    model: Entity<InputState>,
    fields: Fields,
    id: String,
    initial_model: String,
}

impl Legacy {
    fn unsaved(&self, cx: &App) -> bool {
        self.model.read(cx).value().trim() != self.initial_model
            || !self
                .fields
                .patch(&[LEGACY], false, cx)
                .is_ok_and(|p| p.is_empty())
    }
}

pub(crate) struct ContinueSetup(pub Option<String>);
impl EventEmitter<ContinueSetup> for Preferences {}

/// The header's Back control and Escape ask the host to close Settings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ClosePreferences;
impl EventEmitter<ClosePreferences> for Preferences {}

pub(crate) struct SendSettingsError {
    pub report: ox_desk_core::error_report::ErrorReport,
    pub local: bool,
}
impl EventEmitter<SendSettingsError> for Preferences {}

pub struct Preferences {
    pub(crate) top_chrome: bool,
    link: platform::HostLink,
    hosts: Entity<hosts::Hosts>,
    hosts_opened: bool,
    focus: FocusHandle,
    /// Escape closes Settings from any focused control, except a text field,
    /// and only while this Settings view's host is the one the workspace
    /// shows. A keystroke interceptor survives focus moving to a button or
    /// switch; the subscription ends with this view.
    /// Dropped while Settings is closed with a draft and made again when it
    /// reopens, so a parked view never takes Escape from the workbench.
    key_interceptor: Option<Subscription>,
    /// The host view that shows this Settings.
    host: EntityId,
    about: Entity<about::About>,
    /// How the host Settings is open on updates OX, once it answers.
    update_status: Option<Result<ox_host_web::host_updates::Status, String>>,
    updates_busy: bool,
    remote: Option<Entity<remote::Remote>>,
    advanced: Option<advanced::Advanced>,
    memory: Option<Entity<memory::Library>>,
    project: PathBuf,
    prefer_providers: bool,
    settings: Settings,
    rail_filter: Entity<InputState>,
    search_target: Option<(rail::SearchField, ScrollAnchor)>,
    weather_coordinates: Entity<InputState>,
    remote_behavior: Option<Result<behavior::Behavior, String>>,
    missing_sandbox_tools: Option<Vec<&'static str>>,
    sandbox_probe_task: Option<Task<()>>,
    page: Page,
    /// A page asked for while other work held the settings, opened once that
    /// work ends, so a palette jump never shows the wrong page or a blank one.
    pending_page: Option<Page>,
    section: Section,
    selected: Option<usize>,
    model: Option<usize>,
    registry: Option<Registry>,
    legacy: Option<Legacy>,
    favorites: Vec<String>,
    favorites_nav_focus: FocusHandle,
    alias: Entity<InputState>,
    keys: Vec<KeyField>,
    /// The first settings read has not returned, so the page may show its
    /// loading line. Later reloads and saves never wipe the page.
    initial_loading: bool,
    /// A background save, reload or test is in flight. One runs at a time.
    saving: bool,
    /// What that work is, for the header's pill.
    activity: Activity,
    /// The last background save succeeded and the SYNCING pill became SAVED.
    saved: bool,
    /// Saves in flight that do not take the one background slot: notification,
    /// overview and worktree choices written to this desktop's own state.
    side_saves: usize,
    /// A starred-models autosave arrived while another save was running.
    resave: bool,
    notices: notices::Notices,
    loading_models: bool,
    scroll: ScrollHandle,
    search_revision: String,
    conflict: Option<(Page, String)>,
    credential_providers: Vec<String>,
    tested_provider: Option<(String, Option<String>)>,
    discovered_models: HashMap<String, DiscoveredCatalog>,
    detected_endpoints: HashMap<String, model::ProbeResult>,
    model_filter: Entity<InputState>,
    new_threads: new_threads::NewThreads,
    /// Ask before removing a worktree that holds files Git would delete with it.
    confirm_worktree_removal: bool,
    confirm_worktree_persisted: bool,
    confirm_worktree_seq: u64,
    notifications_persisted: Option<crate::app::notifications::Settings>,
    notifications_save_seq: u64,
    /// The workspace whose hosts the All hosts overview lists.
    workspace: Option<WeakEntity<crate::app::Workspace>>,
    overview_save_seq: u64,
    ide_save_seq: u64,
}

impl Preferences {
    pub fn new(
        link: platform::HostLink,
        project: PathBuf,
        host: EntityId,
        workspace: Option<WeakEntity<crate::app::Workspace>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let alias = forms::input("", "provider/model", window, cx);
        cx.subscribe(&alias, |_, _, _: &gpui_component::input::InputEvent, cx| {
            cx.notify()
        })
        .detach();
        let model_filter = forms::input("", "Filter available models…", window, cx);
        cx.subscribe(
            &model_filter,
            |_, _, _: &gpui_component::input::InputEvent, cx| cx.notify(),
        )
        .detach();
        let rail_filter = forms::input("", "Search settings…", window, cx);
        cx.subscribe_in(
            &rail_filter,
            window,
            |s, _, event: &gpui_component::input::InputEvent, window, cx| {
                if matches!(event, gpui_component::input::InputEvent::PressEnter { .. }) {
                    s.open_first_match(window, cx);
                }
                cx.notify();
            },
        )
        .detach();
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        let owner = workspace.clone();
        let key_interceptor = Self::intercept_escape(host, workspace, window, cx);
        cx.observe_window_activation(window, |_, _, cx| cx.notify())
            .detach();
        let settings_of = link.remote().map(|host| host.id.clone());
        let host_list = cx.new(|cx| {
            let mut hosts = hosts::Hosts::new(window, cx);
            hosts.settings_of = Some(settings_of);
            hosts
        });
        cx.subscribe_in(
            &host_list,
            window,
            |settings, _, open: &hosts::OpenSetting, window, cx| {
                settings.open_search_field(open.0, window, cx)
            },
        )
        .detach();
        cx.subscribe_in(
            &host_list,
            window,
            |settings, _, _: &hosts::ShowHostOrder, window, cx| {
                settings.open_host_order(window, cx)
            },
        )
        .detach();
        let mut ui = Self {
            top_chrome: false,
            link,
            hosts: host_list,
            hosts_opened: false,
            focus,
            key_interceptor: Some(key_interceptor),
            host,
            advanced: None,
            memory: None,
            about: cx.new(about::About::new),
            update_status: None,
            updates_busy: false,
            remote: None,
            project,
            prefer_providers: false,
            settings: Settings::default(),
            rail_filter,
            search_target: None,
            weather_coordinates: forms::input("", "Latitude, longitude", window, cx),
            remote_behavior: None,
            missing_sandbox_tools: None,
            sandbox_probe_task: None,
            page: Page::Providers,
            pending_page: None,
            section: Section::Connection,
            selected: None,
            model: None,
            registry: None,
            legacy: None,
            favorites: vec![],
            favorites_nav_focus: cx.focus_handle(),
            alias,
            keys: vec![],
            initial_loading: true,
            saving: false,
            activity: Activity::Reading,
            saved: false,
            side_saves: 0,
            resave: false,
            notices: Default::default(),
            loading_models: false,
            scroll: ScrollHandle::new(),
            search_revision: String::new(),
            conflict: None,
            credential_providers: Vec::new(),
            tested_provider: None,
            discovered_models: HashMap::new(),
            detected_endpoints: HashMap::new(),
            model_filter,
            new_threads: Default::default(),
            confirm_worktree_removal: true,
            confirm_worktree_persisted: true,
            confirm_worktree_seq: 0,
            notifications_persisted: None,
            notifications_save_seq: 0,
            workspace: owner,
            overview_save_seq: 0,
            ide_save_seq: 0,
        };
        let load_confirm =
            cx.background_spawn(async { crate::workspace_state::confirm_worktree_removal() });
        cx.spawn(async move |this, cx| {
            let confirm = load_confirm.await;
            let _ = this.update(cx, |s, cx| {
                s.confirm_worktree_persisted = confirm;
                if s.confirm_worktree_seq == 0 && s.confirm_worktree_removal != confirm {
                    s.confirm_worktree_removal = confirm;
                    cx.notify();
                }
            });
        })
        .detach();
        // All operations sharing `saving` notify the view on completion.
        // Drain a queued star edit once, even after a provider test or reload,
        // then open the page that waited for the settings to be read.
        cx.observe_in(&cx.entity(), window, |s, _, window, cx| {
            if s.saving {
                return;
            }
            if std::mem::take(&mut s.resave) {
                s.save_favorites(window, cx);
            } else if !s.initial_loading
                && let Some(page) = s.pending_page.take()
            {
                s.open_page(page, window, cx);
            }
        })
        .detach();
        ui.load(Refresh::All, window, cx);
        ui.load_new_threads(cx);
        ui.refresh_sandbox_tools(cx);
        ui
    }
    /// Escape closes Settings from any control that is not a text field. In
    /// the rail's search it clears the words first, then returns to the page.
    fn intercept_escape(
        host: EntityId,
        workspace: Option<WeakEntity<crate::app::Workspace>>,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Subscription {
        let window_id = window.window_handle().window_id();
        let weak = cx.weak_entity();
        cx.intercept_keystrokes(move |event, window, cx| {
            if window.window_handle().window_id() != window_id
                || window.default_prevented()
                || event.keystroke.key != "escape"
                || event.keystroke.modifiers != Modifiers::default()
            {
                return;
            }
            if let Some(workspace) = workspace.as_ref().and_then(WeakEntity::upgrade)
                && workspace.read(cx).visible_host().map(Entity::entity_id) != Some(host)
            {
                return;
            }
            let handled = weak
                .update(cx, |view, cx| view.escape(window, cx))
                .unwrap_or(false);
            if handled {
                window.prevent_default();
                cx.stop_propagation();
            }
        })
    }

    fn escape(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self
            .rail_filter
            .read(cx)
            .focus_handle(cx)
            .is_focused(window)
        {
            if self.rail_filter.update(cx, |field, cx| {
                field.marked_text_range(window, cx).is_some()
            }) {
                return false;
            }
            if self.rail_filter.read(cx).value().is_empty() {
                self.focus.focus(window, cx);
            } else {
                self.rail_filter
                    .update(cx, |field, cx| field.set_value("", window, cx));
            }
            cx.notify();
            return true;
        }
        if window.has_focused_input(cx) || self.text_input_focused(window, cx) {
            return false;
        }
        cx.emit(ClosePreferences);
        true
    }

    /// Move the keyboard to the rail's search.
    pub(crate) fn focus_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let field = self.rail_filter.read(cx).focus_handle(cx);
        field.focus(window, cx);
        cx.notify();
    }

    pub(crate) fn open_session_on_phone(
        &mut self,
        scope: &ox_desk_core::host_protocol::Scope,
        thread: &str,
        title: String,
        cx: &mut Context<Self>,
    ) {
        self.open_remote(cx);
        if let Some(remote) = &self.remote {
            remote.update(cx, |view, cx| view.set_session(scope, thread, title, cx));
        }
    }

    /// Show the Remote access page (the sidebar's phone control).
    pub fn open_remote(&mut self, cx: &mut Context<Self>) {
        // Stay here when the first load lands, instead of jumping to Accounts.
        self.prefer_providers = true;
        if self.page != Page::Remote {
            self.goto(Page::Remote, cx);
        }
    }
    pub(crate) fn open_memory(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.prefer_providers = true;
        if self.memory.is_none() {
            let link = self.link.clone();
            self.memory =
                Some(cx.new(|cx| memory::Library::new(self.project.clone(), link, window, cx)));
        }
        self.goto(Page::Memory, cx);
    }

    /// Open one Settings page from elsewhere (the command palette). The page
    /// wins over the first settings load: without `prefer_providers` a slow
    /// answer would bounce an Accounts-less host back to Accounts.
    pub(crate) fn open_page(&mut self, page: Page, window: &mut Window, cx: &mut Context<Self>) {
        self.prefer_providers = true;
        match page {
            Page::Memory => self.open_memory(window, cx),
            Page::Advanced => {
                self.open_advanced(window, cx);
                if self.page != Page::Advanced {
                    // The first settings load is in flight and would leave this
                    // page without its documents. Hold the page until it lands.
                    self.goto(Page::Advanced, cx);
                    self.pending_page = Some(Page::Advanced);
                }
            }
            _ => self.goto(page, cx),
        }
    }

    /// Show Appearance & input → All hosts overview, where the order of the
    /// hosts is chosen.
    pub(crate) fn open_host_order(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_search_field(rail::SearchField::AllHosts, window, cx);
    }

    /// Scroll to the field opened from elsewhere again, once the first load
    /// has drawn the page: before it, Settings shows only "Loading settings…"
    /// and the first scroll found nothing to scroll to. The scroll lands at
    /// the start of the next frame and is drawn by the one after, so both are
    /// requested: an idle window draws no frame of its own.
    fn scroll_to_search_target(&mut self, window: &mut Window, cx: &mut App) {
        if let Some((_, anchor)) = &self.search_target {
            anchor.scroll_to(window, cx);
            window.on_next_frame(|window, _| window.refresh());
            window.refresh();
        }
    }

    /// Keep Settings open and put focus back on it, for a second ⌘K request.
    pub(crate) fn focus_window(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.focus.focus(window, cx);
        cx.notify();
    }

    fn goto(&mut self, page: Page, cx: &mut Context<Self>) {
        if page != self.page {
            self.notices.leave(self.page);
        }
        self.pending_page = None;
        self.search_target = None;
        self.remote = (page == Page::Remote).then(|| {
            let owner = cx.weak_entity();
            let link = self.link.clone();
            let local = link.remote().is_none();
            let view = cx.new(|cx| remote::Remote::new(self.project.clone(), link, owner, cx));
            cx.subscribe(
                &view,
                move |settings, owner, report: &ox_desk_core::error_report::ErrorReport, cx| {
                    if settings.remote.as_ref() == Some(&owner) {
                        cx.emit(SendSettingsError {
                            report: report.clone(),
                            local,
                        });
                    }
                },
            )
            .detach();
            view
        });
        self.page = page;
        self.saved = false;
        if page == Page::Hosts {
            let first_open = !std::mem::replace(&mut self.hosts_opened, true);
            let host = self.link.remote().cloned().filter(|_| first_open);
            self.hosts.update(cx, |hosts, cx| {
                if let Some(host) = host {
                    hosts.select(Some(host), cx);
                } else {
                    hosts.refresh_local_service(cx);
                    hosts.load_values(cx);
                }
                hosts.search = None;
            });
        }
        if matches!(
            page,
            Page::NewThreads | Page::Sessions | Page::About | Page::Accounts
        ) && self.link.remote().is_some()
        {
            self.refresh_remote_behavior(cx);
        }
        if page == Page::Sessions {
            self.refresh_sandbox_tools(cx);
        }
        if page == Page::NewThreads {
            self.load_starting_mode(cx);
        }
        if page == Page::About {
            self.host_updates(ox_host_web::host_updates::Command::Status, cx);
        }
        if page == Page::Favorites {
            self.fetch_models(false, cx);
        }
        self.scroll.set_offset(point(px(0.), px(0.)));
        cx.notify();
    }

    fn rail_page_available(&self, page: Page) -> bool {
        page != Page::Legacy || self.legacy.is_some()
    }

    /// Settings closes on Escape from any focused control, but not while the
    /// keyboard belongs to a text field. `WindowExt` tracks the shared input
    /// and textarea states; `KeyField` is the one editor it does not.
    fn text_input_focused(&self, window: &Window, cx: &App) -> bool {
        let Some(focused) = window.focused(cx) else {
            return false;
        };
        self.keys
            .iter()
            .any(|key| key.input.read(cx).focus_handle(cx) == focused)
    }

    /// Show this host's worker links on the Hosts page.
    pub(crate) fn open_worker_hosts(&mut self, cx: &mut Context<Self>) {
        self.prefer_providers = true;
        self.goto(Page::Hosts, cx);
        let source = self.link.remote().cloned();
        self.hosts
            .update(cx, |hosts, cx| hosts.open_worker_links(source, cx));
    }

    /// Take the one slot for background work. The header names it.
    fn begin(&mut self, activity: Activity, page: Page, cx: &mut Context<Self>) {
        self.saving = true;
        self.activity = activity;
        self.saved = false;
        self.notices.clear(page);
        cx.notify();
    }

    fn report_local_error(
        &mut self,
        page: Page,
        message: String,
        location: &'static str,
        cx: &mut Context<Self>,
    ) {
        self.saved = false;
        self.notices.fail(page, message, Some(location));
        cx.notify();
    }

    /// Say how work on `page` ended, on that page.
    fn report(
        &mut self,
        page: Page,
        result: Result<(), String>,
        success: &str,
        cx: &mut Context<Self>,
    ) {
        match result {
            Ok(()) => self.notices.say(page, success),
            Err(e) => {
                self.saved = false;
                self.notices.fail(page, self.host_message(e), None);
            }
        }
        cx.notify();
    }

    /// A paired host's failure names the host.
    fn host_message(&self, message: String) -> String {
        match self.link.remote() {
            Some(host) => format!("{} · {message}", host.name),
            None => message,
        }
    }

    /// Whether this page holds edits that are not saved.
    fn unsaved(&self, page: Page, cx: &App) -> bool {
        match page {
            Page::Providers => self.registry.as_ref().is_some_and(
                |r| !matches!(r.edit(cx), Ok(Edit::Providers { changes }) if changes.is_empty()),
            ),
            Page::Search => self.registry.as_ref().is_some_and(|r| {
                !r.search
                    .patch(&[SEARCH], false, cx)
                    .is_ok_and(|p| p.is_empty())
            }),
            Page::Legacy => self
                .legacy
                .as_ref()
                .is_some_and(|legacy| legacy.unsaved(cx)),
            Page::Favorites => self.favorites != self.settings.favorites,
            Page::Credentials => self.keys.iter().any(|k| !k.input.read(cx).is_empty()),
            Page::Advanced => self.advanced.as_ref().is_some_and(|a| a.unsaved(cx)),
            Page::Memory => self
                .memory
                .as_ref()
                .is_some_and(|memory| memory.read(cx).unsaved(cx)),
            Page::Hosts => self.hosts.read(cx).holds_draft(cx),
            _ => false,
        }
    }

    /// Whether the page offers to put back what is saved. Hosts, Memory and
    /// Advanced have their own way, and a typed API key is erased on close.
    fn discardable(&self, page: Page, cx: &App) -> bool {
        self.conflict.as_ref().is_some_and(|(at, _)| *at == page)
            || match page {
                Page::Providers | Page::Search | Page::Legacy => self.unsaved(page, cx),
                // Stars save by themselves: only a failed save leaves a draft.
                Page::Favorites => !self.saving && self.unsaved(page, cx),
                _ => false,
            }
    }

    /// Close Settings. Typed API keys are erased; every other unsaved edit
    /// stays in this view, an unfinished "Pair a host" form with its invitation
    /// or one-time code included. Returns whether it holds any, so the host keeps the
    /// view for the next time Settings opens.
    pub(crate) fn park(&mut self, cx: &mut Context<Self>) -> bool {
        self.key_interceptor = None;
        for key in &self.keys {
            key.input.update(cx, |field, cx| drop(field.take(cx)));
        }
        // An invitation shown here belongs to the page that was open.
        self.remote = None;
        self.saving
            || rail::RAIL_GROUPS
                .iter()
                .flat_map(|(_, entries)| *entries)
                .any(|entry| self.unsaved(entry.page, cx))
    }

    /// Reopen a parked view on the page it was left on. Forms without edits
    /// are read again; a draft keeps the revision it started from, so saving
    /// it still notices a change made elsewhere meanwhile.
    pub(crate) fn resume(&mut self, project: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        self.key_interceptor = Some(Self::intercept_escape(
            self.host,
            self.workspace.clone(),
            window,
            cx,
        ));
        if self.project != project {
            self.project = project;
            if !self.unsaved(Page::Memory, cx) {
                self.memory = None;
            }
        }
        self.focus.focus(window, cx);
        match self.page {
            Page::Memory => self.open_memory(window, cx),
            page => self.goto(page, cx),
        }
        self.load(Refresh::KeepDrafts, window, cx);
        self.load_new_threads(cx);
    }

    /// Read the settings files again.
    fn load(&mut self, refresh: Refresh, w: &mut Window, cx: &mut Context<Self>) {
        if self.saving {
            return;
        }
        self.saving = true;
        self.activity = Activity::Reading;
        self.saved = false;
        cx.notify();
        let link = self.link.clone();
        cx.spawn_in(w, async move |view, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { link.settings() })
                .await;
            let _ = view.update_in(cx, |s, w, cx| {
                s.saving = false;
                if std::mem::take(&mut s.initial_loading) && s.search_target.is_some() {
                    let view = cx.entity();
                    w.on_next_frame(move |w, cx| {
                        view.update(cx, |s, cx| s.scroll_to_search_target(w, cx))
                    });
                    w.refresh();
                }
                match result {
                    Ok(data) => {
                        match refresh {
                            Refresh::All => s.conflict = None,
                            Refresh::Page(page) => {
                                clear_conflict_for(&mut s.conflict, page);
                                s.notices.clear(page);
                            }
                            Refresh::KeepDrafts => {}
                        }
                        s.install(data, refresh, w, cx);
                    }
                    Err(e) => {
                        s.notices.unreadable = Some(s.host_message(e));
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }
    fn install(
        &mut self,
        mut data: Settings,
        refresh: Refresh,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let all = refresh == Refresh::All;
        let page = match refresh {
            Refresh::Page(page) => Some(page),
            Refresh::All | Refresh::KeepDrafts => None,
        };
        let advanced = refresh == Refresh::KeepDrafts || page == Some(Page::Advanced);
        // A text save can change several native forms at once. Refresh each clean
        // form and keep any unsaved native draft on its original revision.
        let providers =
            all || page == Some(Page::Providers) || advanced && !self.unsaved(Page::Providers, cx);
        let search =
            all || page == Some(Page::Search) || advanced && !self.unsaved(Page::Search, cx);
        let favorites = page == Some(Page::Favorites)
            || !self.resave && (all || advanced && !self.unsaved(Page::Favorites, cx));
        let legacy =
            all || page == Some(Page::Legacy) || advanced && !self.unsaved(Page::Legacy, cx);
        let previous_selected_id = (providers && !all)
            .then(|| {
                let idx = self.selected?;
                let provider = self.registry.as_ref()?.providers.get(idx)?;
                Some(provider.id.read(cx).value().trim().to_owned())
            })
            .flatten();
        let previous_section = self.section;
        if providers || search {
            match (providers, self.registry.as_mut(), data.registry.take()) {
                (false, Some(draft), Some(rows)) => {
                    draft.search = Fields::new(rows.search, &[SEARCH], w, cx);
                }
                (_, previous, Some(rows)) => {
                    let mut loaded = Registry::new(rows, w, cx);
                    if !search && let Some(draft) = previous {
                        std::mem::swap(&mut loaded.search, &mut draft.search);
                    }
                    self.registry = Some(loaded);
                }
                (_, _, None) => self.registry = None,
            }
        }
        if search {
            self.search_revision = data.revisions.registry.clone();
        }
        let mut refresh_selected_models = None;
        if providers {
            let revision = data.revisions.registry.clone();
            self.selected = None;
            self.model = None;
            self.section = Section::Connection;
            self.detected_endpoints.clear();
            self.discovered_models.retain(|_, state| match state {
                DiscoveredCatalog::Loaded { revision: seen, .. }
                | DiscoveredCatalog::Error { revision: seen, .. } => *seen == revision,
                DiscoveredCatalog::Loading => false,
            });
            if let Some(selected_id) = previous_selected_id
                && let Some(new_idx) = self.registry.as_ref().and_then(|r| {
                    r.providers
                        .iter()
                        .position(|p| p.original.as_deref() == Some(selected_id.as_str()))
                })
            {
                self.selected = Some(new_idx);
                self.section = previous_section;
                if previous_section == Section::Models {
                    refresh_selected_models = Some(new_idx);
                }
            }
        } else {
            data.revisions.registry = self.settings.revisions.registry.clone();
        }
        if favorites {
            if !self.resave {
                self.favorites.clone_from(&data.favorites);
            }
        } else {
            data.favorites.clone_from(&self.settings.favorites);
            data.revisions.favorites = self.settings.revisions.favorites.clone()
        }
        if legacy {
            self.legacy = data.legacy.take().map(|l| {
                let initial_model = l.model.as_ref().map(forms::display).unwrap_or_default();
                Legacy {
                    id: l.id,
                    model: forms::input(&initial_model, "Default model ID", w, cx),
                    initial_model,
                    fields: Fields::new(l.fields, &[LEGACY], w, cx),
                }
            })
        } else {
            data.revisions.legacy = self.settings.revisions.legacy.clone()
        }
        if !matches!(
            refresh,
            Refresh::All | Refresh::KeepDrafts | Refresh::Page(Page::Credentials)
        ) {
            data.revisions.keys = self.settings.revisions.keys.clone();
        }
        let mut old = std::mem::take(&mut self.keys);
        self.keys = data
            .credentials
            .iter()
            .map(|c| KeyField {
                credential: c.clone(),
                input: old
                    .iter()
                    .position(|k| k.credential.name == c.name && k.credential.scope == c.scope)
                    .map(|i| old.remove(i).input)
                    .unwrap_or_else(|| {
                        let field = cx.new(key_field::KeyField::new);
                        cx.subscribe_in(&field, w, |s, field, _: &key_field::Submit, w, cx| {
                            if let Some(i) = s.keys.iter().position(|k| k.input == *field) {
                                s.key(i, false, w, cx);
                            }
                        })
                        .detach();
                        field
                    }),
            })
            .collect();
        if all && data.api_provider.is_none() && !self.prefer_providers {
            self.goto(Page::Accounts, cx)
        }
        self.notices.unreadable = (!data.issues.is_empty()).then(|| data.issues.join("\n"));
        self.settings = data;
        if let Some(index) = refresh_selected_models {
            self.maybe_discover_provider_models(index, cx);
        }
        cx.notify();
    }
    fn submit(
        &mut self,
        request: Request,
        after: Option<Page>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.saving {
            // Star edits autosave and update the list at once. Queue the newest
            // list even when the rail moved to another page while the save ran.
            if is_favorites_edit(&request) {
                self.resave = true;
                cx.notify();
            }
            return;
        }
        // The request decides which section it changes. A queued star save can
        // run while another page is visible, so the visible page is only a
        // fallback for a request with no section of its own.
        let page = request_page(&request, self.page);
        let saved_providers: Vec<String> = if after == Some(Page::Credentials) {
            self.selected
                .and_then(|index| self.registry.as_ref()?.providers.get(index))
                .map(|provider| {
                    let mut ids = vec![provider.id.read(cx).value().trim().to_owned()];
                    for companion in &provider.companions {
                        let cid = companion.id.read(cx).value().trim().to_owned();
                        if !cid.is_empty() && !ids.contains(&cid) {
                            ids.push(cid);
                        }
                    }
                    ids.retain(|id| !id.is_empty());
                    ids
                })
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        let link = self.link.clone();
        self.begin(Activity::Saving, page, cx);
        cx.spawn_in(w, async move |view, cx| {
            let (request, result) = cx.background_executor().spawn(async move {
                let result = link.apply(&request);
                (request, result)
            }).await;
            let _ = view.update_in(cx, |s, w, cx| {
                s.saving = false;
                if !matches!(&result, Ok(Ok(_))) {
                    if page == Page::Favorites {
                        // A failed write leaves the draft for an explicit retry.
                        s.resave = false;
                    }
                    s.restore_key(request, cx);
                }
                match result {
                    Ok(Ok(data)) => {
                        // A queued favorites save can finish while a conflict
                        // belongs to another page. Clearing it would make the
                        // untouched draft save against a stale revision.
                        clear_conflict_for(&mut s.conflict, page);
                        s.install(data, Refresh::Page(page), w, cx);
                        if let Some(next) = after.filter(|_| s.page == page) {
                            if !saved_providers.is_empty() {
                                s.credential_providers = saved_providers;
                            }
                            s.goto(next, cx);
                        }
                        if page == Page::Credentials || page == Page::Providers {
                            s.tested_provider = None;
                        }
                        if page == Page::Credentials {
                            // A saved key may now unlock automatic model discovery.
                            s.discovered_models.clear();
                        }
                        if s.notices.unreadable.is_none() {
                            s.saved = true;
                            if page == Page::Credentials {
                                // A key write is worth naming; the SAVED pill already
                                // covers a routine preference save without moving the form.
                                s.report(page, Ok(()), "Credential updated.", cx);
                            }
                        }
                    }
                    Ok(Err(revision)) => {
                        s.conflict = Some((page, revision));
                        s.report(page, Err("Changed on disk. Your draft is still here. Save again to apply your edits to the new revision, or discard the draft and reload.".into()), "", cx);
                    }
                    Err(message) => s.report(page, Err(message), "", cx),
                }
            });
        }).detach();
    }
    fn restore_key(&self, request: Request, cx: &mut Context<Self>) {
        // Settings closed meanwhile: a typed key does not outlive it.
        if self.key_interceptor.is_none() {
            return;
        }
        if let Request::EditKey {
            name,
            scope,
            value: Some(value),
            ..
        } = request
            && let Some(field) = self
                .keys
                .iter()
                .find(|k| k.credential.name == name && k.credential.scope == scope)
        {
            field.input.update(cx, |f, cx| f.restore(value, cx));
        }
    }
    fn revision(&self, page: Page) -> String {
        page_revision(
            page,
            self.conflict.as_ref(),
            &self.settings.revisions,
            &self.search_revision,
        )
    }
    /// Save the star list with the favorites revision, independent of the page
    /// the rail currently shows.
    fn save_favorites(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.submit(
            favorites_request(self.revision(Page::Favorites), self.favorites.clone()),
            None,
            w,
            cx,
        );
    }
    fn save(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.page == Page::Providers
            && let Some(registry) = self.registry.as_ref()
        {
            for provider in &registry.providers {
                if provider.original.is_none() || provider.is_dirty(cx) {
                    provider.normalize_endpoints(w, cx);
                }
            }
        }
        let draft = (|| -> Result<Edit, String> {
            Ok(match self.page {
                Page::Providers => self
                    .registry
                    .as_ref()
                    .ok_or("Could not read providers.")?
                    .edit(cx)?,
                Page::Search => Edit::Search {
                    fields: self
                        .registry
                        .as_ref()
                        .ok_or("Could not read search settings.")?
                        .search
                        .patch(&[SEARCH], false, cx)?,
                },
                Page::Legacy => {
                    let l = self.legacy.as_ref().ok_or("No legacy provider selected.")?;
                    let mut fields = l.fields.patch(&[LEGACY], false, cx)?;
                    let model = l.model.read(cx).value().trim().to_owned();
                    if model != l.initial_model {
                        fields.insert(Key::Model, (!model.is_empty()).then_some(Cell::Text(model)));
                    }
                    Edit::Legacy {
                        id: l.id.clone(),
                        fields,
                    }
                }
                Page::Favorites => Edit::Favorites {
                    models: self.favorites.clone(),
                },
                _ => return Err("Select a settings page.".into()),
            })
        })();
        match draft {
            Ok(edit) => {
                let next = (self.page == Page::Providers && self.selected.is_some())
                    .then_some(Page::Credentials);
                self.submit(
                    Request::Edit {
                        revision: self.revision(self.page),
                        edit,
                    },
                    next,
                    w,
                    cx,
                )
            }
            Err(e) => self.report(self.page, Err(e), "", cx),
        }
    }
    fn add_provider(
        &mut self,
        mut row: model::ProviderRow,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(registry) = self.registry.as_mut() else {
            return;
        };
        let base = row.id.clone();
        let mut n = 2;
        while registry
            .providers
            .iter()
            .any(|p| p.id.read(cx).value().as_ref() == row.id)
        {
            row.id = format!("{base}-{n}");
            n += 1;
        }
        if row.id != base {
            row.fields.insert(
                Key::CredentialEnv,
                Cell::Text(format!(
                    "{}_API_KEY",
                    row.id.to_uppercase().replace('-', "_")
                )),
            );
        }
        registry.providers.push(Provider::new(row, true, w, cx));
        self.selected = Some(registry.providers.len() - 1);
        self.model = None;
        self.section = Section::Connection;
        self.goto(Page::Providers, cx);
    }
    fn key(&mut self, i: usize, remove: bool, w: &mut Window, cx: &mut Context<Self>) {
        if self.saving {
            return;
        }
        let Some(k) = self.keys.get(i) else { return };
        let req = Request::EditKey {
            revision: self.revision(Page::Credentials),
            name: k.credential.name.clone(),
            scope: k.credential.scope.clone(),
            value: (!remove).then(|| k.input.update(cx, |f, cx| f.take(cx))),
        };
        self.submit(req, None, w, cx)
    }
    fn provider_has_credential(&self, provider: &Provider, cx: &App) -> bool {
        let env_key = provider.fields.value(Key::CredentialEnv, cx);
        if env_key.is_empty() {
            return false;
        }
        let base_url = url::Url::parse(&provider.fields.value(Key::BaseUrl, cx)).ok();
        let private_url = provider.fields.is_private(Key::BaseUrl);
        self.keys.iter().any(|k| {
            let c = &k.credential;
            c.name == env_key
                && (c.saved || c.environment)
                && (private_url
                    || c.environment
                    || base_url.as_ref().is_some_and(|base| {
                        url::Url::parse(&c.scope).is_ok_and(|scope| &scope == base)
                    }))
        })
    }
    fn provider_uses_env_credential(&self, provider: &Provider, cx: &App) -> bool {
        let env_key = provider.fields.value(Key::CredentialEnv, cx);
        !env_key.is_empty()
            && self
                .keys
                .iter()
                .any(|k| k.credential.name == env_key && k.credential.environment)
    }
    fn sibling_providers(&self, index: usize, cx: &App) -> Vec<usize> {
        let Some(registry) = &self.registry else {
            return Vec::new();
        };
        let Some(current) = registry.providers.get(index) else {
            return Vec::new();
        };
        let current_url = current.fields.value(Key::BaseUrl, cx);
        let current_id = current.id.read(cx).value().trim().to_owned();
        let current_stem = provider_id_stem(&current_id);
        let current_name = current.fields.value(Key::Name, cx);
        registry
            .providers
            .iter()
            .enumerate()
            .filter(|&(other_idx, other)| {
                if other_idx == index {
                    return false;
                }
                let other_url = other.fields.value(Key::BaseUrl, cx);
                if !current.fields.is_private(Key::BaseUrl)
                    && !other.fields.is_private(Key::BaseUrl)
                    && endpoint::same_origin(&current_url, &other_url)
                {
                    return true;
                }
                let other_id = other.id.read(cx).value().trim().to_owned();
                if !current_stem.is_empty() && provider_id_stem(&other_id) == current_stem {
                    return true;
                }
                let other_name = other.fields.value(Key::Name, cx);
                !current_name.is_empty() && other_name.eq_ignore_ascii_case(&current_name)
            })
            .map(|(other_idx, _)| other_idx)
            .collect()
    }
    fn discover_provider_models(&mut self, i: usize, cx: &mut Context<Self>) {
        let Some(provider) = self.registry.as_ref().and_then(|r| r.providers.get(i)) else {
            return;
        };
        let Some(id) = provider.original.clone() else {
            return;
        };
        if matches!(
            self.discovered_models.get(&id),
            Some(DiscoveredCatalog::Loading)
        ) {
            return;
        }
        let revision = self.settings.revisions.registry.clone();
        let Some(expected_catalog_endpoint) =
            self.settings.provider_catalog_endpoints.get(&id).cloned()
        else {
            return;
        };
        let discovery_on = provider.discovery_enabled(cx);
        let link = self.link.clone();
        self.discovered_models
            .insert(id.clone(), DiscoveredCatalog::Loading);
        cx.notify();
        cx.spawn(async move |view, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    link.request::<Vec<String>>(Request::DiscoverProviderModels {
                        id: id.clone(),
                        revision: revision.clone(),
                        expected_catalog_endpoint,
                    })
                    .map(|models| (id.clone(), revision.clone(), models))
                    .map_err(|message| (id, revision, message))
                })
                .await;
            let _ = view.update(cx, |s, cx| {
                match result {
                    Ok((id, revision, models)) => {
                        if discovery_on {
                            let aliases: Vec<String> = models
                                .iter()
                                .map(|model_id| format!("{id}/{model_id}"))
                                .collect();
                            s.settings.models =
                                ox_desk_core::ports::ox::merge_catalog(&s.settings.models, aliases);
                        }
                        s.discovered_models
                            .insert(id, DiscoveredCatalog::Loaded { revision, models });
                    }
                    Err((id, revision, message)) => {
                        s.discovered_models
                            .insert(id, DiscoveredCatalog::Error { revision, message });
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }
    fn maybe_discover_provider_models(&mut self, i: usize, cx: &mut Context<Self>) {
        let Some(provider) = self.registry.as_ref().and_then(|r| r.providers.get(i)) else {
            return;
        };
        let Some(id) = provider.original.clone() else {
            return;
        };
        if provider.is_dirty(cx) || !self.provider_has_credential(provider, cx) {
            return;
        }
        let current_rev = &self.settings.revisions.registry;
        let already_current = match self.discovered_models.get(&id) {
            Some(DiscoveredCatalog::Loading) => true,
            Some(DiscoveredCatalog::Loaded { revision, .. }) => revision == current_rev,
            Some(DiscoveredCatalog::Error { .. }) | None => false,
        };
        if !already_current {
            self.discover_provider_models(i, cx);
        }
    }
    fn enable_provider_discovery(&mut self, i: usize, w: &mut Window, cx: &mut Context<Self>) {
        if self.saving {
            return;
        }
        let Some(id) = self
            .registry
            .as_ref()
            .and_then(|r| r.providers.get(i))
            .and_then(|p| p.original.clone())
        else {
            return;
        };
        let mut fields = model::Changes::new();
        fields.insert(Key::Discovery, Some(Cell::Bool(true)));
        let request = Request::Edit {
            revision: self.revision(Page::Providers),
            edit: Edit::Providers {
                changes: vec![model::ProviderEdit {
                    row: model::RowEdit {
                        original: Some(id),
                        id: Some(
                            self.registry.as_ref().unwrap().providers[i]
                                .id
                                .read(cx)
                                .value()
                                .trim()
                                .to_owned(),
                        ),
                        fields,
                    },
                    models: Vec::new(),
                }],
            },
        };
        self.submit(request, None, w, cx);
    }
    fn apply_detected_endpoint(&mut self, id: String, w: &mut Window, cx: &mut Context<Self>) {
        if self.saving {
            return;
        }
        let Some(probe) = self.detected_endpoints.get(&id).cloned() else {
            return;
        };
        let Some(index) = self.registry.as_ref().and_then(|r| {
            r.providers
                .iter()
                .position(|p| p.original.as_ref() == Some(&id))
        }) else {
            return;
        };
        let uses_env = self
            .provider_uses_env_credential(&self.registry.as_ref().unwrap().providers[index], cx);
        let url_changed = self.registry.as_ref().unwrap().providers[index]
            .fields
            .value(Key::BaseUrl, cx)
            != probe.base_url;
        if let Some(provider) = self
            .registry
            .as_mut()
            .and_then(|r| r.providers.get_mut(index))
        {
            provider
                .fields
                .set_value(Key::BaseUrl, &probe.base_url, w, cx);
            provider
                .fields
                .set_value(Key::WireApi, &probe.wire_api, w, cx);
            provider.fields.set_value(Key::Discovery, "true", w, cx);
        }
        let draft = self.registry.as_ref().and_then(|r| r.edit(cx).ok());
        let Some(edit) = draft else {
            return;
        };
        self.selected = Some(index);
        self.detected_endpoints.remove(&id);
        let next = (url_changed && !uses_env).then_some(Page::Credentials);
        self.submit(
            Request::Edit {
                revision: self.revision(Page::Providers),
                edit,
            },
            next,
            w,
            cx,
        );
    }
    fn test_provider(&mut self, i: usize, cx: &mut Context<Self>) {
        let Some(provider) = self.registry.as_ref().and_then(|r| r.providers.get(i)) else {
            return;
        };
        let Some(id) = provider.original.clone() else {
            self.report(
                Page::Providers,
                Err("Save this provider before testing.".into()),
                "",
                cx,
            );
            return;
        };
        if provider.is_dirty(cx) {
            self.report(
                Page::Providers,
                Err("Save your provider changes before testing.".into()),
                "",
                cx,
            );
            return;
        }
        let revision = self.settings.revisions.registry.clone();
        let expected_base_url = (!provider.fields.is_private(Key::BaseUrl))
            .then(|| provider.fields.value(Key::BaseUrl, cx))
            .filter(|url| !url.is_empty());
        let expected_catalog_endpoint = self.settings.provider_catalog_endpoints.get(&id).cloned();
        let discovery_on = provider.discovery_enabled(cx);
        let link = self.link.clone();
        let continuing = self.credential_providers.contains(&id);
        self.tested_provider = None;
        self.detected_endpoints.remove(&id);
        // The keys page offers the test too: its result belongs there.
        let page = self.page;
        self.begin(Activity::Testing, page, cx);
        cx.spawn(async move |view, cx| {
            let (id, revision, probe_result, fallback_model) = cx
                .background_executor()
                .spawn(async move {
                    let probe = if let Some(base_url) = expected_base_url.clone() {
                        match link.request::<model::ProbeResult>(Request::ProbeProvider {
                            id: id.clone(),
                            revision: revision.clone(),
                            expected_base_url: base_url,
                        }) {
                            Ok(result) => Ok(result),
                            Err(err) if is_unsupported_probe_error(&err) => {
                                // Fallback for older remote hosts that do not support probe_provider.
                                fallback_test_provider(
                                    &link,
                                    &id,
                                    &revision,
                                    expected_catalog_endpoint.as_deref(),
                                )
                            }
                            Err(err) => Err(err),
                        }
                    } else {
                        fallback_test_provider(
                            &link,
                            &id,
                            &revision,
                            expected_catalog_endpoint.as_deref(),
                        )
                    };
                    let model = (continuing
                        && probe
                            .as_ref()
                            .is_ok_and(|p| p.matched_saved && !p.models.is_empty()))
                    .then(|| {
                        link.request::<Vec<String>>(Request::ProviderModels { id: id.clone() })
                            .ok()
                            .and_then(|models| models.into_iter().next())
                    })
                    .flatten();
                    (id, revision, probe, model)
                })
                .await;
            let _ = view.update(cx, |s, cx| {
                s.saving = false;
                match probe_result {
                    Ok(probe) => {
                        let count = probe.models.len();
                        if !probe.models.is_empty() {
                            if probe.matched_saved && discovery_on {
                                let aliases: Vec<String> = probe
                                    .models
                                    .iter()
                                    .map(|model_id| format!("{id}/{model_id}"))
                                    .collect();
                                s.settings.models = ox_desk_core::ports::ox::merge_catalog(
                                    &s.settings.models,
                                    aliases,
                                );
                            }
                            s.discovered_models.insert(
                                id.clone(),
                                DiscoveredCatalog::Loaded {
                                    revision,
                                    models: probe.models.clone(),
                                },
                            );
                        }
                        if probe.matched_saved {
                            s.detected_endpoints.remove(&id);
                            let launch_model = fallback_model.or_else(|| {
                                discovery_on
                                    .then(|| probe.models.first().map(|m| format!("{id}/{m}")))
                                    .flatten()
                            });
                            if continuing && count > 0 {
                                s.tested_provider = Some((id.clone(), launch_model.clone()));
                            }
                            let summary = if !discovery_on && count > 0 {
                                format!(
                                    "Connection succeeded. Found {}, but Discover models is off. Turn on Discover models to use them automatically.",
                                    model_count_label(count)
                                )
                            } else if continuing && count > 0 && launch_model.is_none() {
                                "Connection succeeded. Choose one of this provider's models from the workbench.".to_owned()
                            } else {
                                format!(
                                    "Connection succeeded. {} available.",
                                    model_count_label(count)
                                )
                            };
                            s.report(page, Ok(()), &summary, cx);
                        } else {
                            let notice = format!(
                                "Saved endpoint did not respond, but found {} at {} ({}). Click \"Use detected endpoint\" to apply it.",
                                model_count_label(count),
                                probe.base_url,
                                endpoint::wire_label(&probe.wire_api),
                            );
                            s.detected_endpoints.insert(id, probe);
                            s.report(page, Ok(()), &notice, cx);
                        }
                    }
                    Err(e) => s.report(page, Err(e), "", cx),
                }
            });
        })
        .detach();
    }
    /// Read the model catalog again. Opening Starred models does it quietly;
    /// only an operator who pressed Refresh is told that it worked.
    fn fetch_models(&mut self, announce: bool, cx: &mut Context<Self>) {
        if self.loading_models {
            return;
        }
        self.loading_models = true;
        let link = self.link.clone();
        cx.spawn(async move |s, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { link.models() })
                .await;
            let _ = s.update(cx, |s, cx| {
                s.loading_models = false;
                cx.notify();
                match result {
                    Ok(models) => {
                        s.settings.models =
                            ox_desk_core::ports::ox::merge_catalog(&s.settings.models, models);
                        if announce {
                            s.report(Page::Favorites, Ok(()), "Model catalog updated.", cx);
                        }
                    }
                    Err(e) => s.report(Page::Favorites, Err(e), "", cx),
                }
            });
        })
        .detach();
        cx.notify();
    }
    fn account_view(&self, p: Palette, cx: &mut Context<Self>) -> Div {
        let card = |title: &str, sub: &str| {
            div()
                .flex()
                .flex_col()
                .gap_3()
                .p_4()
                .border_1()
                .border_color(rgb(p.line))
                .rounded_lg()
                .bg(rgb(p.panel))
                .child(div().text_size(p.text(Step::Title)).child(title.to_owned()))
                .child(
                    div()
                        .text_size(p.text(Step::Ui))
                        .text_color(rgb(p.muted))
                        .child(sub.to_owned()),
                )
        };
        let computer = self
            .link
            .remote()
            .map_or_else(|| "this computer".to_owned(), |host| host.name.clone());
        let codex = match self.settings.chatgpt_account.as_deref() {
            Some("configured_keyring") => {
                format!("Codex checks the system keyring on {computer} when a session opens.")
            }
            Some(_) => format!("A native Codex sign-in is saved on {computer}."),
            None => "Use your ChatGPT plan with stock Codex.".to_owned(),
        };
        let claude = if self.settings.claude_account {
            format!("A native Claude sign-in is saved on {computer}.")
        } else {
            "Use your Claude subscription in the installed Claude Code terminal.".to_owned()
        };
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                card("ChatGPT", &codex).child(div().child(crate::kit::button(
                    p,
                    "chatgpt-sign-in",
                    "Sign in with ChatGPT",
                    true,
                    true,
                    cx.listener(|s, _, _, cx| {
                        let result = s.link.remote().map_or_else(
                            || platform::launch_chatgpt_login(&s.project),
                            |h| {
                                crate::terminal::open_remote(
                                    h.clone(),
                                    ox_host_web::terminal_protocol::OpenTerminal::CodexLogin,
                                    cx,
                                )
                            },
                        );
                        s.report(
                            Page::Accounts,
                            result,
                            "Complete sign-in in the terminal, then return to your session.",
                            cx,
                        );
                    }),
                ))),
            )
            .child(
                card(
                    "API provider",
                    "Choose a provider and add its key to use API models in Codex.",
                )
                .child(div().child(crate::kit::button(
                    p,
                    "setup-api",
                    "Configure provider",
                    false,
                    true,
                    cx.listener(|s, _, _, cx| {
                        s.selected = None;
                        s.goto(Page::Providers, cx)
                    }),
                ))),
            )
            .child(
                card("Claude Code", &claude).child(div().child(crate::kit::button(
                    p,
                    "claude-sign-in",
                    "Sign in with Claude",
                    false,
                    true,
                    cx.listener(|s, _, _, cx| {
                        let result = s.link.remote().map_or_else(
                            || platform::launch_claude_login(&s.project),
                            |h| {
                                crate::terminal::open_remote(
                                    h.clone(),
                                    ox_host_web::terminal_protocol::OpenTerminal::ClaudeLogin,
                                    cx,
                                )
                            },
                        );
                        s.report(
                            Page::Accounts,
                            result,
                            "Complete Claude Code sign-in in the terminal.",
                            cx,
                        );
                    }),
                ))),
            )
            .child(
                card(
                    "Antigravity",
                    "Use your Google account with the official Antigravity CLI.",
                )
                .child(div().child(crate::kit::button(
                    p,
                    "antigravity-sign-in",
                    "Sign in with Google",
                    false,
                    true,
                    cx.listener(|s, _, _, cx| {
                        let result = s.link.remote().map_or_else(
                            || {
                                platform::launch_login(
                                    ox_desk_core::runtime::Runtime::Antigravity,
                                    &s.project,
                                )
                            },
                            |h| {
                                crate::terminal::open_remote(
                                    h.clone(),
                                    ox_host_web::terminal_protocol::OpenTerminal::AntigravityLogin,
                                    cx,
                                )
                            },
                        );
                        s.report(
                            Page::Accounts,
                            result,
                            "Complete Antigravity sign-in in the terminal.",
                            cx,
                        );
                    }),
                ))),
            )
            .child(self.target(
                p,
                rail::SearchField::CacheTtlCompaction,
                card(
                    "Prompt-cache TTL compaction",
                    "Suggest compacting idle threads over 150k tokens before the prompt cache expires. Compaction never runs automatically.",
                )
                .child(match self.host_behavior(p, cx) {
                    Ok(current) => self
                        .host_choices(
                            "Compaction prompt",
                            &[
                                (
                                    "Show compaction chip",
                                    behavior::Behavior {
                                        suggest_cache_ttl_compaction: true,
                                        ..current
                                    },
                                ),
                                (
                                    "Off",
                                    behavior::Behavior {
                                        suggest_cache_ttl_compaction: false,
                                        ..current
                                    },
                                ),
                            ],
                            current,
                            p,
                            cx,
                        )
                        .into_any_element(),
                    Err(loading) => loading,
                }),
            ))
    }
    fn detected_endpoint_card(&self, id: &str, p: Palette, cx: &mut Context<Self>) -> Option<Div> {
        let probe = self.detected_endpoints.get(id)?;
        let id = id.to_owned();
        let detail = format!(
            "Found {} at {} ({}).",
            model_count_label(probe.models.len()),
            probe.base_url,
            endpoint::wire_label(&probe.wire_api)
        );
        Some(
            crate::kit::col()
                .gap_2()
                .p_3()
                .rounded_md()
                .border_1()
                .border_color(rgb(p.accent))
                .bg(rgb(p.panel))
                .child(div().text_size(p.text(Step::Ui)).child(detail))
                .child(div().child(crate::kit::button(
                    p,
                    SharedString::from(format!("apply-detected-{id}")),
                    "Use detected endpoint",
                    false,
                    !self.saving,
                    cx.listener(move |s, _, w, cx| s.apply_detected_endpoint(id.clone(), w, cx)),
                ))),
        )
    }
    fn providers_view(&self, p: Palette, cx: &mut Context<Self>) -> Div {
        let mut view = div().flex().flex_col().gap_4();
        let Some(registry) = &self.registry else {
            return view.child("The provider file could not be loaded.");
        };
        if let Some(i) = self.selected
            && let Some(provider) = registry.providers.get(i)
        {
            let provider_id = provider.original.clone();
            let discovered_count =
                provider_id
                    .as_deref()
                    .and_then(|id| match self.discovered_models.get(id) {
                        Some(DiscoveredCatalog::Loaded { models, .. }) => Some(models.len()),
                        _ => None,
                    });
            let models_tab_title: SharedString = match discovered_count {
                Some(n) => format!("Models ({n})").into(),
                None if !provider.models.is_empty() => {
                    format!("Models ({})", provider.models.len()).into()
                }
                None => "Models".into(),
            };
            let mut sections = div().flex().gap_2().flex_wrap();
            for (s, id_key, title) in [
                (
                    Section::Connection,
                    "Connection",
                    SharedString::from("Connection"),
                ),
                (
                    Section::Options,
                    "Adapter options",
                    SharedString::from("Adapter options"),
                ),
                (Section::Models, "Models", models_tab_title),
            ] {
                if s == Section::Options && provider.wire_fields(cx).is_empty() {
                    continue;
                }
                sections = sections.child(rail::segmented_button(
                    p,
                    id_key,
                    title,
                    self.section == s,
                    true,
                    cx.listener(move |v, _, _, cx| {
                        v.section = s;
                        v.scroll.set_offset(point(px(0.), px(0.)));
                        if s == Section::Models {
                            v.maybe_discover_provider_models(i, cx);
                        }
                        cx.notify()
                    }),
                ));
            }
            let saving = self.saving;
            let dirty = provider.is_dirty(cx);
            view = view
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(crate::kit::button(
                            p,
                            "all-providers",
                            "‹  All providers",
                            false,
                            true,
                            cx.listener(|v, _, _, cx| {
                                v.selected = None;
                                v.model = None;
                                cx.notify()
                            }),
                        ))
                        .child(crate::kit::button(
                            p,
                            "save-provider",
                            if provider.companions.is_empty() {
                                "Save provider"
                            } else {
                                "Save endpoints"
                            },
                            true,
                            !saving,
                            cx.listener(|s, _, w, cx| s.save(w, cx)),
                        )),
                )
                .child(sections)
                .child(div().child(crate::kit::button(
                    p,
                    "test-provider",
                    "Test saved connection",
                    false,
                    !saving && provider.original.is_some() && !dirty,
                    cx.listener(move |s, _, _, cx| s.test_provider(i, cx)),
                )));
            if let Some(id) = provider_id.as_deref()
                && let Some(card) = self.detected_endpoint_card(id, p, cx)
            {
                view = view.child(card);
            }
            match self.section {
                Section::Connection => {
                    view = view
                        .child(input_row("Provider ID", &provider.id, saving, p))
                        .child(
                            provider
                                .fields
                                .render(CONNECTION, "provider", saving, p, cx),
                        );

                    // Additional endpoints (e.g. both OpenAI and Anthropic Messages on
                    // Alibaba, OpenRouter, OpenCode Go, or a self-hosted gateway).
                    let siblings = self.sibling_providers(i, cx);
                    let mut configured_wires: Vec<String> =
                        vec![provider.fields.value(Key::WireApi, cx)];
                    for &sib in &siblings {
                        configured_wires
                            .push(registry.providers[sib].fields.value(Key::WireApi, cx));
                    }
                    for companion in &provider.companions {
                        configured_wires.push(companion.wire_api.clone());
                    }

                    let mut extra = layout::section(p, "Additional endpoints").child(
                        crate::kit::small(
                            p,
                            "Add another API format for this provider (for example both OpenAI and Anthropic Messages).",
                        ),
                    );
                    for sib in siblings {
                        let other = &registry.providers[sib];
                        let other_id = other.id.read(cx).value().to_string();
                        let other_wire = other.fields.value(Key::WireApi, cx);
                        let other_url = if other.fields.is_private(Key::BaseUrl) {
                            "Private URL".to_owned()
                        } else {
                            other.fields.value(Key::BaseUrl, cx)
                        };
                        extra = extra.child(
                            div()
                                .id(("sibling-provider", sib))
                                .rounded_md()
                                .border_1()
                                .border_color(rgb(p.line))
                                .bg(rgb(p.panel))
                                .p_3()
                                .cursor_pointer()
                                .hover(move |s| s.bg(rgb(p.hover)))
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap_2()
                                .child(
                                    crate::kit::col()
                                        .min_w_0()
                                        .child(format!(
                                            "{other_id}  ·  {}",
                                            endpoint::wire_label(&other_wire)
                                        ))
                                        .child(crate::kit::small(p, other_url)),
                                )
                                .child(crate::kit::small(p, "Edit  ›"))
                                .on_click(cx.listener(move |s, _, _, cx| {
                                    s.selected = Some(sib);
                                    s.section = Section::Connection;
                                    s.model = None;
                                    cx.notify();
                                })),
                        );
                    }
                    for (c_idx, companion) in provider.companions.iter().enumerate() {
                        let raw_url = companion.base_url.read(cx).value().trim().to_owned();
                        let norm_hint = endpoint::normalize_endpoint(&raw_url, &companion.wire_api)
                            .filter(|n| n.url_changed)
                            .map(|n| format!("Normalizes to {}", n.base_url));
                        let mut url_col = crate::kit::col()
                            .gap_1()
                            .child(rail::form_input(&companion.base_url, saving));
                        if let Some(hint) = norm_hint {
                            url_col = url_col.child(crate::kit::small(p, hint));
                        }
                        extra = extra.child(
                            crate::kit::col()
                                .gap_3()
                                .p_3()
                                .rounded_md()
                                .border_1()
                                .border_color(rgb(p.line))
                                .bg(rgb(p.panel))
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .justify_between()
                                        .gap_2()
                                        .child(
                                            div()
                                                .text_size(p.text(Step::Ui))
                                                .font_weight(FontWeight::MEDIUM)
                                                .child(endpoint::wire_label(&companion.wire_api)),
                                        )
                                        .child(crate::kit::button(
                                            p,
                                            ("remove-companion", c_idx),
                                            "Remove",
                                            false,
                                            !saving,
                                            cx.listener(move |s, _, _, cx| {
                                                if let Some(r) = s.registry.as_mut()
                                                    && let Some(prov) = r.providers.get_mut(i)
                                                    && c_idx < prov.companions.len()
                                                {
                                                    prov.companions.remove(c_idx);
                                                }
                                                cx.notify();
                                            }),
                                        )),
                                )
                                .child(input_row("Provider ID", &companion.id, saving, p))
                                .child(layout::field(p, "API endpoint", url_col))
                                .child(input_row(
                                    "Key environment variable",
                                    &companion.env_key,
                                    saving,
                                    p,
                                )),
                        );
                    }
                    let mut add_buttons = div().flex().flex_wrap().gap_2();
                    let mut has_add_buttons = false;
                    for wire in endpoint::WIRE_CHOICES {
                        if configured_wires.iter().any(|seen| seen == wire) {
                            continue;
                        }
                        has_add_buttons = true;
                        let label = format!("＋  Add {} endpoint", endpoint::wire_label(wire));
                        add_buttons = add_buttons.child(crate::kit::button(
                            p,
                            SharedString::from(format!("add-companion-{wire}")),
                            label,
                            false,
                            !saving,
                            cx.listener(move |s, _, w, cx| {
                                if let Some(r) = s.registry.as_mut() {
                                    let existing_ids: Vec<String> =
                                        r.providers
                                            .iter()
                                            .flat_map(|prov| {
                                                std::iter::once(
                                                    prov.id.read(cx).value().trim().to_owned(),
                                                )
                                                .chain(prov.companions.iter().map(|c| {
                                                    c.id.read(cx).value().trim().to_owned()
                                                }))
                                            })
                                            .collect();
                                    if let Some(prov) = r.providers.get_mut(i) {
                                        prov.normalize_endpoints(w, cx);
                                        prov.add_companion(wire, &existing_ids, w, cx);
                                    }
                                }
                                cx.notify();
                            }),
                        ));
                    }
                    if has_add_buttons {
                        extra = extra.child(add_buttons);
                    }
                    view = view.child(extra);
                }
                Section::Options => {
                    view = view.child(provider.fields.render(
                        provider.wire_fields(cx),
                        "adapter",
                        saving,
                        p,
                        cx,
                    ))
                }
                Section::Models => {
                    if let Some(m) = self.model
                        && let Some(model) = provider.models.get(m)
                    {
                        return view
                            .child(crate::kit::button(
                                p,
                                "all-models",
                                "‹  Model list",
                                false,
                                true,
                                cx.listener(|s, _, _, cx| {
                                    s.model = None;
                                    cx.notify()
                                }),
                            ))
                            .child(model.render(MODEL, "model", saving, p, cx))
                            .child(div().child(crate::kit::button(
                                p,
                                "remove-model",
                                "Remove model from draft",
                                false,
                                !saving,
                                cx.listener(move |s, _, _, cx| {
                                    if let Some(r) = s.registry.as_mut() {
                                        r.providers[i].models.remove(m);
                                    }
                                    s.model = None;
                                    cx.notify()
                                }),
                            )));
                    }

                    let discovery_on = provider.discovery_enabled(cx);
                    let has_credential = self.provider_has_credential(provider, cx);
                    let catalog_state = provider_id
                        .as_deref()
                        .and_then(|id| self.discovered_models.get(id));
                    let loading_catalog = matches!(catalog_state, Some(DiscoveredCatalog::Loading));
                    let discovered_heading = match catalog_state {
                        Some(DiscoveredCatalog::Loaded { models, .. }) => {
                            format!("Available models ({})", models.len())
                        }
                        _ => "Available models".to_owned(),
                    };
                    let mut available = crate::kit::col().gap_2().child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .child(layout::heading(p, discovered_heading))
                            .when(
                                provider.original.is_some() && !dirty && has_credential,
                                |row| {
                                    row.child(crate::kit::button(
                                        p,
                                        "refresh-provider-models",
                                        if loading_catalog {
                                            "Loading…"
                                        } else {
                                            "Refresh models"
                                        },
                                        false,
                                        !loading_catalog && !saving,
                                        cx.listener(move |s, _, _, cx| {
                                            s.discover_provider_models(i, cx);
                                        }),
                                    ))
                                },
                            ),
                    );

                    if !discovery_on {
                        available = available.child(
                            crate::kit::col()
                                .gap_2()
                                .p_3()
                                .rounded_md()
                                .border_1()
                                .border_color(rgb(p.line))
                                .bg(rgb(p.panel))
                                .child(crate::kit::small(
                                    p,
                                    "Automatic model discovery is off for this provider. Turn it on to use every discovered model without adding them manually.",
                                ))
                                .child(div().child(crate::kit::button(
                                    p,
                                    "enable-provider-discovery",
                                    "Enable automatic discovery",
                                    false,
                                    !saving && provider.original.is_some(),
                                    cx.listener(move |s, _, w, cx| {
                                        s.enable_provider_discovery(i, w, cx);
                                    }),
                                ))),
                        );
                    }

                    if provider.original.is_none() || dirty {
                        available = available.child(crate::kit::small(
                            p,
                            "Save this provider and add its API key to show available models automatically.",
                        ));
                    } else if !has_credential {
                        available = available
                            .child(crate::kit::small(
                                p,
                                "Add an API key for this provider to show available models automatically.",
                            ))
                            .child(div().child(crate::kit::button(
                                p,
                                "models-open-keys",
                                "Open API keys",
                                false,
                                true,
                                cx.listener(|s, _, _, cx| s.goto(Page::Credentials, cx)),
                            )));
                    } else {
                        match catalog_state {
                            Some(DiscoveredCatalog::Loading) => {
                                available = available
                                    .child(crate::kit::small(p, "Loading available models…"));
                            }
                            Some(DiscoveredCatalog::Error { message, .. }) => {
                                available = available
                                    .child(
                                        div()
                                            .text_size(p.text(Step::Ui))
                                            .text_color(rgb(p.error))
                                            .child(message.clone()),
                                    )
                                    .child(div().child(crate::kit::button(
                                        p,
                                        "retry-provider-models",
                                        "Retry",
                                        false,
                                        !saving,
                                        cx.listener(move |s, _, _, cx| {
                                            s.discover_provider_models(i, cx);
                                        }),
                                    )));
                            }
                            Some(DiscoveredCatalog::Loaded { models, .. }) => {
                                if models.is_empty() {
                                    available = available.child(crate::kit::small(
                                        p,
                                        "This endpoint reported no models. Add a static model below if the provider does not expose a catalog.",
                                    ));
                                } else {
                                    available = available.child(crate::kit::small(
                                        p,
                                        if discovery_on {
                                            format!(
                                                "All {} are available automatically in sessions—no manual setup required.",
                                                model_count_label(models.len())
                                            )
                                        } else {
                                            format!(
                                                "Endpoint reported {}. Enable automatic discovery above to use them without manual entries.",
                                                model_count_label(models.len())
                                            )
                                        },
                                    ));
                                    let filter = self.model_filter.read(cx).value().to_lowercase();
                                    if models.len() > 8 || !filter.is_empty() {
                                        available = available
                                            .child(crate::kit::input(&self.model_filter).w_full());
                                    }
                                    let matching: Vec<(usize, &String)> = models
                                        .iter()
                                        .enumerate()
                                        .filter(|(_, m)| {
                                            filter.is_empty() || m.to_lowercase().contains(&filter)
                                        })
                                        .collect();
                                    let total = matching.len();
                                    let owner_id = provider_id.as_deref().unwrap_or("");
                                    for (idx, model_id) in matching.into_iter().take(100) {
                                        let static_index = provider
                                            .models
                                            .iter()
                                            .position(|m| m.value(Key::Id, cx) == *model_id);
                                        let model_id_owned = model_id.clone();
                                        let alias = format!("{owner_id}/{model_id}");
                                        available = available.child(
                                            div()
                                                .id(("discovered-model", idx))
                                                .rounded_md()
                                                .border_1()
                                                .border_color(rgb(p.line))
                                                .bg(rgb(p.panel))
                                                .px_3()
                                                .py_2()
                                                .flex()
                                                .items_center()
                                                .justify_between()
                                                .gap_2()
                                                .child(
                                                    crate::kit::col()
                                                        .min_w_0()
                                                        .flex_1()
                                                        .child(
                                                            div()
                                                                .text_size(p.text(Step::Ui))
                                                                .truncate()
                                                                .child(model_id_owned.clone()),
                                                        )
                                                        .child(
                                                            div()
                                                                .text_size(p.text(Step::Meta))
                                                                .text_color(rgb(p.muted))
                                                                .truncate()
                                                                .child(alias),
                                                        ),
                                                )
                                                .child(crate::kit::button(
                                                    p,
                                                    ("override-discovered-model", idx),
                                                    if static_index.is_some() {
                                                        "Edit override"
                                                    } else {
                                                        "Override"
                                                    },
                                                    false,
                                                    !saving,
                                                    cx.listener(move |s, _, w, cx| {
                                                        if let Some(existing) = static_index {
                                                            s.model = Some(existing);
                                                        } else if let Some(r) = s.registry.as_mut()
                                                            && let Some(prov) =
                                                                r.providers.get_mut(i)
                                                        {
                                                            let mut values = Values::new();
                                                            values.insert(
                                                                Key::Id,
                                                                Cell::Text(model_id_owned.clone()),
                                                            );
                                                            prov.models.push(Fields::new(
                                                                values,
                                                                &[MODEL],
                                                                w,
                                                                cx,
                                                            ));
                                                            s.model = Some(prov.models.len() - 1);
                                                        }
                                                        cx.notify();
                                                    }),
                                                )),
                                        );
                                    }
                                    if total > 100 {
                                        available = available.child(crate::kit::small(
                                            p,
                                            format!("Showing 100 of {total} — type to filter"),
                                        ));
                                    }
                                }
                            }
                            None => {
                                available = available.child(div().child(crate::kit::button(
                                    p,
                                    "load-provider-models",
                                    "Load available models",
                                    false,
                                    !saving,
                                    cx.listener(move |s, _, _, cx| {
                                        s.discover_provider_models(i, cx);
                                    }),
                                )));
                            }
                        }
                    }

                    let mut manual = layout::section(p, "Custom & static models").child(
                        crate::kit::small(
                            p,
                            "Optional. Add entries here only to override a model’s context window or alias, or when a provider has no catalog endpoint.",
                        ),
                    );
                    for (m, model) in provider.models.iter().enumerate() {
                        let name = model.value(Key::Id, cx);
                        manual = manual.child(crate::kit::button(
                            p,
                            ("model", m),
                            if name.is_empty() {
                                "Untitled model".into()
                            } else {
                                name
                            },
                            false,
                            true,
                            cx.listener(move |s, _, _, cx| {
                                s.model = Some(m);
                                cx.notify()
                            }),
                        ));
                    }
                    manual = manual.child(div().child(crate::kit::button(
                        p,
                        "add-model",
                        "Add static model",
                        false,
                        true,
                        cx.listener(move |s, _, w, cx| {
                            let models = &mut s.registry.as_mut().unwrap().providers[i].models;
                            models.push(Fields::new(Values::new(), &[MODEL], w, cx));
                            s.model = Some(models.len() - 1);
                            cx.notify();
                        }),
                    )));
                    view = view.child(available).child(manual);
                }
            }
            view.child(div().child(crate::kit::button(
                p,
                "remove-provider",
                "Remove provider from draft",
                false,
                true,
                cx.listener(move |s, _, _, cx| {
                    s.registry.as_mut().unwrap().providers.remove(i);
                    s.selected = None;
                    s.model = None;
                    s.report(
                        Page::Providers,
                        Ok(()),
                        "Provider removed from draft. Save changes to apply.",
                        cx,
                    );
                }),
            )))
        } else {
            if !registry.providers.is_empty() {
                view = view.child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_size(p.text(Step::Title))
                                .child("Configured providers"),
                        )
                        .child(crate::kit::button(
                            p,
                            "save-routes",
                            "Save changes",
                            true,
                            !self.saving,
                            cx.listener(|s, _, w, cx| s.save(w, cx)),
                        )),
                );
            } else if !self.settings.revisions.registry.is_empty() {
                view = view.child(div().child(crate::kit::button(
                    p,
                    "save-empty",
                    "Save changes",
                    true,
                    !self.saving,
                    cx.listener(|s, _, w, cx| s.save(w, cx)),
                )));
            }
            for (i, provider) in registry.providers.iter().enumerate() {
                let id = provider.id.read(cx).value().to_string();
                let title = provider.fields.value(Key::Name, cx);
                let wire = provider.fields.value(Key::WireApi, cx);
                let url = if provider.fields.is_private(Key::BaseUrl) {
                    String::new()
                } else {
                    provider.fields.value(Key::BaseUrl, cx)
                };
                let count_note = provider
                    .original
                    .as_deref()
                    .and_then(|orig| match self.discovered_models.get(orig) {
                        Some(DiscoveredCatalog::Loaded { models, .. }) => {
                            Some(model_count_label(models.len()))
                        }
                        _ => None,
                    })
                    .or_else(|| {
                        if provider.discovery_enabled(cx) {
                            Some("Auto-discover".to_owned())
                        } else if !provider.models.is_empty() {
                            Some(format!(
                                "{} static",
                                model_count_label(provider.models.len())
                            ))
                        } else {
                            None
                        }
                    });
                let mut subtitle_parts = vec![endpoint::wire_short_label(&wire).to_owned()];
                if !url.is_empty() {
                    subtitle_parts.push(url);
                }
                if let Some(note) = count_note {
                    subtitle_parts.push(note);
                }
                let subtitle = subtitle_parts.join("  ·  ");
                view = view.child(
                    div()
                        .id(("provider", i))
                        .rounded_md()
                        .border_1()
                        .border_color(rgb(p.line))
                        .bg(rgb(p.panel))
                        .p_3()
                        .cursor_pointer()
                        .hover(move |s| s.bg(rgb(p.hover)))
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_3()
                        .child(
                            crate::kit::col()
                                .min_w_0()
                                .flex_1()
                                .child(if title.is_empty() {
                                    id
                                } else {
                                    format!("{title}  ·  {id}")
                                })
                                .child(
                                    div()
                                        .text_size(p.text(Step::Meta))
                                        .text_color(rgb(p.muted))
                                        .truncate()
                                        .child(subtitle),
                                ),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .text_size(p.text(Step::Ui))
                                .text_color(rgb(p.muted))
                                .child("Edit  ›"),
                        )
                        .on_click(cx.listener(move |s, _, _, cx| {
                            s.selected = Some(i);
                            s.section = Section::Connection;
                            s.model = None;
                            cx.notify()
                        })),
                );
            }
            let mut presets = div().flex().flex_wrap().gap_2();
            for (i, (name, template)) in self.settings.presets.iter().enumerate() {
                let template = template.clone();
                presets = presets.child(crate::kit::button(
                    p,
                    ("new-provider", i),
                    name.clone(),
                    false,
                    true,
                    cx.listener(move |s, _, w, cx| s.add_provider(template.clone(), w, cx)),
                ));
            }
            view.child(div().text_size(p.text(Step::Title)).child("Add provider"))
                .child(presets)
        }
    }
    fn credentials_view(&self, p: Palette, cx: &mut Context<Self>) -> Div {
        let mut view = div().flex().flex_col().gap_3();
        let active_providers: Vec<(String, usize)> = self
            .credential_providers
            .iter()
            .filter_map(|id| {
                let index = self.registry.as_ref().and_then(|registry| {
                    registry
                        .providers
                        .iter()
                        .position(|provider| provider.original.as_ref() == Some(id))
                })?;
                Some((id.clone(), index))
            })
            .collect();
        if !active_providers.is_empty() {
            let host = self
                .link
                .remote()
                .map_or("this computer", |host| host.name.as_str());
            let names: Vec<&str> = active_providers.iter().map(|(id, _)| id.as_str()).collect();
            let mut actions = crate::kit::row().gap_2().flex_wrap();
            for (idx, (id, provider_index)) in active_providers.iter().enumerate() {
                let label = if active_providers.len() == 1 {
                    "Test connection".to_owned()
                } else {
                    format!("Test {id}")
                };
                let provider_index = *provider_index;
                actions = actions.child(crate::kit::button(
                    p,
                    ("credential-test-provider", idx),
                    label,
                    false,
                    !self.saving,
                    cx.listener(move |s, _, _, cx| s.test_provider(provider_index, cx)),
                ));
            }
            if let Some((_, model)) = self
                .tested_provider
                .as_ref()
                .filter(|(tested, _)| active_providers.iter().any(|(id, _)| id == tested))
            {
                let label = if model.is_some() {
                    "Continue to session"
                } else {
                    "Back to workbench"
                };
                let model = model.clone();
                actions = actions.child(crate::kit::button(
                    p,
                    "provider-continue",
                    label,
                    true,
                    true,
                    cx.listener(move |_, _, _, cx| cx.emit(ContinueSetup(model.clone()))),
                ));
            }
            let mut card = crate::kit::col()
                .gap_2()
                .p_4()
                .bg(rgb(p.panel))
                .child(
                    div()
                        .text_size(p.text(Step::Title))
                        .child(format!("Connect {} on {host}", names.join(", "))),
                )
                .child("Save the provider's API key below, then check that its catalog responds.")
                .child(actions);
            for (id, provider_index) in &active_providers {
                if let Some(detected) = self.detected_endpoint_card(id, p, cx) {
                    card = card.child(detected);
                }
                if let Some(provider) = self
                    .registry
                    .as_ref()
                    .and_then(|r| r.providers.get(*provider_index))
                    && !provider.discovery_enabled(cx)
                    && matches!(
                        self.discovered_models.get(id),
                        Some(DiscoveredCatalog::Loaded { models, .. }) if !models.is_empty()
                    )
                {
                    let idx = *provider_index;
                    card = card.child(div().child(crate::kit::button(
                        p,
                        SharedString::from(format!("credential-enable-discovery-{id}")),
                        "Enable automatic model discovery",
                        false,
                        !self.saving,
                        cx.listener(move |s, _, w, cx| s.enable_provider_discovery(idx, w, cx)),
                    )));
                }
            }
            view = view.child(card);
        }
        if self.keys.is_empty() {
            return view
                .child("Save a provider connection to add its API key.")
                .child(div().child(crate::kit::button(
                    p,
                    "configure-keys",
                    "Add provider",
                    true,
                    true,
                    cx.listener(|s, _, _, cx| s.goto(Page::Providers, cx)),
                )));
        }
        let configured = self
            .keys
            .iter()
            .filter(|key| key.credential.configured)
            .count();
        view = view.child(crate::kit::small(
            p,
            format!(
                "{configured} configured destinations · {} saved keys",
                self.keys.iter().filter(|key| key.credential.saved).count()
            ),
        ));
        for (i, k) in self.keys.iter().enumerate() {
            let c = &k.credential;
            let status = match (c.configured, c.environment, c.saved) {
                (false, _, true) => "Saved · configure this endpoint to use the key",
                (false, _, false) => "Inactive destination",
                (_, true, true) => "Environment key overrides saved key",
                (_, true, false) => "Using environment key",
                (_, false, true) => "Saved on this host",
                _ => "Key required",
            };
            let mut row = div().flex().items_center().flex_wrap().gap_2();
            if c.configured {
                row = row
                    .child(div().min_w(px(160.)).flex_1().child(k.input.clone()))
                    .child(crate::kit::button(
                        p,
                        ("key-save", i),
                        "Save key",
                        false,
                        !self.saving,
                        cx.listener(move |s, _, w, cx| s.key(i, false, w, cx)),
                    ));
            }
            if c.saved {
                row = row.child(crate::kit::button(
                    p,
                    ("key-remove", i),
                    "Remove",
                    false,
                    !self.saving,
                    cx.listener(move |s, _, w, cx| s.key(i, true, w, cx)),
                ));
            }
            view = view.child(
                div()
                    .p_4()
                    .bg(rgb(p.panel))
                    .rounded_lg()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(c.name.clone())
                            .child(
                                div()
                                    .text_size(p.text(Step::Ui))
                                    .text_color(rgb(p.muted))
                                    .child(status),
                            ),
                    )
                    .child(
                        div()
                            .text_size(p.text(Step::Ui))
                            .text_color(rgb(p.muted))
                            .child(c.scope.clone()),
                    )
                    .child(row),
            );
        }
        view
    }
    fn favorites_view(&self, p: Palette, cx: &mut Context<Self>) -> Div {
        let mut view = div().flex().flex_col().gap_3().child(
            div()
                .text_size(p.text(Step::Ui))
                .text_color(rgb(p.muted))
                .child("Starred models appear first; any model can be used."),
        );
        if self.favorites.is_empty() {
            view = view.child(crate::kit::small(
                p,
                "No starred models yet. Star one below, or add an alias.",
            ));
        }
        for (i, alias) in self.favorites.iter().enumerate() {
            let mut actions = div().flex().gap_1();
            if i > 0 {
                actions = actions.child(crate::kit::button(
                    p,
                    ("up", i),
                    "↑",
                    false,
                    true,
                    cx.listener(move |s, _, w, cx| {
                        s.favorites.swap(i, i - 1);
                        s.save_favorites(w, cx)
                    }),
                ));
            }
            if i + 1 < self.favorites.len() {
                actions = actions.child(crate::kit::button(
                    p,
                    ("down", i),
                    "↓",
                    false,
                    true,
                    cx.listener(move |s, _, w, cx| {
                        s.favorites.swap(i, i + 1);
                        s.save_favorites(w, cx)
                    }),
                ));
            }
            actions = actions.child(crate::kit::button(
                p,
                ("unstar", i),
                "Remove",
                false,
                true,
                cx.listener(move |s, _, w, cx| {
                    s.favorites.remove(i);
                    s.save_favorites(w, cx)
                }),
            ));
            view = view.child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(alias.clone())
                    .child(actions),
            );
        }
        view = view.child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(div().flex_1().child(crate::kit::input(&self.alias)))
                .child(crate::kit::button(
                    p,
                    "add-favorite",
                    "Add alias",
                    false,
                    true,
                    cx.listener(|s, _, w, cx| {
                        let alias = s.alias.read(cx).value().trim().to_owned();
                        if alias.is_empty() {
                            s.report(Page::Favorites, Err("Enter a model alias.".into()), "", cx);
                            return;
                        }
                        if !s.favorites.contains(&alias) {
                            s.favorites.push(alias);
                        }
                        s.alias.update(cx, |field, cx| field.set_value("", w, cx));
                        s.save_favorites(w, cx);
                    }),
                )),
        );
        view = view.child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .child(layout::heading(p, "Available models"))
                .child(crate::kit::button(
                    p,
                    "refresh-catalog",
                    if self.loading_models {
                        "Loading…"
                    } else {
                        "Refresh catalog"
                    },
                    false,
                    true,
                    cx.listener(|s, _, _, cx| s.fetch_models(true, cx)),
                )),
        );
        let filter = self.alias.read(cx).value().to_lowercase();
        // The entry is both a filter and a way to add valid models absent from a catalog.
        let matches: Vec<(usize, String)> = self
            .settings
            .models
            .iter()
            .enumerate()
            .filter(|(_, m)| m.to_lowercase().contains(&filter) && !self.favorites.contains(m))
            .map(|(i, m)| (i, m.clone()))
            .collect();
        let total = matches.len();
        if total == 0 && !self.loading_models {
            view = view.child(crate::kit::small(
                p,
                if self.settings.models.is_empty() {
                    "No catalog yet. Connect a provider, or add an alias above.".to_owned()
                } else if filter.is_empty() {
                    "Every model in the catalog is starred.".to_owned()
                } else {
                    format!(
                        "No other model matches “{filter}”. Add it as an alias to use it anyway."
                    )
                },
            ));
        }
        for (i, alias) in matches.into_iter().take(50) {
            view = view.child(crate::kit::button(
                p,
                ("star-model", i),
                format!("＋  {alias}"),
                false,
                true,
                cx.listener(move |s, _, w, cx| {
                    if !s.favorites.contains(&alias) {
                        s.favorites.push(alias.clone())
                    }
                    s.save_favorites(w, cx)
                }),
            ));
        }
        if total > 50 {
            view = view.child(
                div()
                    .text_size(p.text(Step::Meta))
                    .text_color(rgb(p.muted))
                    .child(format!("Showing 50 of {total} — type to filter")),
            );
        }
        view
    }
}

fn is_unsupported_probe_error(err: &str) -> bool {
    err.contains("Unsupported settings operation")
        || err.contains("Invalid desktop settings request")
        || err.contains("The OX host did not accept this request")
}

fn fallback_test_provider(
    link: &platform::HostLink,
    id: &str,
    revision: &str,
    expected_catalog_endpoint: Option<&str>,
) -> Result<model::ProbeResult, String> {
    if let Some(endpoint) = expected_catalog_endpoint
        && let Ok(models) = link.request::<Vec<String>>(Request::DiscoverProviderModels {
            id: id.to_owned(),
            revision: revision.to_owned(),
            expected_catalog_endpoint: endpoint.to_owned(),
        })
    {
        return Ok(model::ProbeResult {
            matched_saved: true,
            base_url: String::new(),
            wire_api: String::new(),
            models,
        });
    }
    let count = link.request::<usize>(Request::TestProvider {
        id: id.to_owned(),
        revision: revision.to_owned(),
    })?;
    let models = if count > 0 {
        link.request::<Vec<String>>(Request::ProviderModels { id: id.to_owned() })
            .ok()
            .map(|aliases| {
                let prefix = format!("{id}/");
                aliases
                    .into_iter()
                    .map(|alias| {
                        alias
                            .strip_prefix(&prefix)
                            .map(str::to_owned)
                            .unwrap_or(alias)
                    })
                    .collect()
            })
            .unwrap_or_default()
    } else {
        Vec::new()
    };
    Ok(model::ProbeResult {
        matched_saved: true,
        base_url: String::new(),
        wire_api: String::new(),
        models,
    })
}

fn provider_id_stem(id: &str) -> &str {
    id.strip_suffix("-messages")
        .or_else(|| id.strip_suffix("-chat"))
        .or_else(|| id.strip_suffix("-responses"))
        .unwrap_or(id)
}

fn model_count_label(count: usize) -> String {
    if count == 1 {
        "1 model".to_owned()
    } else {
        format!("{count} models")
    }
}

fn is_favorites_edit(request: &Request) -> bool {
    matches!(
        request,
        Request::Edit {
            edit: Edit::Favorites { .. },
            ..
        }
    )
}

fn request_page(request: &Request, fallback: Page) -> Page {
    match request {
        Request::Edit {
            edit: Edit::Providers { .. },
            ..
        } => Page::Providers,
        Request::Edit {
            edit: Edit::Search { .. },
            ..
        } => Page::Search,
        Request::Edit {
            edit: Edit::Favorites { .. },
            ..
        } => Page::Favorites,
        Request::Edit {
            edit: Edit::Legacy { .. },
            ..
        } => Page::Legacy,
        Request::EditKey { .. } => Page::Credentials,
        _ => fallback,
    }
}

fn clear_conflict_for(conflict: &mut Option<(Page, String)>, page: Page) {
    if conflict.as_ref().is_some_and(|(owner, _)| *owner == page) {
        *conflict = None;
    }
}

fn page_revision(
    page: Page,
    conflict: Option<&(Page, String)>,
    revisions: &model::Revisions,
    search_revision: &str,
) -> String {
    if let Some((p, revision)) = conflict
        && *p == page
    {
        return revision.clone();
    }
    match page {
        Page::Providers => &revisions.registry,
        Page::Search => return search_revision.to_owned(),
        Page::Favorites => &revisions.favorites,
        Page::Legacy => &revisions.legacy,
        Page::Credentials => &revisions.keys,
        Page::Hosts
        | Page::Remote
        | Page::Accounts
        | Page::About
        | Page::Behavior
        | Page::Notifications
        | Page::Advanced
        | Page::Sessions
        | Page::NewThreads
        | Page::Memory => {
            return String::new();
        }
    }
    .clone()
}

fn favorites_request(revision: String, models: Vec<String>) -> Request {
    Request::Edit {
        revision,
        edit: Edit::Favorites { models },
    }
}

fn input_row(label: &'static str, input: &Entity<InputState>, disabled: bool, p: Palette) -> Div {
    layout::field(p, label, rail::form_input(input, disabled))
}
impl Preferences {
    /// Test-facing state of the open settings page for the desk stats probe.
    pub fn probe_state(
        &self,
        window: &Window,
        cx: &App,
    ) -> crate::platform::layout_probe::SettingsProbe {
        crate::platform::layout_probe::SettingsProbe {
            page: format!("{:?}", self.page),
            favorites_nav_focused: self.favorites_nav_focus.is_focused(window),
            alias_focused: self.alias.read(cx).focus_handle(cx).is_focused(window),
            remote: self.remote.as_ref().map(|r| r.read(cx).probe_state()),
        }
    }
}

impl Render for Preferences {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        crate::app::guard(cx, |cx| self.draw(window, cx).into_any_element())
    }
}

impl Preferences {
    fn anchor_for(&self, field: rail::SearchField) -> Option<ScrollAnchor> {
        self.search_target
            .as_ref()
            .filter(|(target, _)| *target == field)
            .map(|(_, anchor)| anchor.clone())
    }

    /// Enter in the rail's filter opens the first row it lists.
    fn open_first_match(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let filter = self.rail_filter.read(cx).value().to_lowercase();
        match rail::search(&filter, |page| self.rail_page_available(page)).first() {
            Some(rail::Hit::Field(field)) => self.open_search_field(*field, window, cx),
            Some(rail::Hit::Page(entry)) => {
                self.open_page(entry.page, window, cx);
                self.focus.focus(window, cx);
            }
            None => {}
        }
    }

    /// The work the header reports. The first read has its own line.
    fn busy_with(&self) -> Option<Activity> {
        if self.new_threads.busy || self.side_saves > 0 || self.updates_busy {
            Some(Activity::Saving)
        } else {
            (self.saving && !self.initial_loading).then_some(self.activity)
        }
    }

    pub(crate) fn open_search_field(
        &mut self,
        field: rail::SearchField,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_page(field.page(), window, cx);
        let anchor = ScrollAnchor::for_handle(self.scroll.clone());
        self.search_target = Some((field, anchor.clone()));
        match field {
            field if field.page() == Page::Hosts => self.hosts.update(cx, |hosts, cx| {
                hosts.search = Some((field, anchor.clone()));
                cx.notify();
            }),
            field if field.page() == Page::Remote => {
                if let Some(remote) = &self.remote {
                    remote.update(cx, |view, cx| {
                        view.search = Some((field, anchor.clone(), true));
                        cx.notify();
                    });
                }
            }
            _ => {}
        }
        if field.page() != Page::Remote {
            anchor.scroll_to(window, cx);
        }
        self.focus.focus(window, cx);
        cx.notify();
    }

    fn scope_label(&self) -> String {
        match self.page {
            Page::Notifications | Page::Behavior => "On this desktop".into(),
            Page::About => self.link.remote().map_or_else(
                || "This computer".into(),
                |host| format!("This desktop · Host · {}", host.name),
            ),
            Page::Memory => self.link.remote().map_or_else(
                || "On this computer · Project, host and global memory".into(),
                |host| format!("Host · {} · Project, host and global memory", host.name),
            ),
            _ => self.link.remote().map_or_else(
                || "Host · This computer".into(),
                |host| format!("Host · {}", host.name),
            ),
        }
    }

    fn draw(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::get(cx);
        let radii = gpui_component::window_corner_radii(window, cx);
        let window_active = window.is_window_active();
        let settings_title: SharedString = self
            .link
            .remote()
            .map_or_else(
                || "Settings · This computer".into(),
                |h| format!("Settings · {}", h.name),
            )
            .into();
        let save_pill = settings_pill(p, self.busy_with(), self.unsaved(self.page, cx), self.saved);
        let top_bar = self.top_chrome.then(|| {
            let trailing = crate::chrome::trailing_controls(p, window, cx);
            let mut bar = crate::chrome::drag_strip("settings-titlebar", window, cx)
                .flex_shrink_0()
                .h(px(44.))
                .w_full()
                .px_5()
                .gap(px(crate::kit::SPACE_S))
                .bg(rgb(p.bg))
                .border_b_1()
                .border_color(rgb(crate::appearance::mix(p.bg, p.line, 45)))
                .rounded_tr(radii.top_right)
                .child(crate::kit::button(
                    p,
                    "settings-back",
                    "← Back",
                    false,
                    true,
                    cx.listener(|_, _, _, cx| cx.emit(ClosePreferences)),
                ))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(p.text(Step::Ui))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(if window_active { p.fg } else { p.muted }))
                        .child(settings_title.clone()),
                );
            if let Some((label, color)) = save_pill {
                bar = bar.child(settings_status_pill(p, label, color));
            }
            bar.children(trailing)
        });
        let mut header = div().flex().flex_col().gap_3();
        if !self.top_chrome {
            let mut title_row = crate::kit::row()
                .flex_wrap()
                .gap_3()
                .child(crate::kit::button(
                    p,
                    "settings-back",
                    "← Back",
                    false,
                    true,
                    cx.listener(|_, _, _, cx| cx.emit(ClosePreferences)),
                ));
            title_row = title_row
                .child(
                    div()
                        .text_size(p.text(Step::Display))
                        .child(settings_title.clone()),
                )
                .child(div().flex_1());
            if let Some((label, color)) = save_pill {
                title_row = title_row.child(settings_status_pill(p, label, color));
            }
            header = header
                .p_5()
                .pb_3()
                .border_b_1()
                .border_color(rgb(p.line))
                .child(title_row);
        }
        let notice = self.notices.get(self.page).cloned();
        let unreadable = self.notices.unreadable.clone();
        if notice.is_some() || unreadable.is_some() {
            let mut banners = crate::kit::col().gap_2().when(self.top_chrome, |notice| {
                notice.px_5().py_2().border_b_1().border_color(rgb(p.line))
            });
            if let Some(message) = unreadable {
                banners = banners
                    .child(crate::kit::error_banner_dismiss(
                        p,
                        ("settings-files-error", "Copy"),
                        &message,
                        ("Desktop → Settings → Read settings files", None),
                        |_, report, _, cx| {
                            cx.emit(SendSettingsError {
                                report,
                                local: false,
                            })
                        },
                        "settings-files-error-dismiss",
                        cx.listener(|s, _, _, cx| {
                            s.notices.unreadable = None;
                            cx.notify();
                        }),
                        cx,
                    ))
                    .child(crate::kit::row().child(crate::kit::button(
                        p,
                        "reload-settings",
                        "Read again",
                        false,
                        !self.saving,
                        cx.listener(|s, _, w, cx| s.load(Refresh::KeepDrafts, w, cx)),
                    )));
            }
            if let Some(notice) = notice {
                let page = self.page;
                let dismiss = cx.listener(move |s, _: &ClickEvent, _, cx| {
                    s.notices.clear(page);
                    cx.notify();
                });
                banners = banners.child(if notice.error {
                    let local = notice.local.is_some();
                    let location = notice.local.map_or_else(
                        || format!("Desktop → Settings → {}", rail::page_title(page)),
                        str::to_owned,
                    );
                    crate::kit::error_banner_dismiss(
                        p,
                        ("settings-error", "Copy"),
                        &notice.text,
                        (&location, None),
                        move |_, report, _, cx| cx.emit(SendSettingsError { report, local }),
                        "settings-error-dismiss",
                        dismiss,
                        cx,
                    )
                    .into_any_element()
                } else {
                    crate::kit::banner_tone_dismiss(
                        p,
                        "settings-notice",
                        "settings-notice-dismiss",
                        p.accent,
                        notice.text,
                        dismiss,
                    )
                    .into_any_element()
                });
            }
            header = header.child(banners);
        }
        let filter = self.rail_filter.read(cx).value().to_lowercase();
        let groups = visible_rail(&filter, self.page, |page| self.rail_page_available(page));
        let mut rail_list = div()
            .id("settings-rail-list")
            .flex()
            .flex_col()
            .gap_1()
            .min_h_0()
            .flex_1()
            .overflow_y_scrollbar()
            .pt_2();
        let page_item = |item: rail::RailEntry, cx: &mut Context<Self>| {
            let mark = if self.notices.failed(item.page) {
                Some(("has a problem", p.error))
            } else if self.unsaved(item.page, cx) {
                Some(("has unsaved changes", p.warning))
            } else {
                None
            };
            rail::nav_rail_item(
                p,
                item.title,
                item.title,
                item.page == self.page,
                mark,
                cx.listener(move |s, _, w, cx| {
                    s.open_page(item.page, w, cx);
                }),
            )
            .when(item.page == Page::Favorites, |button| {
                button.track_focus(&self.favorites_nav_focus)
            })
        };
        // What the filter finds comes first, in the order Enter goes by. Under it
        // the open page stays listed when its own words do not match.
        let hits = rail::search(&filter, |page| self.rail_page_available(page));
        let found = !hits.is_empty() || filter.trim().is_empty();
        for hit in &hits {
            rail_list = rail_list.child(match *hit {
                rail::Hit::Page(item) => page_item(item, cx),
                rail::Hit::Field(field) => rail::nav_rail_item(
                    p,
                    SharedString::from(format!("settings-search-{}", field.label())),
                    field.label(),
                    self.search_target
                        .as_ref()
                        .is_some_and(|(target, _)| *target == field),
                    None,
                    cx.listener(move |s, _, w, cx| s.open_search_field(field, w, cx)),
                ),
            });
        }
        for (group, items) in groups {
            let items: Vec<_> = items
                .into_iter()
                .filter(|item| !hits.iter().any(|hit| hit.is_page(item.page)))
                .collect();
            if items.is_empty() {
                continue;
            }
            rail_list = rail_list.child(rail_heading(p, group));
            for item in items {
                rail_list = rail_list.child(page_item(item, cx));
            }
        }
        if !found {
            rail_list = rail_list.child(crate::kit::small(
                p,
                format!("No other settings match “{}”.", filter.trim()),
            ));
        }
        let rail = div()
            .flex()
            .flex_col()
            .flex_shrink_0()
            .gap_2()
            .w(px(if window.viewport_size().width < px(720.) {
                178.
            } else {
                220.
            }))
            .h_full()
            .border_r_1()
            .border_color(rgb(p.line))
            .bg(rgb(p.nav))
            .p_3()
            .child(crate::kit::input(&self.rail_filter).w_full())
            .child(rail_list);
        let mut content = if let Some(loading) = settings_loading_text(self.initial_loading) {
            div().child(loading)
        } else {
            match self.page {
                Page::Hosts => div().child(self.hosts.clone()),
                Page::Remote => div().children(self.remote.clone()),
                Page::Accounts => self.account_view(p, cx),
                Page::Advanced => self.advanced_page(p, cx),
                Page::Behavior => self.behavior_page(p, cx),
                Page::About => self.about_page(p, cx),
                Page::Notifications => self.notification_page(p, cx),
                Page::Sessions => self.sessions_page(p, cx),
                Page::NewThreads => self.new_threads_page(p, cx),
                Page::Memory => div().children(self.memory.clone()),
                Page::Providers => self.providers_view(p, cx),
                Page::Credentials => self.credentials_view(p, cx),
                Page::Favorites => self.favorites_view(p, cx),
                Page::Search => {
                    let mut view = crate::kit::col().gap_4();
                    if let Some(registry) = &self.registry {
                        view = view
                            .child(registry.search.render(SEARCH, "brave", self.saving, p, cx))
                            .child(div().child(crate::kit::button(
                                p,
                                "save-search",
                                "Save search settings",
                                true,
                                !self.saving,
                                cx.listener(|s, _, w, cx| s.save(w, cx)),
                            )))
                    }
                    view
                }
                Page::Legacy => {
                    let mut view = div().flex().flex_col().gap_4();
                    if let Some(l) = &self.legacy {
                        view = view
                            .child(
                                div()
                                    .text_size(p.text(Step::Title))
                                    .child(format!("Legacy · {}", l.id)),
                            )
                            .child(input_row("Default model", &l.model, self.saving, p))
                            .child(l.fields.render(LEGACY, "legacy", self.saving, p, cx))
                            .child(div().child(crate::kit::button(
                                p,
                                "save-legacy",
                                "Save connection",
                                true,
                                !self.saving,
                                cx.listener(|s, _, w, cx| s.save(w, cx)),
                            )));
                    }
                    view
                }
            }
        };
        if self.discardable(self.page, cx) {
            content = content.child(div().mt_4().child(crate::kit::button(
                p,
                "discard-settings-draft",
                "Discard draft and reload",
                false,
                !self.saving,
                cx.listener(|s, _, w, cx| s.load(Refresh::Page(s.page), w, cx)),
            )));
        }
        let body = div()
            .id("settings-body")
            .track_scroll(&self.scroll)
            .overflow_y_scroll()
            .min_h_0()
            .flex_1()
            .p_5()
            .child(
                layout::measure()
                    .gap_3()
                    .when(!self.initial_loading, |form| {
                        form.child(
                            crate::kit::col()
                                .gap_1()
                                .child(layout::heading(p, rail::page_title(self.page)))
                                .when(self.page != Page::Hosts, |header| {
                                    header.child(crate::kit::small(p, self.scope_label()))
                                }),
                        )
                    })
                    .child(content),
            );
        div()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|s, e: &KeyDownEvent, window, cx| {
                // Escape closes Settings from the page itself, not while a field
                // has the keyboard.
                if e.keystroke.key == "escape" && s.focus.is_focused(window) {
                    cx.emit(ClosePreferences);
                    cx.stop_propagation();
                }
            }))
            .size_full()
            .bg(rgb(p.bg))
            .text_color(rgb(p.fg))
            .flex()
            .flex_col()
            .children(top_bar)
            .child(header)
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .child(rail)
                    .child(div().flex().flex_1().min_w_0().min_h_0().child(body)),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::{
        Edit, Page, Request, clear_conflict_for, favorites_request, is_favorites_edit, model,
        page_revision, request_page,
    };

    #[test]
    fn a_star_edit_queued_during_a_save_is_recognised_by_its_edit() {
        let stars = Request::Edit {
            revision: "favorites-1".into(),
            edit: Edit::Favorites {
                models: vec!["openai/a".into()],
            },
        };
        assert!(is_favorites_edit(&stars));
        let providers = Request::Edit {
            revision: "registry-1".into(),
            edit: Edit::Providers { changes: vec![] },
        };
        assert!(!is_favorites_edit(&providers));
    }

    #[test]
    fn a_queued_star_save_installs_on_the_favorites_page() {
        let request = favorites_request("favorites-3".into(), vec!["openai/a".into()]);
        assert_eq!(request_page(&request, Page::Providers), Page::Favorites);

        let providers = Request::Edit {
            revision: "registry-1".into(),
            edit: Edit::Providers { changes: vec![] },
        };
        assert_eq!(request_page(&providers, Page::Favorites), Page::Providers);
    }

    #[test]
    fn favorites_use_their_own_revision_when_another_page_conflicted() {
        let revisions = model::Revisions {
            registry: "registry-1".into(),
            favorites: "favorites-1".into(),
            legacy: String::new(),
            keys: String::new(),
        };
        let providers_conflict = (Page::Providers, "registry-2".to_owned());
        assert_eq!(
            page_revision(Page::Favorites, Some(&providers_conflict), &revisions, ""),
            "favorites-1"
        );
        let favorites_conflict = (Page::Favorites, "favorites-2".to_owned());
        assert_eq!(
            page_revision(Page::Favorites, Some(&favorites_conflict), &revisions, ""),
            "favorites-2"
        );
    }

    #[test]
    fn a_favorites_success_keeps_a_provider_conflict_and_its_revision() {
        let mut conflict = Some((Page::Providers, "registry-2".to_owned()));
        clear_conflict_for(&mut conflict, Page::Favorites);
        assert_eq!(
            conflict,
            Some((Page::Providers, "registry-2".to_owned())),
            "the provider draft still needs its conflict revision"
        );
        clear_conflict_for(&mut conflict, Page::Providers);
        assert_eq!(conflict, None);
    }

    #[test]
    fn favorites_follow_up_is_a_favorites_edit_with_the_favorites_revision() {
        let request = favorites_request(
            "favorites-3".into(),
            vec!["openai/a".into(), "openai/b".into()],
        );
        assert!(is_favorites_edit(&request));
        match request {
            Request::Edit {
                revision,
                edit: Edit::Favorites { models },
            } => {
                assert_eq!(revision, "favorites-3");
                assert_eq!(models, ["openai/a", "openai/b"]);
            }
            _ => panic!("favorites_request must build a favorites edit"),
        }
    }

    #[test]
    fn provider_stems_group_companion_endpoints_and_format_counts() {
        assert_eq!(super::provider_id_stem("alibaba"), "alibaba");
        assert_eq!(super::provider_id_stem("alibaba-messages"), "alibaba");
        assert_eq!(super::provider_id_stem("alibaba-chat"), "alibaba");
        assert_eq!(
            super::provider_id_stem("openrouter-responses"),
            "openrouter"
        );
        assert_eq!(super::model_count_label(1), "1 model");
        assert_eq!(super::model_count_label(34), "34 models");
        assert!(super::is_unsupported_probe_error(
            "The OX host did not accept this request."
        ));
        assert!(super::is_unsupported_probe_error(
            "Unsupported settings operation"
        ));
        assert!(super::is_unsupported_probe_error(
            "Invalid desktop settings request."
        ));
        assert!(!super::is_unsupported_probe_error(
            "upstream returned HTTP 404"
        ));
    }
}
